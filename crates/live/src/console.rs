//! ab-console: the stick's home screen, in tmux window 1.
//!
//! Every boot lands here. It opens Wi-Fi by itself when there is no network,
//! then Claude sign-in when there is no valid token, then counts down into
//! Claude Code. Claude Code, the shell and ab-mount need the terminal to
//! themselves, so the console exits with a code naming the next program and
//! ab-window (the loop in tmux window 1) runs it, then starts the console again.
//!   ab-console          home (and the first-boot steps)
//!   ab-console wifi     straight to Wi-Fi
//!   ab-console signin   straight to sign-in

use crate::signin::{qr_lines, remember_on_stick, Phase, Session};
use crate::status::{mount_state, network, nm_fields, signin as signin_state, status_lines, RUN};
use crate::tui::*;
use crate::util::{printable, run, sh};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::path::Path;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

const HANDOFF_MOUNT: i32 = 12;
/// The mode Claude Code starts in, chosen on the menu; ab-claude reads it.
const CLAUDE_MODE: &str = "/run/agentboot/claude-mode";

const ITEMS: [&str; 7] = [
    "Start Claude Code",
    "Shell",
    "Wi-Fi",
    "Sign in to Claude",
    "Mount disks",
    "Reboot",
    "Power off",
];

#[derive(PartialEq, Clone, Copy)]
enum Screen {
    Home,
    Wifi,
    Signin,
}

#[derive(PartialEq, Clone, Copy)]
enum WifiMode {
    List,
    Pass,
    Ssid,
}

struct Wifi {
    ssid: String,
    signal: u32,
    secure: bool,
    saved: bool,
    active: bool,
}

/// When the home status was gathered, the menu's hints and the status lines.
type HomeStatus = (Instant, [String; 7], Vec<String>);

struct App {
    screen: Screen,
    sel: usize,
    countdown: Option<(u32, Instant)>,
    message: String,
    nets: Vec<Wifi>,
    wsel: usize,
    wmode: WifiMode,
    input: String,
    target: String,
    session: Option<Session>,
    session_rx: Option<Receiver<()>>,
    remember: bool,
    typing: bool,
    first_boot: bool,
    done_at: Option<Instant>,
    exit: Option<i32>,
    /// Claude Code's starting mode: auto or bypassPermissions.
    mode: &'static str,
    /// Whether the stick can be written, so a token can be saved on it.
    can_save: bool,
    status_cache: std::cell::RefCell<Option<HomeStatus>>,
    /// A Wi-Fi scan running on its thread.
    scan_rx: Option<Receiver<(Vec<Wifi>, bool)>>,
    has_wifi: bool,
    /// The typed network is hidden (Other network).
    hidden: bool,
    /// The password being typed is for a saved network.
    target_saved: bool,
    /// Sign-in was asked for while offline: open it once connected.
    then_signin: bool,
    /// When Wi-Fi was last scanned; an empty list rescans by itself.
    last_scan: Instant,
    /// First boot came up offline before a Wi-Fi card was ready: open Wi-Fi when one appears.
    watch_wifi: bool,
    last_watch: Instant,
    /// First boot came up offline: NetworkManager may still be on DHCP or a saved
    /// Wi-Fi network. Signalled once it has tried everything it can by itself.
    settled: Option<Receiver<()>>,
}

impl App {
    // ---------- home ----------

    /// State beside the menu item that acts on it, shown once: the network by
    /// Wi-Fi, the sign-in by Sign in, a mount by Mount disks. Already styled.
    fn hints(&self) -> [String; 7] {
        let n = network();
        let si = signin_state();
        let (mounted, ro) = mount_state();
        [
            String::new(), // the starting mode, drawn in home_body (it changes with ← →)
            String::new(),
            if n.online {
                muted(&n.via.unwrap_or_default())
            } else {
                warn("offline")
            },
            match (si.ok, si.days) {
                (true, Some(d)) => muted(&format!("{d} days left")),
                (true, None) => muted("signed in"),
                (false, _) => warn(&si.text),
            },
            if mounted {
                muted(if ro {
                    "mounted, read-only"
                } else {
                    "mounted, writable"
                })
            } else {
                String::new()
            },
            String::new(),
            String::new(),
        ]
    }

    /// The machine's status and the menu's hints, refreshed at most every 4 s:
    /// gathering them runs nmcli, lsblk and blkid, too slow for every key press.
    fn home_status(&self) -> ([String; 7], Vec<String>) {
        let mut cache = self.status_cache.borrow_mut();
        if let Some((at, h, l)) = cache.as_ref() {
            if at.elapsed() < Duration::from_secs(4) {
                return (h.clone(), l.clone());
            }
        }
        let fresh = (self.hints(), status_lines());
        *cache = Some((Instant::now(), fresh.0.clone(), fresh.1.clone()));
        fresh
    }

    fn home_body(&self) -> Vec<String> {
        let (h, status) = self.home_status();
        let w = 30;
        let mut lines = header();
        lines.extend([String::new(), rule("This machine"), String::new()]);
        lines.extend(status.into_iter().map(|l| format!("  {l}")));
        lines.extend([String::new(), rule("Menu"), String::new()]);
        // lowercase, like Claude Code's own status line ("manual mode on")
        let mode = if self.mode == "bypassPermissions" {
            "skip permissions"
        } else {
            "auto mode"
        };
        for (i, label) in ITEMS.iter().enumerate() {
            let n = i + 1;
            // Coloured as Claude Code colours its modes, in the theme's pastel
            // tones: warning yellow for auto, danger red for skipping permissions.
            let tone = if self.mode == "bypassPermissions" {
                bad(mode)
            } else {
                warn(mode)
            };
            let hint = match (i, i == self.sel) {
                (0, true) => format!("{} {tone} {}", faint("‹"), faint("›")),
                (0, false) => format!("  {tone}"), // where "‹ " sits when selected
                _ => h[i].clone(),
            };
            lines.push(if i == self.sel {
                format!(" {} {}", pill(&format!(" {n}  {label:<w$}"), w + 5), hint)
            } else {
                // three spaces before the hint: the selected row's bar has an
                // end on each side, so its hint starts one column later
                format!(
                    "   {}  {}   {}",
                    faint(&n.to_string()),
                    ink(&format!("{label:<w$}")),
                    hint
                )
            });
        }
        lines.push(String::new());
        lines.push(match self.countdown {
            Some((n, _)) => format!(
                "  {} {}  {}",
                muted("Starting Claude Code in"),
                bold(&mint(&n.to_string())),
                faint("any key to stay here")
            ),
            None => format!("  {}", self.message),
        });
        lines
    }

    /// Claude Code runs in window 2 (ab-claude), so the menu stays in window 1:
    /// start it there in the chosen mode unless it is running, and go to it.
    fn start_claude(&mut self) {
        let _ = std::fs::write(CLAUDE_MODE, self.mode);
        let running = sh(&[
            "tmux",
            "display-message",
            "-p",
            "-t",
            "agentboot:2",
            "#{pane_current_command}",
        ]) == "claude";
        if !running {
            run(&["tmux", "send-keys", "-t", "agentboot:2", "Enter"]);
        }
        select_window(2);
    }

    fn choose(&mut self, i: usize) {
        self.countdown = None;
        self.message.clear();
        match i {
            0 if !network().online => self.open_wifi(),
            0 if !signin_state().ok => self.open_signin(),
            0 => self.start_claude(),
            1 => select_window(3),
            2 => self.open_wifi(),
            3 => self.open_signin(),
            4 => self.exit = Some(HANDOFF_MOUNT),
            5 => {
                leave();
                run(&["systemctl", "reboot"]);
            }
            6 => {
                leave();
                run(&["systemctl", "poweroff"]);
            }
            _ => {}
        }
    }

    fn go_home(&mut self) {
        self.screen = Screen::Home;
        *self.status_cache.borrow_mut() = None;
        if let Some(s) = self.session.take() {
            s.cancel();
        }
        self.session_rx = None;
        if self.first_boot && signin_state().ok {
            self.first_boot = false;
            self.countdown = Some((3, Instant::now()));
        }
    }

    // ---------- wi-fi ----------

    /// Starts a Wi-Fi scan on its own thread (nmcli can take seconds); the
    /// result arrives in `tick`.
    fn start_scan(&mut self, force: bool) {
        if self.scan_rx.is_some() {
            return;
        }
        self.last_scan = Instant::now();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(scan_networks(force));
        });
        self.scan_rx = Some(rx);
    }

    fn open_wifi(&mut self) {
        self.screen = Screen::Wifi;
        self.wmode = WifiMode::List;
        self.input.clear();
        self.message = muted("Scanning...");
        self.start_scan(false);
    }

    fn wifi_body(&self) -> Vec<String> {
        let stars = |signal: u32| {
            let n = match signal {
                76.. => 4,
                51..=75 => 3,
                26..=50 => 2,
                _ => 1,
            };
            ("*".repeat(n), "*".repeat(4 - n))
        };
        let mut lines = header();
        lines.extend([String::new(), rule("Wi-Fi"), String::new()]);
        if self.nets.is_empty() && self.scan_rx.is_none() {
            lines.push(format!(
                "  {}",
                if self.has_wifi {
                    muted("Looking for networks...")
                } else {
                    warn("No Wi-Fi adapter. Plug in Ethernet.")
                }
            ));
        }
        for (i, w) in self.nets.iter().enumerate() {
            let sec = if w.secure { "secured" } else { "open" };
            let tag = if w.active {
                "connected"
            } else if w.saved {
                "saved"
            } else {
                ""
            };
            let name: String = printable(&w.ssid).chars().take(24).collect();
            let (on, off) = stars(w.signal);
            // The bar's left end takes a column, so the selected row's text
            // starts one space in, level with the other rows' text.
            lines.push(if i == self.wsel && self.wmode == WifiMode::List {
                format!(
                    " {}",
                    pill(&format!(" {name:<24} {on}{off}  {sec:<8} {tag}"), 52)
                )
            } else {
                format!(
                    "   {} {}{}  {} {}",
                    ink(&format!("{name:<24}")),
                    mint(&on),
                    faint(&off),
                    muted(&format!("{sec:<8}")),
                    if w.active { good(tag) } else { faint(tag) }
                )
            });
        }
        lines.push(
            if self.wsel == self.nets.len() && self.wmode == WifiMode::List {
                format!(" {}", pill(" Other network...", 52))
            } else {
                format!("   {}", faint("Other network..."))
            },
        );
        lines.push(String::new());
        let cursor = fg(&colours().ink, "█");
        match self.wmode {
            WifiMode::Ssid => lines.push(format!(
                "  {}{}{cursor}",
                muted("Network name  "),
                ink(&self.input)
            )),
            WifiMode::Pass => lines.push(format!(
                "  {}{}{cursor}",
                muted(&format!("Password for {}  ", printable(&self.target))),
                ink(&"*".repeat(self.input.chars().count()))
            )),
            WifiMode::List => {}
        }
        if !self.message.is_empty() {
            lines.push(String::new());
            lines.push(format!("  {}", self.message));
        }
        lines
    }

    /// Joins a network. `saved` uses its profile (with a new password when one is
    /// given); otherwise a new profile is made, and removed again if joining
    /// fails, so a wrong password isn't kept as a saved network.
    fn connect(&mut self, ssid: &str, psk: Option<&str>, saved: bool) {
        let shown = printable(ssid);
        // drop the password prompt while nmcli works, so it can't look unsent
        self.wmode = WifiMode::List;
        self.message = muted(&if psk.is_some() {
            format!("Checking password for {shown}...")
        } else {
            format!("Connecting to {shown}...")
        });
        self.render();
        if let (true, Some(p)) = (saved, psk) {
            run(&[
                "nmcli",
                "connection",
                "modify",
                "id",
                ssid,
                "wifi-sec.psk",
                p,
            ]);
        }
        // -w: give up after 20 s rather than nmcli's default 90
        let mut cmd = if saved {
            vec!["nmcli", "-w", "20", "connection", "up", "id", ssid]
        } else {
            vec!["nmcli", "-w", "20", "device", "wifi", "connect", ssid]
        };
        if let (false, Some(p)) = (saved, psk) {
            cmd.extend(["password", p]);
        }
        if !saved && self.hidden {
            cmd.extend(["hidden", "yes"]);
        }
        let r = run(&cmd);
        self.input.clear();
        if r.ok {
            self.hidden = false;
            self.message = good(&format!("Connected to {shown}."));
            self.render();
            std::thread::sleep(Duration::from_millis(900));
            self.message.clear();
            if std::mem::take(&mut self.then_signin) {
                self.open_signin();
            } else {
                self.after_network();
            }
            return;
        }
        if !saved {
            run(&["nmcli", "connection", "delete", "id", ssid]);
        }
        let err = r
            .err
            .trim()
            .lines()
            .last()
            .unwrap_or("")
            .trim_start_matches("Error: ")
            .to_string();
        let lower = err.to_lowercase();
        if ["secrets", "password", "802-1x", "psk"]
            .iter()
            .any(|k| lower.contains(k))
        {
            // ask again, for a saved network too (its password may have changed)
            self.target = ssid.to_string();
            self.target_saved = saved;
            self.wmode = WifiMode::Pass;
            self.message = bad("Wrong password.");
        } else {
            self.message = bad(&format!("Couldn't connect: {}", printable(&err)));
        }
    }

    /// After the network is up during first boot: sign-in if needed, else home and the countdown.
    fn after_network(&mut self) {
        if self.first_boot && !signin_state().ok {
            self.open_signin();
        } else {
            self.go_home();
        }
    }

    // ---------- sign-in ----------

    fn open_signin(&mut self) {
        self.screen = Screen::Signin;
        self.can_save = crate::boot::stick_writable();
        self.typing = false;
        self.input.clear();
        self.message.clear();
        if let Some(s) = self.session.take() {
            s.cancel();
        }
        if !network().online {
            // nothing to do here offline: get online first, then come back
            self.then_signin = true;
            self.open_wifi();
            return;
        }
        let (tx, rx) = channel();
        match Session::start(tx) {
            Ok(s) => {
                self.session = Some(s);
                self.session_rx = Some(rx);
            }
            Err(e) => self.message = bad(&format!("Couldn't start sign-in: {e}")),
        }
    }

    fn on_session_change(&mut self) {
        let (phase, token) = match &self.session {
            Some(s) => {
                let sh = s.shared.lock().unwrap();
                (sh.phase, sh.token.clone())
            }
            None => return,
        };
        if phase == Phase::Done && self.done_at.is_none() {
            self.message = good("Signed in.");
            if let (true, true, Some(t)) = (self.can_save, self.remember, token) {
                self.message = match remember_on_stick(&t) {
                    Ok(()) => good("Signed in. Token saved."),
                    Err(e) => format!(
                        "{} {}",
                        good("Signed in."),
                        warn(&format!("Token not saved: {e}."))
                    ),
                };
            }
            self.done_at = Some(Instant::now());
        }
    }

    fn signin_body(&self) -> Vec<String> {
        let mut lines = header();
        lines.extend([String::new(), rule("Sign in to Claude"), String::new()]);
        let Some(s) = &self.session else {
            lines.push(format!("  {}", self.message));
            return lines;
        };
        let sh = s.shared.lock().unwrap();
        let notice = sh
            .notice
            .as_deref()
            .filter(|_| matches!(sh.phase, Phase::Waiting | Phase::Starting))
            .map(warn);
        let status = match sh.phase {
            Phase::Starting => muted("Getting ready..."),
            Phase::Waiting if self.typing => muted("Waiting for the code"),
            Phase::Waiting => muted("Waiting for phone"),
            Phase::Exchanging => muted("Checking..."),
            Phase::Done => {
                if self.message.is_empty() {
                    good("Signed in.")
                } else {
                    self.message.clone()
                }
            }
            Phase::Failed => bad("Sign-in stopped."),
        };
        // Only what can be acted on: the QR code and choices while waiting for a
        // code; otherwise just the status.
        if sh.phase != Phase::Waiting {
            lines.push(format!("  {status}"));
            if let Some(n) = notice {
                lines.push(format!("  {n}"));
            }
            if let (Phase::Failed, Some(e)) = (sh.phase, &sh.error) {
                lines.push(format!("  {}", faint(e)));
            }
            return lines;
        }
        let save = if self.can_save {
            format!(
                "{} Save Claude token",
                mint(if self.remember { "[x]" } else { "[ ]" })
            )
        } else {
            String::new()
        };
        if self.typing {
            // For a phone that can't reach this machine: it opens the sign-in link
            // itself, and the code is typed here.
            let qr = sh.link.as_deref().map(qr_lines).unwrap_or_default();
            let room = size().1.saturating_sub(lines.len() + 10);
            if !qr.is_empty() && qr.len() <= room {
                lines.extend(qr.iter().map(|l| format!("  {l}")));
            } else if let Some(link) = &sh.link {
                lines.push(format!("  {}", muted("Open this link on another device:")));
                let cols = size().0.saturating_sub(10).max(20);
                let chars: Vec<char> = link.chars().collect();
                for chunk in chars.chunks(cols) {
                    lines.push(format!("  {}", faint(&chunk.iter().collect::<String>())));
                }
            }
            lines.extend([
                String::new(),
                format!(
                    "  {}{}{}",
                    muted("Code  "),
                    ink(&self.input),
                    fg(&colours().ink, "█")
                ),
            ]);
            if let Some(n) = notice {
                lines.push(format!("  {n}"));
            }
            return lines;
        }
        let qr = sh.page.as_deref().map(qr_lines).unwrap_or_default();
        if qr.is_empty() {
            // the phone page couldn't start: the link-and-type route still works
            lines.push(format!("  {}", warn("Phone page unavailable.")));
            lines.push(format!("  {}", muted("Press L to type the code here.")));
            return lines;
        }
        let text = [
            ink("Scan with your phone"),
            String::new(),
            status,
            notice.unwrap_or_default(),
            String::new(),
            save,
        ];
        let qw = qr.first().map(|l| width(l)).unwrap_or(0);
        for i in 0..qr.len().max(text.len()) {
            lines.push(format!(
                "{}    {}",
                qr.get(i).cloned().unwrap_or_else(|| " ".repeat(qw)),
                text.get(i).cloned().unwrap_or_default()
            ));
        }
        lines
    }

    // ---------- drawing and keys ----------

    fn render(&self) {
        match self.screen {
            // No key hints on the menu: the numbers, the highlight and the
            // countdown's "any key to stay here" already say it.
            Screen::Home => draw(&self.home_body(), &[]),
            Screen::Wifi => draw(
                &self.wifi_body(),
                if self.wmode == WifiMode::List {
                    &[
                        ("↑↓", "Choose"),
                        ("Enter", "Connect"),
                        ("R", "Rescan"),
                        ("Esc", "Back"),
                    ]
                } else if self.wmode == WifiMode::Ssid {
                    &[("Enter", "Next"), ("Esc", "Cancel")]
                } else {
                    &[("Enter", "Connect"), ("Esc", "Cancel")]
                },
            ),
            Screen::Signin => {
                let phase = self
                    .session
                    .as_ref()
                    .map(|s| s.shared.lock().unwrap().phase);
                let keys: &[(&str, &str)] = match phase {
                    Some(Phase::Waiting) if self.typing => &[("Enter", "Send"), ("Esc", "Back")],
                    Some(Phase::Waiting) if self.can_save => &[
                        ("Space", "Save token"),
                        ("L", "Type code here"),
                        ("Esc", "Back"),
                    ],
                    Some(Phase::Waiting) => &[("L", "Type code here"), ("Esc", "Back")],
                    Some(Phase::Failed) | None => &[("Enter", "Try again"), ("Esc", "Back")],
                    Some(Phase::Done) => &[],
                    _ => &[("Esc", "Back")],
                };
                draw(&self.signin_body(), keys)
            }
        }
    }

    fn key(&mut self, k: KeyEvent) {
        if k.kind != KeyEventKind::Press {
            return;
        }
        // a key press means someone is driving: stop switching screens for them
        self.watch_wifi = false;
        if self.message.contains("Getting online") {
            self.message.clear();
        }
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            self.exit = Some(0); // ab-window starts the console again
            return;
        }
        match self.screen {
            Screen::Home => {
                self.message.clear();
                if self.countdown.is_some() {
                    self.countdown = None; // any key stops it
                    if k.code != KeyCode::Enter {
                        return;
                    }
                }
                match k.code {
                    KeyCode::Left | KeyCode::Right if self.sel == 0 => {
                        self.mode = if self.mode == "auto" {
                            "bypassPermissions"
                        } else {
                            "auto"
                        };
                    }
                    KeyCode::Up => self.sel = (self.sel + ITEMS.len() - 1) % ITEMS.len(),
                    KeyCode::Down => self.sel = (self.sel + 1) % ITEMS.len(),
                    KeyCode::Char(c @ '1'..='7') => {
                        self.sel = c as usize - '1' as usize;
                        self.choose(self.sel);
                    }
                    KeyCode::Enter => self.choose(self.sel),
                    _ => {}
                }
            }
            Screen::Wifi => {
                if self.wmode != WifiMode::List {
                    match k.code {
                        KeyCode::Esc => {
                            self.wmode = WifiMode::List;
                            self.input.clear();
                            self.hidden = false;
                            self.message.clear();
                        }
                        KeyCode::Backspace => {
                            self.input.pop();
                        }
                        KeyCode::Enter if self.wmode == WifiMode::Ssid => {
                            if !self.input.is_empty() {
                                self.target = std::mem::take(&mut self.input);
                                self.target_saved = false;
                                self.hidden = true;
                                self.wmode = WifiMode::Pass;
                                self.message.clear();
                            }
                        }
                        KeyCode::Enter => {
                            let (t, p) = (self.target.clone(), std::mem::take(&mut self.input));
                            let saved = self.target_saved;
                            self.connect(&t, (!p.is_empty()).then_some(p.as_str()), saved);
                        }
                        KeyCode::Char(c) => self.input.push(c),
                        _ => {}
                    }
                    return;
                }
                match k.code {
                    KeyCode::Esc => {
                        self.then_signin = false;
                        self.message.clear();
                        self.go_home()
                    }
                    KeyCode::Up => self.wsel = self.wsel.saturating_sub(1),
                    KeyCode::Down => self.wsel = (self.wsel + 1).min(self.nets.len()),
                    KeyCode::Char('r' | 'R') => self.open_wifi(),
                    KeyCode::Enter if self.wsel == self.nets.len() => {
                        self.wmode = WifiMode::Ssid;
                        self.input.clear();
                        self.message.clear();
                    }
                    KeyCode::Enter => {
                        let (ssid, saved, secure) = (
                            self.nets[self.wsel].ssid.clone(),
                            self.nets[self.wsel].saved,
                            self.nets[self.wsel].secure,
                        );
                        self.hidden = false;
                        if saved || !secure {
                            self.connect(&ssid, None, saved);
                        } else {
                            self.target = ssid;
                            self.target_saved = false;
                            self.wmode = WifiMode::Pass;
                            self.input.clear();
                            self.message.clear();
                        }
                    }
                    _ => {}
                }
            }
            Screen::Signin => {
                if self.typing {
                    match k.code {
                        KeyCode::Esc => self.typing = false,
                        KeyCode::Backspace => {
                            self.input.pop();
                        }
                        KeyCode::Enter => {
                            // a refused code stays, to fix rather than retype
                            if let Some(s) = &self.session {
                                if s.submit(&self.input).is_ok() {
                                    self.input.clear();
                                    self.typing = false;
                                }
                            }
                        }
                        KeyCode::Char(c) if !c.is_whitespace() => self.input.push(c),
                        _ => {}
                    }
                    return;
                }
                let phase = self
                    .session
                    .as_ref()
                    .map(|s| s.shared.lock().unwrap().phase);
                match (k.code, phase) {
                    (KeyCode::Esc, _) => self.go_home(),
                    (KeyCode::Enter, Some(Phase::Failed) | None) => self.open_signin(),
                    (KeyCode::Char(' '), Some(Phase::Waiting)) if self.can_save => {
                        self.remember = !self.remember
                    }
                    (KeyCode::Char('l' | 'L'), Some(Phase::Waiting)) => self.typing = true,
                    _ => {}
                }
            }
        }
    }

    /// Timers: the countdown, the post-sign-in pause, sign-in progress.
    fn tick(&mut self) {
        if self
            .settled
            .as_ref()
            .is_some_and(|rx| rx.try_recv().is_ok())
        {
            self.settled = None;
            if self.screen == Screen::Home && self.message.contains("Getting online") {
                self.message.clear();
                let n = network();
                if n.online {
                    self.after_network();
                } else if n.has_wifi {
                    self.open_wifi();
                } else {
                    // the card's driver may not be up yet
                    self.watch_wifi = true;
                }
            }
        }
        if let Some(Ok((nets, has_wifi))) = self.scan_rx.as_ref().map(|rx| rx.try_recv()) {
            self.scan_rx = None;
            self.nets = nets;
            self.has_wifi = has_wifi;
            self.wsel = self.wsel.min(self.nets.len());
            if self.message.contains("Scanning") {
                self.message.clear();
            }
            self.render();
        }
        // an empty list keeps looking, as networks come up after boot
        if self.screen == Screen::Wifi
            && self.wmode == WifiMode::List
            && self.nets.is_empty()
            && self.has_wifi
            && self.last_scan.elapsed() >= Duration::from_secs(3)
        {
            self.start_scan(true);
        }
        if self.watch_wifi
            && self.screen == Screen::Home
            && self.last_watch.elapsed() >= Duration::from_secs(2)
        {
            self.last_watch = Instant::now();
            let n = network();
            if n.online {
                self.watch_wifi = false;
                self.after_network();
            } else if n.has_wifi {
                self.watch_wifi = false;
                self.open_wifi();
            }
        }
        if let Some((n, since)) = self.countdown {
            if self.screen == Screen::Home && since.elapsed() >= Duration::from_secs(1) {
                if n <= 1 {
                    self.countdown = None;
                    self.choose(0);
                } else {
                    self.countdown = Some((n - 1, Instant::now()));
                }
            }
        }
        if self
            .session_rx
            .as_ref()
            .is_some_and(|rx| rx.try_recv().is_ok())
        {
            self.on_session_change();
        }
        if self.session.as_ref().is_some_and(|s| s.check_deadline()) {
            self.render();
        }
        if self.done_at.is_some_and(|t| {
            // long enough to read, longer when something went wrong
            let pause = if self.message.contains("not saved") {
                4000
            } else {
                1400
            };
            t.elapsed() >= Duration::from_millis(pause)
        }) {
            self.done_at = None;
            self.go_home();
        }
    }
}

/// Goes to a window of the shared tmux session (1 menu, 2 Claude Code, 3 shell).
fn select_window(n: u8) {
    run(&["tmux", "select-window", "-t", &format!("agentboot:{n}")]);
}

/// Lists Wi-Fi networks, best first, and whether this machine has a Wi-Fi
/// device at all. `force` makes NetworkManager scan now and wait for it, rather
/// than return its last scan, which is empty just after boot.
fn scan_networks(force: bool) -> (Vec<Wifi>, bool) {
    let has_wifi = sh(&["nmcli", "-t", "-f", "TYPE", "device"])
        .lines()
        .any(|t| t == "wifi");
    let saved: Vec<String> = sh(&["nmcli", "-t", "-f", "NAME,TYPE", "connection", "show"])
        .lines()
        .map(nm_fields)
        .filter(|f| f.get(1).map(String::as_str) == Some("802-11-wireless"))
        .map(|f| f[0].clone())
        .collect();
    let list = sh(&[
        "nmcli",
        "-t",
        "-f",
        "IN-USE,SSID,SIGNAL,SECURITY",
        "device",
        "wifi",
        "list",
        "--rescan",
        if force { "yes" } else { "auto" },
    ]);
    let mut best: Vec<Wifi> = Vec::new();
    for l in list.lines().filter(|l| !l.is_empty()) {
        let f = nm_fields(l);
        if f.len() < 4 || f[1].is_empty() {
            continue;
        }
        let w = Wifi {
            ssid: f[1].clone(),
            signal: f[2].parse().unwrap_or(0),
            secure: !f[3].is_empty() && f[3] != "--",
            saved: saved.contains(&f[1]),
            active: f[0] == "*",
        };
        match best.iter_mut().find(|b| b.ssid == w.ssid) {
            Some(b) if w.signal > b.signal => *b = w,
            Some(_) => {}
            None => best.push(w),
        }
    }
    best.sort_by(|a, b| b.saved.cmp(&a.saved).then(b.signal.cmp(&a.signal)));
    best.truncate(12);
    (best, has_wifi)
}

pub fn main(args: &[String]) -> i32 {
    let _ = std::fs::create_dir_all(RUN);
    let first = format!("{RUN}/console-started");
    let first_boot = !Path::new(&first).exists();
    let _ = std::fs::write(&first, "");
    // the stick's token, for the sign-in state and for Claude Code started after us
    if let Ok(env) = std::fs::read_to_string(format!("{RUN}/claude.env")) {
        if let Some(t) = env.split('\'').nth(1).filter(|t| !t.is_empty()) {
            std::env::set_var("CLAUDE_CODE_OAUTH_TOKEN", t);
        }
    }
    let mut app = App {
        screen: Screen::Home,
        sel: 0,
        countdown: None,
        message: String::new(),
        nets: vec![],
        wsel: 0,
        wmode: WifiMode::List,
        input: String::new(),
        target: String::new(),
        session: None,
        session_rx: None,
        remember: true,
        typing: false,
        first_boot,
        done_at: None,
        exit: None,
        can_save: false,
        mode: if std::fs::read_to_string(CLAUDE_MODE).is_ok_and(|m| m == "bypassPermissions") {
            "bypassPermissions"
        } else {
            "auto"
        },
        scan_rx: None,
        status_cache: Default::default(),
        has_wifi: true,
        hidden: false,
        target_saved: false,
        then_signin: false,
        last_scan: Instant::now(),
        watch_wifi: false,
        last_watch: Instant::now(),
        settled: None,
    };
    // The time zone from the IP address, once online, when none is saved; on
    // its own thread so the console never waits for it.
    std::thread::spawn(|| {
        let done = format!("{RUN}/zone-looked-up");
        for _ in 0..120 {
            if network().online {
                crate::boot::zone_from_ip();
                if Path::new(&done).exists() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_secs(5));
        }
    });
    enter();
    match args.first().map(String::as_str) {
        Some("wifi") => app.open_wifi(),
        Some("signin") => app.open_signin(),
        _ => {
            let n = network();
            if first_boot && !n.online {
                // Decide once NetworkManager has tried every connection it can bring
                // up by itself (`nm-online -s`), not while Ethernet is still on DHCP
                // or a saved Wi-Fi network is joining. Omarchy's first run waits the
                // same way: https://github.com/basecamp/omarchy/blob/master/install/user/first-run/wifi.sh
                // The home countdown into Claude Code waits for that too.
                app.screen = Screen::Home;
                app.message = muted("Getting online...");
                let (tx, rx) = channel();
                std::thread::spawn(move || {
                    run(&["nm-online", "-q", "-s", "-t", "30"]);
                    let _ = tx.send(());
                });
                app.settled = Some(rx);
            } else if first_boot && n.online && !signin_state().ok {
                app.open_signin();
            } else {
                app.go_home();
            }
        }
    }
    let mut last_draw = Instant::now() - Duration::from_secs(10);
    let mut dirty = true;
    loop {
        if let Some(code) = app.exit {
            if let Some(s) = app.session.take() {
                s.cancel();
            }
            leave();
            return code;
        }
        // redraw on change, while signing in (the waiting animation), and every 5 s for status
        let periodic = if app.screen == Screen::Signin {
            Duration::from_millis(400)
        } else {
            Duration::from_secs(5)
        };
        if dirty || last_draw.elapsed() >= periodic {
            app.render();
            last_draw = Instant::now();
            dirty = false;
        }
        if event::poll(Duration::from_millis(200)).unwrap_or(false) {
            match event::read() {
                Ok(Event::Key(k)) => {
                    app.key(k);
                    dirty = true;
                }
                Ok(Event::Resize(..)) => dirty = true,
                _ => {}
            }
        }
        let before = (app.countdown.map(|c| c.0), app.screen as u8);
        app.tick();
        if (app.countdown.map(|c| c.0), app.screen as u8) != before {
            dirty = true;
        }
    }
}
