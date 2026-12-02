//! Facts about the machine running agentboot: saved Wi-Fi networks, SSH keys,
//! time zone and removable disks.

pub use agentboot_core::slot::validate_ssh_key;
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub fn run(cmd: &[&str]) -> (bool, String) {
    match Command::new(cmd[0])
        .args(&cmd[1..])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        Ok(o) => (
            o.status.success(),
            String::from_utf8_lossy(&o.stdout).into_owned(),
        ),
        Err(_) => (false, String::new()),
    }
}

fn nm_fields(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut esc = false;
    for c in line.chars() {
        match (esc, c) {
            (true, _) => {
                out.last_mut().unwrap().push(c);
                esc = false;
            }
            (false, '\\') => esc = true,
            (false, ':') => out.push(String::new()),
            _ => out.last_mut().unwrap().push(c),
        }
    }
    out
}

fn mac_wifi_device() -> Option<String> {
    // "Hardware Port: Wi-Fi\nDevice: en0" in `networksetup -listallhardwareports`
    let (_, out) = run(&["networksetup", "-listallhardwareports"]);
    let mut lines = out.lines();
    while let Some(l) = lines.next() {
        if l.contains("Hardware Port: Wi-Fi") || l.contains("Hardware Port: AirPort") {
            return lines
                .next()
                .and_then(|d| d.strip_prefix("Device: "))
                .map(|d| d.trim().to_string());
        }
    }
    None
}

/// SSIDs of this machine's saved networks, most preferred first. Personal
/// (passphrase) networks only end up on a stick; enterprise ones need certificates.
pub fn saved_networks() -> Vec<String> {
    if cfg!(target_os = "macos") {
        let Some(dev) = mac_wifi_device() else {
            return vec![];
        };
        let (_, out) = run(&["networksetup", "-listpreferredwirelessnetworks", &dev]);
        return out
            .lines()
            .skip(1)
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
    }
    let (_, out) = run(&["nmcli", "-t", "-f", "UUID,TYPE", "connection", "show"]);
    let mut ssids = Vec::new();
    for f in out.lines().map(nm_fields) {
        if f.get(1).map(String::as_str) != Some("802-11-wireless") {
            continue;
        }
        let (ok, ssid) = run(&[
            "nmcli",
            "-g",
            "802-11-wireless.ssid",
            "connection",
            "show",
            "uuid",
            &f[0],
        ]);
        let ssid = ssid.trim().to_string();
        if ok && !ssid.is_empty() && !ssids.contains(&ssid) {
            ssids.push(ssid);
        }
    }
    ssids
}

/// The saved passphrase for a network, or None (open network, or access refused).
/// macOS asks the user to allow keychain access for each one.
pub fn saved_passphrase(ssid: &str) -> Option<String> {
    let (ok, out) = if cfg!(target_os = "macos") {
        run(&[
            "security",
            "find-generic-password",
            "-D",
            "AirPort network password",
            "-a",
            ssid,
            "-w",
        ])
    } else {
        // Look up by 802-11-wireless.ssid across saved profiles (a profile's NAME
        // can differ from its SSID, e.g. "Auto Home").
        let (_, list) = run(&["nmcli", "-t", "-f", "UUID,TYPE", "connection", "show"]);
        let mut found = None;
        for f in list.lines().map(nm_fields) {
            if f.get(1).map(String::as_str) != Some("802-11-wireless") {
                continue;
            }
            let (ok, s) = run(&[
                "nmcli",
                "-g",
                "802-11-wireless.ssid",
                "connection",
                "show",
                "uuid",
                &f[0],
            ]);
            if ok && s.trim() == ssid {
                found = Some(f[0].clone());
                break;
            }
        }
        match found {
            Some(uuid) => run(&[
                "nmcli",
                "-s",
                "-g",
                "802-11-wireless-security.psk",
                "connection",
                "show",
                "uuid",
                &uuid,
            ]),
            None => (false, String::new()),
        }
    };
    let psk = out.trim_end_matches('\n').to_string();
    (ok && !psk.is_empty()).then_some(psk)
}

pub fn validate_wifi(ssid: &str, psk: Option<&str>) -> Result<(), String> {
    if ssid.is_empty() || ssid.len() > 32 {
        return Err(format!("SSID \"{ssid}\" must be 1 to 32 bytes"));
    }
    // WPA passphrases are 8 to 63 characters (IEEE 802.11i); 64 hex digits is a raw key.
    if let Some(p) = psk {
        let raw = p.len() == 64 && p.chars().all(|c| c.is_ascii_hexdigit());
        if !(8..=63).contains(&p.chars().count()) && !raw {
            return Err(format!(
                "the passphrase for \"{ssid}\" must be 8 to 63 characters"
            ));
        }
    }
    Ok(())
}

pub fn public_keys() -> Vec<(PathBuf, String)> {
    let Some(home) = std::env::var_os("HOME") else {
        return vec![];
    };
    let dir = PathBuf::from(home).join(".ssh");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return vec![];
    };
    let mut keys: Vec<(PathBuf, String)> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "pub"))
        .filter_map(|p| {
            std::fs::read_to_string(&p)
                .ok()
                .map(|k| (p, k.trim().to_string()))
        })
        .filter(|(_, k)| validate_ssh_key(k).is_ok())
        .collect();
    keys.sort();
    keys
}

/// This machine's IANA time zone, from /etc/localtime (macOS and Linux both link it into zoneinfo).
pub fn local_timezone() -> String {
    std::fs::read_link("/etc/localtime")
        .ok()
        .and_then(|p| {
            p.to_str()
                .and_then(|s| s.split("zoneinfo/").nth(1))
                .map(String::from)
        })
        .unwrap_or_else(|| "UTC".into())
}

#[derive(Debug, Clone)]
pub struct Disk {
    /// Whole-disk device to write to (/dev/rdiskN on macOS, /dev/sdX on Linux).
    pub device: String,
    pub name: String,
    pub bytes: u64,
}

/// External, removable disks only; internal disks are never offered.
pub fn removable_disks() -> Vec<Disk> {
    if cfg!(target_os = "macos") {
        let (_, json) = run(&[
            "sh",
            "-c",
            "diskutil list -plist external physical | plutil -convert json -o - -",
        ]);
        let ids: Vec<String> = serde_json::from_str::<serde_json::Value>(&json)
            .ok()
            .and_then(|v| {
                v["WholeDisks"].as_array().map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
            })
            .unwrap_or_default();
        return ids
            .into_iter()
            .filter_map(|id| {
                let (_, info) = run(&[
                    "sh",
                    "-c",
                    "diskutil info -plist \"$1\" | plutil -convert json -o - -",
                    "_",
                    &id,
                ]);
                let d: serde_json::Value = serde_json::from_str(&info).ok()?;
                Some(Disk {
                    device: format!("/dev/r{id}"),
                    name: format!("{} ({id})", d["MediaName"].as_str().unwrap_or("disk")),
                    bytes: d["TotalSize"].as_u64().or(d["Size"].as_u64()).unwrap_or(0),
                })
            })
            .collect();
    }
    let (_, json) = run(&[
        "lsblk",
        "-J",
        "-b",
        "-d",
        "-o",
        "PATH,MODEL,SIZE,TRAN,RM,TYPE",
    ]);
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&json) else {
        return vec![];
    };
    v["blockdevices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| {
            d["type"] == "disk" && (d["tran"] == "usb" || d["rm"] == true || d["rm"] == "1")
        })
        .map(|d| {
            let path = d["path"].as_str().unwrap_or("").to_string();
            let size = d["size"]
                .as_u64()
                .or_else(|| d["size"].as_str().and_then(|s| s.parse().ok()))
                .unwrap_or(0);
            Disk {
                name: format!("{} ({path})", d["model"].as_str().unwrap_or("disk").trim()),
                device: path,
                bytes: size,
            }
        })
        .collect()
}

/// Unmounts every volume on the disk so it can be written (macOS mounts sticks
/// automatically). Fails if any stays mounted: Linux lets a disk be written
/// under a mounted filesystem, which corrupts both.
pub fn unmount_disk(device: &str) -> anyhow::Result<()> {
    // stderr is left on the terminal so the reason a volume is busy shows.
    let status = |cmd: &[&str]| {
        Command::new(cmd[0])
            .args(&cmd[1..])
            .stdin(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    if cfg!(target_os = "macos") {
        let disk = device.replace("/dev/r", "/dev/");
        if !status(&["diskutil", "unmountDisk", &disk]) {
            anyhow::bail!("can't unmount {disk}; close anything using it and try again");
        }
        return Ok(());
    }
    // JSON, not lsblk's text columns: those escape a space in a mount point as
    // \x20 and split on whitespace into more than two fields.
    // A failed or unreadable listing must not read as "nothing mounted"
    // (MOUNTPOINTS needs util-linux 2.37 or later).
    let (ok, out) = run(&["lsblk", "-J", "-l", "-o", "PATH,MOUNTPOINTS", device]);
    let Some(mounts) = ok.then(|| mount_points(&out)).flatten() else {
        anyhow::bail!("can't tell what is mounted on {device} (lsblk from util-linux 2.37 or later is needed)");
    };
    for mp in mounts {
        if !status(&["sudo", "umount", "--", &mp]) {
            anyhow::bail!("can't unmount {mp}; close anything using it and try again");
        }
    }
    Ok(())
}

/// Every mount point in `lsblk -J -l -o PATH,MOUNTPOINTS` output.
/// None when the output isn't that listing.
fn mount_points(lsblk_json: &str) -> Option<Vec<String>> {
    let v = serde_json::from_str::<serde_json::Value>(lsblk_json).ok()?;
    Some(
        v["blockdevices"]
            .as_array()?
            .iter()
            .flat_map(|d| d["mountpoints"].as_array().cloned().unwrap_or_default())
            .filter_map(|m| m.as_str().map(String::from))
            .collect(),
    )
}

pub fn eject(device: &str) {
    if cfg!(target_os = "macos") {
        run(&["diskutil", "eject", &device.replace("/dev/r", "/dev/")]);
    }
}

pub fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / 1024f64.powi(3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_wifi() {
        assert!(validate_wifi("Home", Some("correct horse")).is_ok());
        assert!(validate_wifi("Home", Some("short")).is_err());
        assert!(validate_wifi("", None).is_err());
        assert!(validate_wifi("Home", Some(&"a".repeat(64))).is_ok()); // raw key
    }

    #[test]
    fn finds_mount_points_with_spaces() {
        let json = r#"{"blockdevices": [
            {"path": "/dev/sdb", "mountpoints": [null]},
            {"path": "/dev/sdb1", "mountpoints": ["/media/me/My Stick"]},
            {"path": "/dev/sdb2", "mountpoints": ["/mnt/a", "/mnt/b"]}
        ]}"#;
        assert_eq!(
            mount_points(json),
            Some(vec![
                "/media/me/My Stick".to_string(),
                "/mnt/a".into(),
                "/mnt/b".into()
            ])
        );
    }

    #[test]
    fn an_unreadable_listing_is_not_an_empty_one() {
        assert_eq!(mount_points(""), None);
        assert_eq!(mount_points(r#"{"error": "unknown column"}"#), None);
    }

    #[test]
    fn validates_ssh_keys() {
        assert!(validate_ssh_key("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI test@host").is_ok());
        assert!(validate_ssh_key("not a key").is_err());
    }
}
