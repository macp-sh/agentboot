//! ab-boot: applies the stick's configuration slot at boot (ab-boot.service).
//! Reads /AGENTBOOT/SLOT.BIN from the boot medium, found by its volume label,
//! then sets the time zone and keyboard, adds Wi-Fi networks, enables SSH for
//! the listed keys and hands the Claude token to every shell. Writes a
//! secret-free summary to /run/agentboot/state.json for ab-status and the console.

use crate::status::RUN;
use crate::util::{run, sh};
use agentboot_core::image::read_slot;
use agentboot_core::slot::{
    is_valid_keyboard, is_valid_timezone, validate_ssh_key, StickConfig, VOLUME_LABEL,
};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Expiry {
    pub expires: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootState {
    /// "applied", "empty" or "missing"
    pub slot: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub claude: Option<Expiry>,
    #[serde(default)]
    pub wifi: Vec<String>,
    #[serde(default)]
    pub ssh: bool,
    #[serde(default)]
    pub keyboard: String,
    #[serde(default)]
    pub timezone: String,
}

impl Default for BootState {
    fn default() -> Self {
        BootState {
            slot: "missing".into(),
            error: None,
            claude: None,
            wifi: vec![],
            ssh: false,
            keyboard: "us".into(),
            timezone: "UTC".into(),
        }
    }
}

/// The boot medium's devices, whole disk first (its slot is the same bytes the partition view points at).
pub fn boot_devices() -> Vec<String> {
    let mut d: Vec<String> = sh(&[
        "blkid",
        "-t",
        &format!("LABEL={VOLUME_LABEL}"),
        "-o",
        "device",
    ])
    .lines()
    .map(String::from)
    .collect();
    d.sort_by_key(|s| s.len());
    d
}

/// Whether the stick this booted from can be written, so a token can be saved
/// into its slot. Not on a CD or DVD, a VM's virtual CD-ROM, or a drive that
/// presents the ISO as a virtual CD: Linux names those sr*, and marks
/// read-only devices in /sys/class/block/<name>/ro. Opening for writing checks
/// the rest without writing anything.
pub fn stick_writable() -> bool {
    boot_devices().iter().any(|dev| {
        let name = dev.rsplit('/').next().unwrap_or("");
        if name.starts_with("sr") {
            return false;
        }
        let ro = fs::read_to_string(format!("/sys/class/block/{name}/ro")).unwrap_or_default();
        ro.trim() != "1"
            && fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(dev)
                .is_ok()
    })
}

/// The disks the live system booted from, by kernel name (sda, sr0): the
/// AGENTBOOT device's disk, plus every disk with the same USB serial. A drive
/// that serves ISO files as a virtual CD shows up as a CD and, beside it, its
/// own disk holding the ISO files; both belong to the boot drive.
pub fn boot_disks() -> Vec<String> {
    let serial = |disk: &str| {
        sh(&[
            "udevadm",
            "info",
            "--query=property",
            &format!("--name=/dev/{disk}"),
        ])
        .lines()
        .find_map(|l| l.strip_prefix("ID_SERIAL_SHORT="))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    };
    let mut boot: Vec<String> = boot_devices()
        .iter()
        .map(|dev| {
            let parent = sh(&["lsblk", "-ndo", "PKNAME", dev]);
            let parent = parent.lines().next().unwrap_or("").trim().to_string();
            if parent.is_empty() {
                dev.trim_start_matches("/dev/").to_string()
            } else {
                parent
            }
        })
        .collect();
    let serials: Vec<String> = boot.iter().filter_map(|d| serial(d)).collect();
    if !serials.is_empty() {
        for disk in sh(&["lsblk", "-dno", "NAME"]).lines().map(str::trim) {
            if !boot.iter().any(|b| b == disk) && serial(disk).is_some_and(|s| serials.contains(&s))
            {
                boot.push(disk.to_string());
            }
        }
    }
    boot
}

fn find_slot() -> (Option<StickConfig>, Option<String>, bool) {
    let mut last_err = None;
    for dev in boot_devices() {
        match read_slot(Path::new(&dev)) {
            Ok(c) => return (c, None, true),
            Err(e) => last_err = Some(e.to_string()),
        }
    }
    (None, last_err, false)
}

pub fn write_private(path: &str, contents: &str) {
    if let Ok(mut f) = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
    {
        let _ = f.write_all(contents.as_bytes());
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
}

/// Sets the time zone from the machine's public IP address when the stick has
/// none saved (no slot applied), as Ubuntu's installer does: Canonical's
/// lookup answers with the zone for the address it sees, e.g.
/// `<TimeZone>Australia/Melbourne</TimeZone>`
/// (https://github.com/canonical/subiquity/blob/main/subiquity/server/geoip.py).
/// It sends the IP address to Canonical, like the NTP requests to
/// ntp.ubuntu.com. Once per boot; returns the zone it set.
pub fn zone_from_ip() -> Option<String> {
    let done = format!("{RUN}/zone-looked-up");
    let state = crate::status::boot_state().unwrap_or_default();
    if state.slot == "applied" || Path::new(&done).exists() {
        return None;
    }
    let body = crate::util::sh(&[
        "curl",
        "-fsS",
        "--max-time",
        "8",
        "https://geoip.ubuntu.com/lookup",
    ]);
    if body.is_empty() {
        return None; // no answer (DNS not ready yet?): the caller tries again
    }
    let _ = fs::write(&done, "");
    let zone = parse_zone(&body)?;
    let file = format!("/usr/share/zoneinfo/{zone}");
    if !Path::new(&file).is_file() {
        return None;
    }
    let _ = fs::remove_file("/etc/localtime");
    std::os::unix::fs::symlink(&file, "/etc/localtime").ok()?;
    let _ = fs::write("/etc/timezone", format!("{zone}\n"));
    let mut state = state;
    state.timezone = zone.clone();
    write_state(&state);
    Some(zone)
}

/// The zone in a geoip.ubuntu.com answer, if it is a plain zone name.
fn parse_zone(body: &str) -> Option<String> {
    let zone = body
        .split("<TimeZone>")
        .nth(1)?
        .split("</TimeZone>")
        .next()?
        .trim()
        .to_string();
    is_valid_timezone(&zone).then_some(zone)
}

pub fn write_state(state: &BootState) {
    let _ = fs::write(
        format!("{RUN}/state.json"),
        serde_json::to_string_pretty(state).unwrap_or_default(),
    );
}

/// The file every shell sources for Claude Code's token (/etc/profile.d/agentboot.sh).
pub fn write_token_env(token: &str) {
    write_private(
        &format!("{RUN}/claude.env"),
        &format!(
            "export CLAUDE_CODE_OAUTH_TOKEN='{}'\n",
            token.replace('\'', "")
        ),
    );
}

// Console keymaps mostly share XKB's layout names; these are the exceptions.
fn console_keymap(layout: &str) -> &str {
    match layout {
        "gb" => "uk",
        other => other,
    }
}

/// /etc/default/keyboard with XKBLAYOUT set, its other settings kept.
fn with_xkb_layout(current: &str, layout: &str) -> String {
    let line = format!("XKBLAYOUT=\"{layout}\"");
    let mut out: Vec<String> = current
        .lines()
        .filter(|l| !l.trim_start().starts_with("XKBLAYOUT="))
        .map(String::from)
        .collect();
    out.push(line);
    out.join("\n") + "\n"
}

pub fn main() -> i32 {
    let _ = fs::create_dir_all(RUN);
    let _ = fs::set_permissions(RUN, fs::Permissions::from_mode(0o700));
    let mut state = BootState::default();
    let (config, err, found) = find_slot();
    state.error = err;
    if found && config.is_none() {
        state.slot = "empty".into();
    }

    if let Some(c) = config {
        state.slot = "applied".into();
        let zone = format!("/usr/share/zoneinfo/{}", c.timezone);
        if is_valid_timezone(&c.timezone) && Path::new(&zone).is_file() {
            let _ = fs::remove_file("/etc/localtime");
            let _ = std::os::unix::fs::symlink(&zone, "/etc/localtime");
            let _ = fs::write("/etc/timezone", format!("{}\n", c.timezone));
            state.timezone = c.timezone.clone();
        }
        if is_valid_keyboard(&c.keyboard) {
            state.keyboard = c.keyboard.clone();
            run(&["loadkeys", console_keymap(&c.keyboard)]);
            // setupcon (console-setup) reads the layout from here whenever it
            // applies the keyboard again, which would otherwise undo loadkeys.
            // https://manpages.ubuntu.com/manpages/noble/man5/keyboard.5.html
            let current = fs::read_to_string("/etc/default/keyboard").unwrap_or_default();
            let _ = fs::write(
                "/etc/default/keyboard",
                with_xkb_layout(&current, &c.keyboard),
            );
            // The kiosk (cage, a Wayland compositor) takes its layout from XKB's environment.
            let _ = fs::write(
                format!("{RUN}/kiosk.env"),
                format!("XKB_DEFAULT_LAYOUT={}\n", c.keyboard),
            );
        }
        for n in &c.wifi {
            let mut add = vec![
                "nmcli",
                "connection",
                "add",
                "type",
                "wifi",
                "con-name",
                &n.ssid,
                "ssid",
                &n.ssid,
                "connection.autoconnect",
                "yes",
            ];
            if let Some(psk) = &n.psk {
                add.extend(["wifi-sec.key-mgmt", "wpa-psk", "wifi-sec.psk", psk]);
            }
            let r = run(&add);
            if r.ok {
                state.wifi.push(n.ssid.clone());
            } else {
                eprintln!("Wi-Fi \"{}\": {}", n.ssid, r.err.trim());
            }
        }
        let valid_keys: Vec<&String> = c
            .ssh_keys
            .iter()
            .filter(|k| validate_ssh_key(k).is_ok())
            .collect();
        if !valid_keys.is_empty() {
            let _ = fs::create_dir_all("/root/.ssh");
            let _ = fs::set_permissions("/root/.ssh", fs::Permissions::from_mode(0o700));
            let joined = valid_keys
                .iter()
                .map(|k| k.as_str())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            write_private("/root/.ssh/authorized_keys", &joined);
            run(&["ssh-keygen", "-A"]); // this stick's own host keys
                                        // --no-block: ssh.service is ordered after this unit, so waiting for it here would deadlock.
            state.ssh = run(&["systemctl", "start", "--no-block", "ssh.service"]).ok;
        }
        if let Some(claude) = &c.claude {
            write_token_env(&claude.token);
            state.claude = Some(Expiry {
                expires: claude.expires.clone(),
            });
        }
    }

    write_state(&state);
    println!(
        "ab-boot: slot {}; Wi-Fi {}; SSH {}; Claude token {}",
        state.slot,
        state.wifi.len(),
        if state.ssh { "on" } else { "off" },
        if state.claude.is_some() {
            "present"
        } else {
            "absent"
        }
    );
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_zone_from_geoip() {
        let body = "<Response><Ip>1.2.3.4</Ip><TimeZone>Australia/Melbourne</TimeZone></Response>";
        assert_eq!(parse_zone(body).as_deref(), Some("Australia/Melbourne"));
        assert_eq!(parse_zone("<TimeZone>../../etc/passwd</TimeZone>"), None);
        assert_eq!(parse_zone("<TimeZone></TimeZone>"), None);
        assert_eq!(parse_zone("no zone"), None);
    }

    #[test]
    fn sets_the_xkb_layout() {
        let stock = "XKBMODEL=\"pc105\"\nXKBLAYOUT=\"us\"\nXKBVARIANT=\"\"\n";
        assert_eq!(
            with_xkb_layout(stock, "de"),
            "XKBMODEL=\"pc105\"\nXKBVARIANT=\"\"\nXKBLAYOUT=\"de\"\n"
        );
        assert_eq!(with_xkb_layout("", "gb"), "XKBLAYOUT=\"gb\"\n");
    }
}
