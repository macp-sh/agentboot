//! What the stick knows about itself, and `ab-status`:
//!   ab-status           the status block, as the console shows it
//!   ab-status --line    one short line for tmux's status bar
//!   ab-status --claude  one line for Claude Code's status line (statusLine in settings.json)

use crate::boot::BootState;
use crate::tui::{colours, faint, ink, muted};
use crate::util::{now_secs, parse_rfc3339, printable, sh};
use std::path::Path;

pub const RUN: &str = "/run/agentboot";

pub fn boot_state() -> Option<BootState> {
    std::fs::read_to_string(format!("{RUN}/state.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
}

pub struct Net {
    pub online: bool,
    pub address: Option<String>,
    /// The connection in use, e.g. "Home Wi-Fi" or "Wired".
    pub via: Option<String>,
    pub has_wifi: bool,
}

/// Splits nmcli's terse output, where ":" inside a field is escaped as "\:".
pub fn nm_fields(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut esc = false;
    for c in line.chars() {
        if esc {
            out.last_mut().unwrap().push(c);
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == ':' {
            out.push(String::new());
        } else {
            out.last_mut().unwrap().push(c);
        }
    }
    out
}

pub fn network() -> Net {
    let devices: Vec<Vec<String>> = sh(&[
        "nmcli",
        "-t",
        "-f",
        "DEVICE,TYPE,STATE,CONNECTION",
        "device",
    ])
    .lines()
    .map(nm_fields)
    .collect();
    let up = devices.iter().find(|d| {
        d.get(2).map(String::as_str) == Some("connected")
            && d.get(1).map(String::as_str) != Some("loopback")
    });
    let address = sh(&["ip", "-4", "-o", "addr", "show", "scope", "global"])
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(3))
        .and_then(|a| a.split('/').next())
        .map(String::from);
    let connectivity = sh(&["nmcli", "networking", "connectivity"]);
    Net {
        online: connectivity == "full" || (address.is_some() && connectivity != "none"),
        via: up.map(|d| {
            if d[1] == "ethernet" {
                "Wired".to_string()
            } else if d.get(3).is_some_and(|s| !s.is_empty()) {
                printable(&d[3])
            } else {
                d[1].clone()
            }
        }),
        address,
        has_wifi: devices
            .iter()
            .any(|d| d.get(1).map(String::as_str) == Some("wifi")),
    }
}

pub struct Signin {
    pub ok: bool,
    /// Days left on the stick's token, when signed in with one.
    pub days: Option<i64>,
    pub text: String,
}

/// Signed in: a token from the slot or the sign-in screen that has not expired, or a /login session.
/// (`claude auth status` does not validate a token, so expiry is what is known.)
pub fn signin() -> Signin {
    let token_set = std::env::var("CLAUDE_CODE_OAUTH_TOKEN").is_ok_and(|t| !t.is_empty())
        || Path::new(&format!("{RUN}/claude.env")).exists();
    if let (Some(claude), true) = (boot_state().and_then(|s| s.claude), token_set) {
        let days = parse_rfc3339(&claude.expires)
            .map(|e| (e - now_secs()).div_euclid(86_400))
            .unwrap_or(-1);
        if days < 0 {
            return Signin {
                ok: false,
                days: None,
                text: format!("token expired {}", claude.expires.get(..10).unwrap_or("")),
            };
        }
        return Signin {
            ok: true,
            days: Some(days),
            text: format!("{days} days left"),
        };
    }
    if Path::new("/root/.claude/.credentials.json").exists() {
        return Signin {
            ok: true,
            days: None,
            text: "signed in".into(),
        };
    }
    Signin {
        ok: false,
        days: None,
        text: "not signed in".into(),
    }
}

pub struct Disk {
    pub name: String,
    pub size: String,
    pub model: String,
    /// Part of the drive the live system booted from (boot::boot_disks).
    pub boot: bool,
}

/// The machine's disks, without loop devices or zram. The drive the live
/// system booted from is marked, not hidden: a boot drive's own disk must not
/// look like a disk that is free to work on.
pub fn disks() -> Vec<Disk> {
    let out = sh(&["lsblk", "-J", "-d", "-o", "NAME,SIZE,MODEL,TYPE"]);
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&out) else {
        return vec![];
    };
    let boot = crate::boot::boot_disks();
    v["blockdevices"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|d| d["type"] == "disk")
                .filter_map(|d| {
                    let name = d["name"].as_str()?.to_string();
                    (!name.starts_with("zram")).then(|| Disk {
                        boot: boot.contains(&name),
                        size: d["size"].as_str().unwrap_or("").into(),
                        model: printable(d["model"].as_str().unwrap_or("").trim()),
                        name,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn ssh_on() -> bool {
    boot_state().is_some_and(|s| s.ssh)
}

/// Whether /mnt holds a mounted system, and whether it is read-only.
pub fn mount_state() -> (bool, bool) {
    let opts = sh(&["findmnt", "-n", "-o", "OPTIONS", "/mnt"]);
    (!opts.is_empty(), opts.split(',').any(|o| o == "ro"))
}

/// The home screen's machine block: SSH when it is on, and the disks. The
/// network and sign-in show beside their menu items instead.
pub fn status_lines() -> Vec<String> {
    let label = |s: &str| muted(&format!("{s:<9}"));
    let mut lines = Vec::new();
    if ssh_on() {
        let n = network();
        lines.push(format!(
            "{}{}",
            label("ssh"),
            ink(&format!(
                "root@{}",
                n.address.as_deref().unwrap_or("<address>")
            ))
        ));
    }
    let d = disks();
    if d.is_empty() {
        lines.push(format!("{}{}", label("disks"), faint("none found")));
    }
    for (i, x) in d.iter().enumerate() {
        let branch = faint(if i == d.len() - 1 { "└─" } else { "├─" });
        let lead = if i == 0 {
            label("disks")
        } else {
            " ".repeat(9)
        };
        lines.push(format!(
            "{lead}{branch} {}{}{}",
            ink(&format!("{:<9}", x.name)),
            muted(&format!("{:<7}", x.size)),
            if x.boot {
                muted("boot device")
            } else {
                faint(&x.model)
            }
        ));
    }
    lines
}

// tmux reads #[...] styles, not ANSI escapes, from #(command) output.
fn tmux_style(hex: &str, s: &str) -> String {
    format!("#[fg={hex}]{s}#[default]")
}

fn line() -> String {
    let c = colours();
    let n = network();
    let si = signin();
    let mut parts = vec![if n.online {
        tmux_style(&c.success, n.address.as_deref().unwrap_or("online"))
    } else {
        tmux_style(&c.warning, "offline")
    }];
    // only when it needs doing: a green "claude" told you nothing
    if !si.ok {
        parts.push(tmux_style(&c.warning, "sign in"));
    }
    if ssh_on() {
        parts.push("ssh".into());
    }
    // The clock comes from here, not tmux's own %H:%M: the tmux server keeps
    // the zone it started with (glibc re-reads /etc/localtime only when TZ
    // changes), and the zone can be set later, from the IP address.
    let now = crate::util::sh(&["date", "+%H:%M %Z"]);
    if let Some((time, zone)) = now.split_once(' ') {
        parts.push(format!(
            "{}  {}",
            tmux_style(&c.ink, time),
            tmux_style(&c.muted, zone)
        ));
    }
    parts.join("  ")
}

/// What Claude Code's status line shows about this machine.
struct Facts {
    online: bool,
    /// The mounted system's name ("Debian 13") and whether it is writable.
    mounted: Option<(String, bool)>,
    signed_in: bool,
    days_left: Option<i64>,
}

/// "Debian 13" from the mounted system's os-release: parsed, never sourced.
fn mounted_os() -> String {
    let text = std::fs::read_to_string("/mnt/etc/os-release").unwrap_or_default();
    let field = |k: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")))
            .map(|v| v.trim_matches('"').to_string())
    };
    let name = field("NAME")
        .and_then(|n| n.split_whitespace().next().map(String::from))
        .unwrap_or_else(|| "disk".into());
    match field("VERSION_ID") {
        Some(v) => format!("{name} {v}"),
        None => name,
    }
}

/// Claude Code's status line, from the JSON it sends on stdin (model, effort,
/// context window) and this machine's facts. One line, values only, colour
/// only for state: the theme's warning yellow needs attention (context 60%+,
/// a writable disk, sign-in within 14 days), its danger red is a problem
/// (context 80%+, offline, signed out). Things with nothing to do aren't shown.
///   Opus 5.5 · medium effort · █░░░░ 7% of 1M · Debian 13 read-only
fn claude_line(input: &serde_json::Value, f: &Facts) -> String {
    use crate::tui::{bad, faint, ink, muted, warn};
    let mut parts: Vec<String> = Vec::new();
    let s = |p: &str| input.pointer(p).and_then(|v| v.as_str()).map(String::from);
    if let Some(m) = s("/model/display_name").or_else(|| s("/model/id")) {
        parts.push(ink(&m));
    }
    if let Some(e) = s("/effort/level") {
        parts.push(muted(&format!("{e} effort")));
    }
    if let Some(pct) = input
        .pointer("/context_window/used_percentage")
        .and_then(|v| v.as_f64())
    {
        let pct = pct as u64;
        let max = input
            .pointer("/context_window/context_window_size")
            .and_then(|v| v.as_u64())
            .map(|m| match m {
                1_000_000.. => format!(" of {}M", m / 1_000_000),
                1_000.. => format!(" of {}k", m / 1_000),
                _ => String::new(),
            })
            .unwrap_or_default();
        let filled = (((pct + 10) / 20).min(5)).max(u64::from(pct > 0)) as usize;
        let (full, empty) = if crate::tui::text_console() {
            ("#", "-")
        } else {
            ("█", "░")
        };
        let meter = format!(
            "{}{} {pct}%{max}",
            full.repeat(filled),
            empty.repeat(5 - filled)
        );
        parts.push(match pct {
            80.. => bad(&meter),
            60.. => warn(&meter),
            _ => muted(&meter),
        });
    }
    if let Some((os, rw)) = &f.mounted {
        parts.push(if *rw {
            warn(&format!("{os} writable"))
        } else {
            muted(&format!("{os} read-only"))
        });
    }
    if !f.online {
        parts.push(bad("offline"));
    }
    if !f.signed_in {
        parts.push(bad("signed out"));
    } else if let Some(d) = f.days_left.filter(|d| *d < 14) {
        parts.push(warn(&format!("sign-in {d}d left")));
    }
    parts.join(&format!(" {} ", faint("·")))
}

pub fn main(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--line") {
        print!("{}", line());
    } else if args.iter().any(|a| a == "--claude") {
        let mut input = String::new();
        let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
        let input = serde_json::from_str(&input).unwrap_or(serde_json::Value::Null);
        let (mounted, ro) = mount_state();
        let si = signin();
        let facts = Facts {
            online: network().online,
            mounted: mounted.then(|| (mounted_os(), !ro)),
            signed_in: si.ok,
            days_left: si.days,
        };
        print!("{}", claude_line(&input, &facts));
    } else {
        println!("{}", status_lines().join("\n"));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(s: &str) -> String {
        let mut out = String::new();
        let mut esc = false;
        for c in s.chars() {
            match (esc, c) {
                (false, '\x1b') => esc = true,
                (true, c) if c.is_ascii_alphabetic() => esc = false,
                (true, _) => {}
                (false, c) => out.push(c),
            }
        }
        out
    }

    #[test]
    fn claude_line_shows_values_and_only_what_needs_doing() {
        let input = serde_json::json!({
            "model": {"display_name": "Opus 5.5"},
            "effort": {"level": "medium"},
            "context_window": {"used_percentage": 7, "context_window_size": 1000000}
        });
        let calm = Facts {
            online: true,
            mounted: Some(("Debian 13".into(), false)),
            signed_in: true,
            days_left: Some(300),
        };
        assert_eq!(
            plain(&claude_line(&input, &calm)),
            "Opus 5.5 · medium effort · █░░░░ 7% of 1M · Debian 13 read-only"
        );
        let attention = Facts {
            online: false,
            mounted: Some(("Debian 13".into(), true)),
            signed_in: true,
            days_left: Some(9),
        };
        assert_eq!(
            plain(&claude_line(&input, &attention)),
            "Opus 5.5 · medium effort · █░░░░ 7% of 1M · Debian 13 writable · offline · sign-in 9d left"
        );
        let nothing = Facts {
            online: true,
            mounted: None,
            signed_in: false,
            days_left: None,
        };
        assert_eq!(
            plain(&claude_line(&serde_json::Value::Null, &nothing)),
            "signed out"
        );
    }

    #[test]
    fn nmcli_fields_unescape_colons() {
        assert_eq!(
            nm_fields(r"*:My\:Net:80:WPA2"),
            vec!["*", "My:Net", "80", "WPA2"]
        );
        assert_eq!(
            nm_fields("wlan0:wifi:connected:Home"),
            vec!["wlan0", "wifi", "connected", "Home"]
        );
    }
}
