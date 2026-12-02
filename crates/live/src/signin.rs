//! Claude sign-in on the stick, with the phone doing the typing.
//!
//! `claude setup-token` prints a sign-in link (as a terminal hyperlink), waits
//! for the code the browser shows after approval, then prints a one-year token.
//! It runs under `script` so it has a terminal. The stick serves a one-use page
//! on the local network: the QR code opens it on a phone, the page links to the
//! sign-in, and the code pasted into it is typed into setup-token. The token is
//! handed to every shell, and can be written into the stick's configuration
//! slot so the next boot starts signed in.

use crate::boot::{boot_devices, write_state, write_token_env, Expiry};
use crate::status::{boot_state, network};
use crate::util::{now_rfc3339, now_secs, rfc3339};
use agentboot_core::image::{read_slot, write_slot};
use agentboot_core::slot::{ClaudeToken, StickConfig};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

const PORT: u16 = 4815;
const TOKEN_DAYS: i64 = 365;
/// The mascot, copied here at build time, for the phone page.
const AVATAR: &str = "/usr/share/agentboot/avatar.svg";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Starting,
    Waiting,
    Exchanging,
    Done,
    Failed,
}

pub struct Shared {
    pub phase: Phase,
    /// The link to sign in with, once setup-token has printed it.
    pub link: Option<String>,
    /// The phone page's address, for the QR code.
    pub page: Option<String>,
    pub error: Option<String>,
    /// A problem the person can fix and try again (a wrong or rejected code).
    pub notice: Option<String>,
    pub token: Option<String>,
    /// Set when a code is sent, so the reader looks for Claude Code's reply to it.
    sent: bool,
    /// The current sign-in attempt's state, from its full link: a pasted code
    /// ends `#<state>`, so a code from an earlier attempt is caught before use.
    state: Option<String>,
    /// Counts replies to codes, so the phone shows a repeated message again.
    pub attempt: u32,
    /// When the phase last changed, for its deadline.
    since: std::time::Instant,
}

impl Shared {
    fn set_phase(&mut self, phase: Phase) {
        self.phase = phase;
        self.since = std::time::Instant::now();
    }
}

pub struct Session {
    pub shared: Arc<Mutex<Shared>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    child: Arc<Mutex<Child>>,
    server: Arc<Mutex<Option<Arc<tiny_http::Server>>>>,
}

/// setup-token's sign-in links in its output (OSC 8 hyperlinks), in order.
/// Only complete ones: output arrives in chunks, and a link cut at a chunk's
/// end would carry a cut state, so one counts only once its terminator (BEL or
/// ESC) has arrived.
fn find_links(out: &str) -> Vec<String> {
    let mut links = Vec::new();
    let mut rest = out;
    while let Some(i) = rest.find("\x1b]8;") {
        rest = &rest[i + 4..];
        let Some(semi) = rest.find(';') else { break };
        let url_start = &rest[semi + 1..];
        let Some(end) = url_start.find(['\x07', '\x1b']) else {
            break;
        };
        let url = &url_start[..end];
        if url.starts_with("https://") && url.contains("/oauth/authorize") {
            links.push(url.to_string());
        }
        rest = &url_start[end..];
    }
    links
}

/// The `state` query parameter of a full sign-in link.
fn link_state(link: &str) -> Option<String> {
    link.split(['?', '&'])
        .find_map(|kv| kv.strip_prefix("state="))
        .map(str::to_string)
}

/// Finds the token setup-token prints once the code is accepted, once all of
/// it has arrived (a character that can't be part of it follows).
fn find_token(out: &str) -> Option<String> {
    let i = out.find("sk-ant-oat")?;
    let rest = &out[i..];
    let len = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))?;
    (len > 30).then(|| rest[..len].to_string())
}

/// Removes terminal escapes: CSI sequences (ended by any byte from @ to ~),
/// OSC sequences (ended by BEL or ESC \) and two-character escapes (ECMA-48).
fn strip_ansi(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for d in chars.by_ref() {
                    if ('@'..='~').contains(&d) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(d) = chars.next() {
                    if d == '\x07' {
                        break;
                    }
                    if d == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {} // a two-character escape: both dropped
        }
    }
    out
}

/// Decodes a form value (application/x-www-form-urlencoded) byte by byte; an
/// invalid escape is kept as it is.
fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Turns a byte stream into text across read boundaries: complete UTF-8 is
/// returned, and an incomplete sequence at the end waits for the next read.
#[derive(Default)]
struct Utf8Stream {
    pending: Vec<u8>,
}

impl Utf8Stream {
    fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut text = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(t) => {
                    text.push_str(t);
                    self.pending.clear();
                    return text;
                }
                Err(e) => {
                    let ok = e.valid_up_to();
                    text.push_str(std::str::from_utf8(&self.pending[..ok]).unwrap_or(""));
                    match e.error_len() {
                        // incomplete at the end: keep it for the next read
                        None => {
                            self.pending.drain(..ok);
                            return text;
                        }
                        Some(n) => {
                            text.push('\u{fffd}');
                            self.pending.drain(..ok + n);
                        }
                    }
                }
            }
        }
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
}

/// The phone page: the console's look on a phone. A monospace terminal on
/// the night background, the mascot and name at the top as in the console's
/// header, flat mint blocks for actions, and only the step that can be acted
/// on. It polls the stick, so a refused code or a new link shows without a
/// reload.
fn phone_page(link: &str, path: &str) -> String {
    const PAGE: &str = r##"<!doctype html>
<html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<meta name="theme-color" content="#0b1124">
<title>agentboot</title>
<style>
:root{--night:#0b1124;--raised:#121a33;--ink:#e9fff6;--muted:#9aa8cc;--faint:#5b6890;--mint:#a6fad6;--good:#7ee2a8;--warn:#f5d06b;--bad:#ff8a8a;--mono:ui-monospace,"SF Mono","JetBrains Mono",Menlo,Consolas,monospace}
*{box-sizing:border-box;margin:0}
html{background:var(--night)}
body{min-height:100svh;padding:max(1.25rem,env(safe-area-inset-top)) 1.1rem 2rem;color:var(--ink);font:400 15px/1.6 var(--mono);-webkit-font-smoothing:antialiased;-webkit-text-size-adjust:100%}
main{max-width:30rem;margin:0 auto}
header{display:flex;align-items:center;gap:.9rem}
header img{width:3.25rem;height:3.25rem;border-radius:50%;box-shadow:0 0 0 1px rgb(166 250 214/.35),0 0 1.5rem rgb(166 250 214/.15)}
.name{font-weight:700}
.rule{display:flex;align-items:center;gap:.6rem;margin:1.4rem 0 1.1rem;color:var(--mint)}
.rule:before{content:"";width:1.1rem;border-top:1px solid var(--faint)}
.rule:after{content:"";flex:1;border-top:1px solid var(--faint)}
.step{display:grid;grid-template-columns:1.6rem 1fr;row-gap:.6rem;margin-bottom:1.4rem}
.n{color:var(--faint)}
.step>:not(.n){grid-column:2}
.act{display:block;width:100%;padding:.7rem .9rem;border:0;border-radius:0;background:var(--mint);color:var(--night);font:700 15px/1.3 var(--mono);text-align:left;text-decoration:none;cursor:pointer}
.act:active{opacity:.8}
.act:disabled{background:var(--raised);color:var(--faint)}
.act.quiet{background:var(--raised);color:var(--ink);font-weight:400}
.prompt{display:flex;align-items:center;gap:.5rem;padding:.65rem .9rem;background:var(--raised)}
.prompt:before{content:">";color:var(--mint)}
input{flex:1;min-width:0;border:0;outline:0;background:transparent;color:var(--ink);font:400 16px/1.3 var(--mono);caret-color:var(--mint)}
input::placeholder{color:var(--faint)}
.prompt:focus-within{box-shadow:inset 2px 0 0 var(--mint)}
#msg{min-height:1.6em;color:var(--muted)}
#msg.warn{color:var(--warn)}#msg.bad{color:var(--bad)}#msg.good{color:var(--good)}
[hidden]{display:none!important}
</style>
<main>
<header><img src="/@PATH@/avatar.svg" alt=""><div class="name">agentboot</div></header>
<div class="rule">Sign in to Claude</div>
<div id="steps">
 <div class="step"><span class="n">1</span><div>Approve on Claude</div>
  <a class="act" id="open" href="@LINK@" target="_blank" rel="noopener noreferrer">Open Claude</a></div>
 <form class="step" id="form" method="post" hidden><span class="n">2</span><div>Paste the code</div>
  <label class="prompt"><input name="code" id="code" placeholder="code" autocomplete="off" autocapitalize="off" autocorrect="off" spellcheck="false" enterkeyhint="send" required></label>
  <button class="act" id="send" type="submit">Send</button></form>
</div>
<p id="msg" role="status"></p>
</main>
<script>
const $=id=>document.getElementById(id),code=$("code"),send=$("send"),open=$("open"),form=$("form");
let busy=false,seen=0;
function say(text,tone){$("msg").textContent=text||"";$("msg").className=tone||""}
// step 2 once Claude has been opened (kept if this page reloads)
// Step 2 once Claude has been opened (kept if this page reloads); the next
// thing to tap is the mint one.
function reveal(){form.hidden=false;sessionStorage.setItem("opened","1")}
if(sessionStorage.getItem("opened")){reveal();open.classList.add("quiet")}
open.addEventListener("click",()=>setTimeout(()=>{reveal();open.classList.add("quiet")},300));
form.addEventListener("submit",async e=>{e.preventDefault();if(busy)return;busy=true;send.disabled=true;say("Checking...");
 try{const r=await fetch(location.pathname,{method:"POST",headers:{"content-type":"application/x-www-form-urlencoded"},body:"code="+encodeURIComponent(code.value)});const j=await r.json();
  if(!j.ok){say(j.error||"Try again.","warn");send.disabled=false}}catch{say("Can't reach the machine. Same network?","bad");send.disabled=false}
 busy=false});
async function poll(){try{const s=await(await fetch(location.pathname+"/status",{cache:"no-store"})).json();
 if(s.link&&s.link!==open.getAttribute("href"))open.setAttribute("href",s.link);
 if(s.phase==="done"){$("steps").hidden=true;say("✓ Signed in. You can close this.","good");return}
 if(s.phase==="failed"){$("steps").hidden=true;say("Sign-in stopped. Try again on the machine.","bad");return}
 if(s.phase==="checking"){send.disabled=true;say("Checking...")}
 else if(s.attempt!==seen&&s.notice){seen=s.attempt;say(s.notice,"warn");send.disabled=false;reveal();
  // a spent or stale code is no use again: clear it for the next paste
  if(/new one/.test(s.notice)){code.value="";open.classList.remove("quiet")}else{open.classList.add("quiet")}}
 else if(!busy){send.disabled=s.phase!=="waiting";if(!s.notice)say(s.phase==="starting"?"Getting a new link...":"")}
}catch{}setTimeout(poll,1500)}
poll();
</script>
</html>"##;
    PAGE.replace("@LINK@", &html_escape(link))
        .replace("@PATH@", path)
}

/// The phone page's secret path: 12 random bytes.
fn random_path() -> std::io::Result<String> {
    let mut b = [0u8; 12];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// How long each phase may take before sign-in gives up: setting the clock and
/// starting setup-token, and the token request (setup-token's own timeout is
/// 30 s).
const START_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);
const CHECK_LIMIT: std::time::Duration = std::time::Duration::from_secs(45);

impl Session {
    /// Starts setup-token; `notify` is sent a message whenever the session changes.
    pub fn start(notify: Sender<()>) -> std::io::Result<Session> {
        let path = random_path()?;
        let mut child = Command::new("script")
            .args([
                "-qfec",
                // A clock years out (a flat CMOS battery) fails TLS to Claude, so
                // wait up to 15 s for chrony to set it first (chronyc waitsync:
                // tries, max correction, max skew, interval;
                // https://chrony-project.org/doc/4.5/chronyc.html).
                "stty cols 2000 rows 50; chronyc waitsync 15 1 0 1 >/dev/null 2>&1; exec claude setup-token",
                "/dev/null",
            ])
            .env("CLAUDE_CODE_OAUTH_TOKEN", "")
            .env("TERM", "xterm-256color")
            // The sign-in link is read from its OSC 8 hyperlink; don't leave that
            // to terminal detection.
            .env("FORCE_HYPERLINK", "1")
            // The full link carries the attempt's state (the default short one
            // drops it), so a stale code can be told apart before it is sent.
            .env("CLAUDE_CODE_FULL_SIGN_IN_LINK", "1")
            // With a display, setup-token tries a browser on this machine first and
            // only shows its paste box after 3 s; the kiosk has no browser.
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("BROWSER")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdout = child.stdout.take().unwrap();
        let stdin = Arc::new(Mutex::new(child.stdin.take()));
        let shared = Arc::new(Mutex::new(Shared {
            phase: Phase::Starting,
            link: None,
            page: None,
            error: None,
            notice: None,
            token: None,
            sent: false,
            state: None,
            attempt: 0,
            since: std::time::Instant::now(),
        }));
        let server: Arc<Mutex<Option<Arc<tiny_http::Server>>>> = Arc::new(Mutex::new(None));
        let session = Session {
            shared: shared.clone(),
            stdin: stdin.clone(),
            child: Arc::new(Mutex::new(child)),
            server: server.clone(),
        };

        std::thread::spawn(move || {
            let mut stdout = stdout;
            let mut text = Utf8Stream::default();
            let mut out = String::new();
            let mut buf = [0u8; 4096];
            // Where to look for the next sign-in link, and for the reply to a sent code.
            let (mut link_from, mut reply_from) = (0usize, 0usize);
            // After a rejected code, the old attempt's link may be drawn again;
            // only a link with a new state is the retry's.
            let mut spent_state: Option<String> = None;
            loop {
                let n = match stdout.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                let before = out.len();
                out.push_str(&text.push(&buf[..n]));
                let mut s = shared.lock().unwrap();
                if matches!(s.phase, Phase::Failed | Phase::Done) {
                    continue; // timed out or finished: just drain
                }
                if std::mem::take(&mut s.sent) {
                    reply_from = before;
                }
                if s.phase == Phase::Starting {
                    let link = find_links(&out[link_from..])
                        .into_iter()
                        .rfind(|l| spent_state.is_none() || link_state(l) != spent_state);
                    if let Some(link) = link {
                        s.state = link_state(&link);
                        s.link = Some(link);
                        s.set_phase(Phase::Waiting);
                        let _ = notify.send(());
                    }
                }
                // The phone page: started once there is a link, and retried while
                // the network or the port isn't ready.
                if s.link.is_some() && s.page.is_none() {
                    if let (Some(addr), Ok(srv)) = (
                        network().address,
                        tiny_http::Server::http(("0.0.0.0", PORT)),
                    ) {
                        let srv = Arc::new(srv);
                        *server.lock().unwrap() = Some(srv.clone());
                        s.page = Some(format!("http://{addr}:{PORT}/{path}"));
                        serve(
                            srv,
                            path.clone(),
                            shared.clone(),
                            stdin.clone(),
                            notify.clone(),
                        );
                        let _ = notify.send(());
                    }
                }
                if let Some(token) = find_token(&out) {
                    apply_token(&token);
                    s.token = Some(token);
                    s.set_phase(Phase::Done);
                    s.notice = None;
                    let _ = notify.send(());
                    continue;
                }
                if s.phase == Phase::Exchanging {
                    match reply(&out[reply_from..]) {
                        Some(Reply::Rejected) => {
                            // The code is spent. "Press Enter to retry" starts a new
                            // attempt with a new state and link; the phone page picks
                            // that link up, and a new code comes from it.
                            s.notice = Some(REJECTED.into());
                            s.attempt += 1;
                            s.set_phase(Phase::Starting);
                            spent_state = s.state.take();
                            link_from = out.len();
                            reply_from = out.len();
                            send_keys(&stdin, "\r");
                            let _ = notify.send(());
                        }
                        Some(Reply::Invalid) => {
                            // turned away before use (check_code should prevent this)
                            s.notice = Some(PARTIAL.into());
                            s.attempt += 1;
                            s.set_phase(Phase::Waiting);
                            reply_from = out.len();
                            let _ = notify.send(());
                        }
                        None => {}
                    }
                }
            }
            let mut s = shared.lock().unwrap();
            if !matches!(s.phase, Phase::Done | Phase::Failed) {
                s.set_phase(Phase::Failed);
                s.error = Some(
                    strip_ansi(&out)
                        .lines()
                        .map(str::trim)
                        .rfind(|l| !l.is_empty())
                        .unwrap_or("setup-token stopped")
                        .to_string(),
                );
                let _ = notify.send(());
            }
        });
        Ok(session)
    }

    /// Gives up on a phase that has run past its limit; the console calls this
    /// on its tick. Returns true when it did.
    pub fn check_deadline(&self) -> bool {
        let mut s = self.shared.lock().unwrap();
        let (limit, why) = match s.phase {
            Phase::Starting => (START_LIMIT, "Claude didn't start."),
            Phase::Exchanging => (CHECK_LIMIT, "No answer from Claude."),
            _ => return false,
        };
        if s.since.elapsed() < limit {
            return false;
        }
        s.set_phase(Phase::Failed);
        s.error = Some(why.into());
        true
    }

    /// Sends a code typed at the console; returns why it was turned away.
    pub fn submit(&self, code: &str) -> Result<(), String> {
        submit(&self.shared, &self.stdin, code)
    }

    /// Stops setup-token and the phone page. After a sign-in, the page stays up
    /// a few more seconds so the phone (polling every 1.5 s) sees it finish.
    pub fn cancel(&self) {
        let done = self.shared.lock().unwrap().phase == Phase::Done;
        if let Some(s) = self.server.lock().unwrap().clone() {
            if done {
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    s.unblock();
                });
            } else {
                s.unblock();
            }
        }
        // Close stdin first so script/claude sees EOF before SIGKILL.
        let _ = self.stdin.lock().unwrap().take();
        let mut child = self.child.lock().unwrap();
        let _ = child.kill();
        let _ = child.wait(); // no zombie per attempt
    }
}

/// A session dropped without cancel (an early return, a panic, replacing it)
/// still stops setup-token and the phone page. cancel() is safe to repeat.
impl Drop for Session {
    fn drop(&mut self) {
        self.cancel();
    }
}

// What a pasted code can be told, in as few words as possible.
/// Signing in to claude.ai can email a six-digit code; it goes in the browser.
const VERIFICATION_CODE: &str =
    "That's the email code. Enter it on Claude's page, then paste the long code.";
/// The code is `code#state`; double-tap selection stops at the `#`.
const PARTIAL: &str = "That's only part of the code. Use Copy on Claude's page.";
const STALE: &str = "That code is from an earlier try. Get a new one from Claude.";
const REJECTED: &str = "Code not accepted. Get a new one from Claude.";

/// Checks a pasted code the way setup-token does before it is sent, so Claude
/// Code only ever gets one it will exchange. Its rules, from Claude Code
/// 2.1.332's paste handler: a localhost address or any web address is refused,
/// 4 to 10 digits (spaces and dashes aside) is a verification code, and the
/// rest must be `code#state` with both parts present. Unlike setup-token, all
/// whitespace goes (a phone can add a space by the `#`), and the state must be
/// this attempt's (setup-token never checks it, so a stale code would only fail
/// at the token server, spending the attempt).
pub fn check_code(code: &str, state: Option<&str>) -> Result<String, &'static str> {
    // printable characters only, so nothing pasted can act as a key press
    let code: String = code
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect();
    if code.is_empty() {
        return Err("Paste the code from Claude.");
    }
    let lower = code.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.contains("/magic-link#")
    {
        return Err("That's a link. Paste the code instead.");
    }
    let digits: String = code.chars().filter(|c| *c != '-').collect();
    if (4..=10).contains(&digits.len()) && digits.chars().all(|c| c.is_ascii_digit()) {
        return Err(VERIFICATION_CODE);
    }
    let mut parts = code.split('#');
    let (Some(first), Some(second), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(PARTIAL);
    };
    if first.is_empty() || second.is_empty() {
        return Err(PARTIAL);
    }
    if state.is_some_and(|s| s != second) {
        return Err(STALE);
    }
    Ok(code)
}

#[derive(Debug, PartialEq, Eq)]
enum Reply {
    /// The token server refused the code, or the exchange failed.
    Rejected,
    /// setup-token refused the paste itself and is still waiting.
    Invalid,
}

/// Claude Code's reply to a sent code, if it has given one. Its words arrive
/// split by cursor movements, so compare with the escapes and spaces removed.
/// Messages from Claude Code 2.1.332: an exchange error shows as "OAuth error:
/// ..." ("That code wasn't accepted" or "Couldn't finish signing in"); a paste
/// it won't send gets one of four inline lines.
fn reply(out: &str) -> Option<Reply> {
    let flat: String = strip_ansi(out)
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if ["OAutherror", "wasn'taccepted", "Couldn'tfinishsigningin"]
        .iter()
        .any(|m| flat.contains(m))
    {
        Some(Reply::Rejected)
    } else if [
        "lookslikeaverificationcode",
        "doesn'tlooklikethefullcode",
        "That'sawebaddress",
        "Thataddressonlyworks",
    ]
    .iter()
    .any(|m| flat.contains(m))
    {
        Some(Reply::Invalid)
    } else {
        None
    }
}

fn send_keys(stdin: &Arc<Mutex<Option<ChildStdin>>>, keys: &str) {
    if let Some(w) = stdin.lock().unwrap().as_mut() {
        let _ = w.write_all(keys.as_bytes());
        let _ = w.flush();
    }
}

/// Sends a code to setup-token. Returns why it was turned away, if it was; the
/// reason is also kept as the session's notice for the console and the phone.
fn submit(
    shared: &Arc<Mutex<Shared>>,
    stdin: &Arc<Mutex<Option<ChildStdin>>>,
    code: &str,
) -> Result<(), String> {
    {
        let mut s = shared.lock().unwrap();
        if s.phase != Phase::Waiting {
            return Err(match s.phase {
                Phase::Exchanging => "Already checking a code.".into(),
                Phase::Done => "Already signed in.".into(),
                _ => "Sign-in isn't ready for a code yet.".into(),
            });
        }
        let code = match check_code(code, s.state.as_deref()) {
            Ok(c) => c,
            Err(e) => {
                s.notice = Some(e.into());
                s.attempt += 1;
                return Err(e.into());
            }
        };
        s.set_phase(Phase::Exchanging);
        s.notice = None;
        s.sent = true;
        drop(s);
        // Claude Code's input takes a burst of text as a paste and keeps the Enter
        // inside it, so the code would sit there unsent: Enter goes on its own.
        send_keys(stdin, &code);
    }
    std::thread::sleep(std::time::Duration::from_millis(400));
    send_keys(stdin, "\r");
    Ok(())
}

fn status_json(s: &Shared) -> String {
    let phase = match s.phase {
        Phase::Starting => "starting",
        Phase::Waiting => "waiting",
        Phase::Exchanging => "checking",
        Phase::Done => "done",
        Phase::Failed => "failed",
    };
    serde_json::json!({
        "phase": phase,
        "link": s.link,
        "notice": s.notice,
        "attempt": s.attempt,
        "error": s.error,
    })
    .to_string()
}

fn serve(
    srv: Arc<tiny_http::Server>,
    path: String,
    shared: Arc<Mutex<Shared>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    notify: Sender<()>,
) {
    std::thread::spawn(move || {
        while let Ok(req) = srv.recv() {
            let (path, shared, stdin, notify) =
                (path.clone(), shared.clone(), stdin.clone(), notify.clone());
            // Each request on its own thread: tiny_http has no read timeout, so
            // a client that stops partway through sending a code holds up only
            // its own request, not the page and status for everyone else.
            std::thread::spawn(move || respond(req, &path, &shared, &stdin, &notify));
        }
    });
}

fn respond(
    mut req: tiny_http::Request,
    path: &str,
    shared: &Arc<Mutex<Shared>>,
    stdin: &Arc<Mutex<Option<ChildStdin>>>,
    notify: &Sender<()>,
) {
    let header = |v: &str| tiny_http::Header::from_bytes("content-type", v).unwrap();
    let (page, status, avatar) = (
        format!("/{path}"),
        format!("/{path}/status"),
        format!("/{path}/avatar.svg"),
    );
    let url = req.url().to_string();
    let response = if url == avatar {
        match std::fs::read(AVATAR) {
            Ok(b) => tiny_http::Response::from_data(b).with_header(header("image/svg+xml")),
            Err(_) => tiny_http::Response::from_data(vec![]).with_status_code(404),
        }
    } else if url == status {
        let body = status_json(&shared.lock().unwrap());
        tiny_http::Response::from_data(body.into_bytes())
            .with_header(header("application/json"))
            .with_header(tiny_http::Header::from_bytes("cache-control", "no-store").unwrap())
    } else if url == page && *req.method() == tiny_http::Method::Post {
        let mut body = String::new();
        let _ = req.as_reader().take(4096).read_to_string(&mut body);
        let code = body
            .split('&')
            .find_map(|kv| kv.strip_prefix("code="))
            .map(url_decode)
            .unwrap_or_default();
        let result = submit(shared, stdin, &code);
        let _ = notify.send(());
        let body = serde_json::json!({ "ok": result.is_ok(), "error": result.err() });
        tiny_http::Response::from_data(body.to_string().into_bytes())
            .with_header(header("application/json"))
    } else if url == page {
        let link = shared.lock().unwrap().link.clone().unwrap_or_default();
        // The page carries the sign-in link: not cached, not framed.
        let h = |k: &str, v: &str| tiny_http::Header::from_bytes(k, v).unwrap();
        tiny_http::Response::from_data(phone_page(&link, path).into_bytes())
            .with_header(header("text/html; charset=utf-8"))
            .with_header(h("referrer-policy", "no-referrer"))
            .with_header(h("cache-control", "no-store"))
            .with_header(h("x-content-type-options", "nosniff"))
            .with_header(h("x-frame-options", "DENY"))
    } else {
        tiny_http::Response::from_data(b"Not found".to_vec()).with_status_code(404)
    };
    let _ = req.respond(response);
}

/// `ab-live signin-check`, run by the boot test: drives the phone sign-in as far
/// as it goes without an account, against the Claude Code on this image. The
/// image takes Claude Code's stable release at build time, and this flow reads
/// setup-token's output (its link, its replies), which a new release can
/// change. Checks that setup-token's link is found, that the phone page serves
/// it, that a code that can't be exchanged is read as rejected, and that the
/// retry brings a new link. The made-up code reaches Claude's token server
/// once and is refused there, as a mistyped code would be.
pub fn check() -> i32 {
    use std::time::{Duration, Instant};
    let (tx, _rx) = std::sync::mpsc::channel();
    let session = match Session::start(tx) {
        Ok(s) => s,
        Err(e) => {
            println!("FAIL setup-token starts ({e})");
            println!("signin-check: failed");
            return 1;
        }
    };
    // Waits for a condition on the session; stops early once it has failed.
    let wait = |secs: u64, f: &dyn Fn(&Shared) -> bool| -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(secs) {
            {
                let s = session.shared.lock().unwrap();
                if f(&s) {
                    return true;
                }
                if s.phase == Phase::Failed {
                    return false;
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        false
    };
    let mut failures = 0;
    let mut check = |ok: bool, what: &str| {
        println!("{} {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            failures += 1;
        }
        ok
    };
    let report = |failures: i32| {
        let s = session.shared.lock().unwrap();
        if let Some(e) = &s.error {
            println!("setup-token: {e}");
        }
        if failures == 0 {
            println!("signin-check: passed");
            0
        } else {
            println!("signin-check: failed");
            1
        }
    };

    if !check(
        wait(START_LIMIT.as_secs(), &|s| {
            s.phase == Phase::Waiting && s.state.is_some()
        }),
        "setup-token's sign-in link is found, with its state",
    ) {
        return report(failures);
    }
    let first = session.shared.lock().unwrap().state.clone();

    // The phone page, fetched as the phone would, over this machine's own port.
    let page = if wait(15, &|s| s.page.is_some()) {
        let url = session
            .shared
            .lock()
            .unwrap()
            .page
            .clone()
            .unwrap_or_default();
        let path = url.rsplit('/').next().unwrap_or("").to_string();
        let mut body = String::new();
        if let Ok(mut c) = std::net::TcpStream::connect(("127.0.0.1", PORT)) {
            let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = write!(c, "GET /{path} HTTP/1.0\r\nHost: localhost\r\n\r\n");
            let _ = c.read_to_string(&mut body);
        }
        body
    } else {
        String::new()
    };
    check(
        page.contains("Sign in to Claude") && page.contains("/oauth/authorize"),
        "the phone page serves the sign-in link",
    );

    let code = format!("agentbootbootcheck#{}", first.clone().unwrap_or_default());
    check(
        session.submit(&code).is_ok(),
        "a code in setup-token's format is sent",
    );
    if !check(
        wait(CHECK_LIMIT.as_secs() + 15, &|s| {
            s.attempt >= 1 && s.notice.as_deref() == Some(REJECTED)
        }),
        "Claude Code's reply to a refused code is read as rejected",
    ) {
        return report(failures);
    }
    check(
        wait(START_LIMIT.as_secs(), &|s| {
            s.phase == Phase::Waiting && s.state.is_some() && s.state != first
        }),
        "the retry brings a new sign-in link",
    );
    report(failures)
}

/// Hands the token to Claude Code from now on: new shells, ab-claude, ab-status.
/// Avoids `std::env::set_var` here because this is called from a background
/// thread while other threads spawn subprocesses; `/run/agentboot/claude.env`
/// is the shared source of truth.
pub fn apply_token(token: &str) {
    let expires = rfc3339(now_secs() + TOKEN_DAYS * 86_400);
    write_token_env(token);
    let mut state = boot_state().unwrap_or_default();
    state.claude = Some(Expiry { expires });
    write_state(&state);
}

/// Writes a token into the configuration slot on the stick this booted from,
/// keeping everything else in it. Fails on read-only media (a DVD, a VM's
/// virtual CD), which the caller reports.
pub fn remember_on_stick(token: &str) -> Result<(), String> {
    let expires = boot_state()
        .and_then(|s| s.claude)
        .map(|c| c.expires)
        .unwrap_or_else(|| rfc3339(now_secs() + TOKEN_DAYS * 86_400));
    let devices = boot_devices();
    if devices.is_empty() {
        return Err("the stick wasn't found".into());
    }
    let mut last = String::new();
    for dev in devices {
        let p = Path::new(&dev);
        match read_slot(p) {
            Ok(existing) => {
                let e = existing.unwrap_or(StickConfig {
                    version: 1,
                    written: String::new(),
                    claude: None,
                    wifi: vec![],
                    ssh_keys: vec![],
                    keyboard: "us".into(),
                    timezone: current_zone(),
                });
                let config = StickConfig {
                    written: now_rfc3339(),
                    claude: Some(ClaudeToken {
                        token: token.to_string(),
                        expires: expires.clone(),
                    }),
                    ..e
                };
                match write_slot(p, Some(&config)) {
                    Ok(()) => return Ok(()),
                    Err(e) => last = format!("couldn't write to the stick ({e})"),
                }
            }
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}

/// The live system's time zone, from /etc/localtime's link (UTC if unset).
fn current_zone() -> String {
    std::fs::read_link("/etc/localtime")
        .ok()
        .and_then(|p| {
            p.to_str()
                .and_then(|s| s.split("zoneinfo/").nth(1))
                .map(str::to_string)
        })
        .unwrap_or_else(|| "UTC".into())
}

/// A QR code as half-block lines: dark modules on a light quiet zone, square in a 1:2 cell.
pub fn qr_lines(text: &str) -> Vec<String> {
    let Ok(code) = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::L)
    else {
        return vec![];
    };
    let n = code.width();
    let colors = code.to_colors();
    if crate::tui::text_console() {
        // The text console has no half blocks: each module is two coloured
        // spaces, square in a 1:2 cell, with a quiet zone of two modules.
        let (light, dark) = ("\x1b[47m  ", "\x1b[40m  ");
        let quiet = 2usize;
        let size = n + quiet * 2;
        return (0..size)
            .map(|y| {
                let mut line: String = (0..size)
                    .map(|x| {
                        let inside = x >= quiet && y >= quiet && x < n + quiet && y < n + quiet;
                        let d =
                            inside && colors[(y - quiet) * n + (x - quiet)] == qrcode::Color::Dark;
                        if d {
                            dark
                        } else {
                            light
                        }
                    })
                    .collect();
                line += "\x1b[0m";
                line
            })
            .collect();
    }
    let quiet = 2usize;
    let size = n + quiet * 2;
    let dark = |x: usize, y: usize| {
        x >= quiet
            && y >= quiet
            && x < n + quiet
            && y < n + quiet
            && colors[(y - quiet) * n + (x - quiet)] == qrcode::Color::Dark
    };
    let (light_fg, dark_fg, light_bg, dark_bg) = (
        "\x1b[38;2;244;255;249m",
        "\x1b[38;2;11;17;36m",
        "\x1b[48;2;244;255;249m",
        "\x1b[48;2;11;17;36m",
    );
    let mut lines = Vec::new();
    let mut y = 0;
    while y < size {
        let mut line = String::new();
        for x in 0..size {
            let top = dark(x, y);
            let bottom = y + 1 < size && dark(x, y + 1);
            line += if top { dark_fg } else { light_fg };
            line += if bottom { dark_bg } else { light_bg };
            line.push('▀');
        }
        line += "\x1b[0m";
        lines.push(line);
        y += 2;
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_only_complete_links_and_tokens() {
        let link = "https://claude.com/cai/oauth/authorize?code=true&state=Ab9";
        let out = format!("x\x1b]8;id=1;{link}\x07click\x1b]8;;\x07");
        assert_eq!(find_links(&out), vec![link.to_string()]);
        // cut inside the link: no link yet, rather than one with a cut state
        assert!(find_links(&out[..out.find("state=").unwrap() + 8]).is_empty());
        let tok = "sk-ant-oat01-AbCdEf_123-456789012345678901234567890";
        assert_eq!(
            find_token(&format!("Your token: {tok}\r\n")).as_deref(),
            Some(tok)
        );
        assert_eq!(find_token(&format!("Your token: {tok}")), None); // may continue
        assert_eq!(find_token("sk-ant-oat "), None);
    }

    #[test]
    fn strips_every_kind_of_escape() {
        assert_eq!(strip_ansi("\x1b[2~OAuth error"), "OAuth error");
        assert_eq!(strip_ansi("\x1b[38;2;1;2;3mok\x1b[0m"), "ok");
        assert_eq!(
            strip_ansi("\x1b]8;;https://x\x1b\\link\x1b]8;;\x1b\\ end"),
            "link end"
        );
        assert_eq!(strip_ansi("\x1b7saved\x1b8"), "saved");
    }

    #[test]
    fn decodes_text_across_reads() {
        let mut t = Utf8Stream::default();
        let bytes = "✘ no".as_bytes();
        assert_eq!(t.push(&bytes[..1]), "");
        assert_eq!(t.push(&bytes[1..]), "✘ no");
        assert_eq!(t.push(b"a\xffb"), "a\u{fffd}b");
    }

    #[test]
    fn checks_codes_as_setup_token_does() {
        let st = Some("S7aTe");
        assert_eq!(check_code("123456", st), Err(VERIFICATION_CODE));
        assert_eq!(check_code(" 123-456 ", st), Err(VERIFICATION_CODE));
        assert_eq!(check_code("abcdefghijklmnop", st), Err(PARTIAL));
        assert_eq!(check_code("abc#", st), Err(PARTIAL));
        assert_eq!(check_code("a#b#c", st), Err(PARTIAL));
        assert!(check_code("https://claude.ai/x#y", st).is_err());
        assert_eq!(check_code("Xk3vQ9pL#0ldSt4te", st), Err(STALE));
        assert_eq!(
            check_code(" Xk3vQ9pL #S7aTe\n", st).as_deref(),
            Ok("Xk3vQ9pL#S7aTe")
        );
        assert_eq!(
            check_code("Xk3vQ9pL#any", None).as_deref(),
            Ok("Xk3vQ9pL#any")
        );
    }

    #[test]
    fn reads_the_state_from_a_full_link() {
        let l =
            "https://claude.com/cai/oauth/authorize?code=true&client_id=x&state=Ab_9-z&scope=user";
        assert_eq!(link_state(l).as_deref(), Some("Ab_9-z"));
        assert_eq!(
            link_state("https://claude.ai/oauth/authorize?Ichallenge"),
            None
        );
    }

    #[test]
    fn reads_claude_codes_replies() {
        // as Claude Code 2.1.332 draws them: words split by cursor movements
        let rejected =
            "\x1b[31m✘\x1b[1COAuth\x1b[1Cerror:\x1b[1CThat\x1b[1Ccode\x1b[1Cwasn't\x1b[1Caccepted.";
        assert_eq!(reply(rejected), Some(Reply::Rejected));
        let partial = "✘ That\x1b[1Cdoesn't\x1b[1Clook\x1b[1Clike\x1b[1Cthe\x1b[1Cfull\x1b[1Ccode";
        assert_eq!(reply(partial), Some(Reply::Invalid));
        assert_eq!(reply("Finishing sign-in…"), None);
    }

    #[test]
    fn decodes_form_values() {
        assert_eq!(url_decode("abc%23def+g"), "abc#def g");
        assert_eq!(url_decode("100%zz%"), "100%zz%");
        assert_eq!(url_decode("%a\u{e9}x"), "%a\u{e9}x"); // no panic on a multibyte char
        assert_eq!(url_decode("%E2%9C%98"), "✘");
    }

    #[test]
    fn qr_is_square_ish() {
        let l = qr_lines("http://192.168.1.2:4815/abcdef");
        assert!(!l.is_empty());
        assert!(l.len() * 2 >= 25);
    }
}
