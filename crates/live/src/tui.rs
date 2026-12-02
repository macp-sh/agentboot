//! Drawing helpers for the console's old-school text UI: true-colour text from
//! the theme, a full-width title bar, ruled sections, the soft-pill selection
//! and a key bar. Plain ANSI on the alternate screen.

use agentboot_core::theme::{self, logo_ansi, parse_logo, render_logo, Colours};
use std::io::Write;
use std::sync::OnceLock;

const THEME: &str = "/usr/share/agentboot/theme.json";
const LOGO: &str = "/usr/share/agentboot/logo.txt";

pub fn colours() -> &'static Colours {
    static C: OnceLock<Colours> = OnceLock::new();
    C.get_or_init(|| {
        std::fs::read_to_string(THEME)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| serde_json::from_value(v["colours"].clone()).ok())
            .unwrap_or_default()
    })
}

pub fn fg(hex: &str, s: &str) -> String {
    theme::fg(hex, s)
}
pub fn bold(s: &str) -> String {
    format!("\x1b[1m{s}\x1b[22m")
}
pub fn ink(s: &str) -> String {
    fg(&colours().ink, s)
}
pub fn muted(s: &str) -> String {
    fg(&colours().muted, s)
}
pub fn faint(s: &str) -> String {
    fg(&colours().faint, s)
}
pub fn mint(s: &str) -> String {
    fg(&colours().mint, s)
}
pub fn good(s: &str) -> String {
    fg(&colours().success, s)
}
pub fn warn(s: &str) -> String {
    fg(&colours().warning, s)
}
pub fn bad(s: &str) -> String {
    fg(&colours().danger, s)
}

/// Visible width: ANSI escapes take no space.
pub fn width(s: &str) -> usize {
    let mut n = 0;
    let mut esc = false;
    for c in s.chars() {
        if esc {
            if c.is_ascii_alphabetic() {
                esc = false;
            }
        } else if c == '\x1b' {
            esc = true;
        } else {
            n += 1;
        }
    }
    n
}

pub fn pad(s: &str, n: usize) -> String {
    let w = width(s);
    if w >= n {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(n - w))
    }
}

pub fn size() -> (usize, usize) {
    crossterm::terminal::size()
        .map(|(c, r)| (c as usize, r as usize))
        .unwrap_or((100, 30))
}

/// The selected row: a mint bar with half-block ends, dark bold text.
/// Whether this is the text-mode boot (GRUB's "Start in text mode", kernel
/// option ab.console=text): the kernel's console, inside tmux, so TERM can't
/// tell. Its 16 colours turn mint-on-night into grey on green, and its fonts
/// have the full block but not the half blocks (checked in QEMU with Fixed,
/// Terminus and VGA fonts), so the pill's ends, the mascot and a half-block
/// QR code can't be drawn there.
pub fn text_console() -> bool {
    static TEXT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TEXT.get_or_init(|| {
        std::fs::read_to_string("/proc/cmdline")
            .is_ok_and(|c| c.split_whitespace().any(|o| o == "ab.console=text"))
    })
}

pub fn pill(text: &str, w: usize) -> String {
    if text_console() {
        // black on green: true-colour mint and night map to grey on green there
        return format!(" \x1b[1;30;42m{}\x1b[0m ", pad(text, w));
    }
    let c = colours();
    format!(
        "{}{}{}",
        fg(&c.mint, "▐"),
        theme::bg(&c.mint, &fg(&c.night, &bold(&pad(text, w)))),
        fg(&c.mint, "▌")
    )
}

/// "── Label ───────" across the screen, inside the margins.
pub fn rule(label: &str) -> String {
    let w = size().0.saturating_sub(8);
    if label.is_empty() {
        return faint(&"─".repeat(w));
    }
    format!(
        "{}{}{}",
        faint("── "),
        mint(label),
        faint(&format!(
            " {}",
            "─".repeat(w.saturating_sub(label.chars().count() + 4))
        ))
    )
}

fn read_trim(path: &str) -> String {
    std::fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

pub fn version() -> String {
    let v = read_trim("/usr/share/agentboot/version");
    if v.is_empty() {
        "dev".into()
    } else {
        v
    }
}

/// The header: logo with name and version, then agent and OS.
pub fn header() -> Vec<String> {
    let logo = std::fs::read_to_string(LOGO)
        .map(|t| logo_ansi(&render_logo(&parse_logo(&t), colours())))
        .unwrap_or_default();
    let text = [
        format!(
            "{} {}",
            bold(&ink("agentboot")),
            faint(&format!("v{}", version()))
        ),
        muted(&format!(
            "claude code {} · ubuntu 24.04",
            read_trim("/usr/share/agentboot/claude-version")
        )),
    ];
    let offset = logo.len().saturating_sub(text.len()) / 2;
    if logo.is_empty() || text_console() {
        return text.to_vec();
    }
    logo.iter()
        .enumerate()
        .map(|(i, l)| {
            format!(
                "{l}  {}",
                i.checked_sub(offset)
                    .and_then(|j| text.get(j))
                    .cloned()
                    .unwrap_or_default()
            )
        })
        .collect()
}

/// A whole screen: body lines, then key hints. Drawn from the top each time.
/// No title bar: each screen's rule names it, and tmux's bar names the stick.
pub fn draw(body: &[String], keys: &[(&str, &str)]) {
    let (w, h) = size();
    // Key hints sit just under the content, aligned with its text, in ink and
    // muted rather than mint: the bottom row belongs to tmux's bar alone. Tools
    // inside other chrome do the same (gum's help line, Omarchy's impala), and
    // none stacks a hint row on another program's status bar.
    let hints = keys
        .iter()
        .map(|(k, v)| format!("{} {}", ink(&bold(k)), muted(v)))
        .collect::<Vec<_>>()
        .join("   ");
    let mut lines = vec![String::new()];
    lines.extend(body.iter().map(|l| format!("    {l}")));
    while lines.last().is_some_and(|l| width(l) == 0) {
        lines.pop();
    }
    if !keys.is_empty() {
        lines.push(String::new());
        lines.push(format!("      {hints}"));
    }
    // One terminal row per line: a longer line would wrap and scroll the screen.
    let rows = h.saturating_sub(1);
    lines.truncate(rows);
    lines.resize(rows, String::new());
    let mut out = String::from("\x1b[H");
    for (i, l) in lines.iter().enumerate() {
        out += &clip(l, w);
        out += "\x1b[K";
        if i + 1 < lines.len() {
            out += "\r\n";
        }
    }
    let mut so = std::io::stdout();
    let _ = so.write_all(out.as_bytes());
    let _ = so.flush();
}

/// A line cut to `cols` visible columns, escapes kept (one column per character).
pub fn clip(s: &str, cols: usize) -> String {
    let mut out = String::new();
    let (mut seen, mut chars) = (0, s.chars().peekable());
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            out.push(c);
            if chars.peek() == Some(&'[') {
                for d in chars.by_ref() {
                    out.push(d);
                    if ('@'..='~').contains(&d) && d != '[' {
                        break;
                    }
                }
            }
            continue;
        }
        if seen == cols {
            continue; // keep later escapes (resets), drop text
        }
        out.push(c);
        seen += 1;
    }
    out
}

pub fn enter() {
    let _ = crossterm::terminal::enable_raw_mode();
    print!("\x1b[?1049h\x1b[?25l"); // alternate screen, hide cursor
    let _ = std::io::stdout().flush();
}

pub fn leave() {
    print!("\x1b[?25h\x1b[?1049l");
    let _ = std::io::stdout().flush();
    let _ = crossterm::terminal::disable_raw_mode();
}
