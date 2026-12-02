//! The configuration slot: a fixed-size file (`/AGENTBOOT/SLOT.BIN`) inside the
//! ISO. The base ISO ships it empty; `agentboot personalise` and `agentboot
//! refresh`, and the stick's own sign-in, overwrite its bytes in place, so
//! personalising never rebuilds the image and a written stick can be updated
//! without reflashing. The live system reads it at boot (`ab-boot`).
//!
//! Layout: 16-byte magic, u32 little-endian JSON length, the JSON, zeros to
//! 16 KiB. A length of 0 is an empty slot.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fmt;

pub const SLOT_SIZE: usize = 16384;
pub const SLOT_DIR: &str = "AGENTBOOT";
pub const SLOT_FILE: &str = "SLOT.BIN";
/// The ISO volume label, which the live system finds its boot medium by.
pub const VOLUME_LABEL: &str = "AGENTBOOT";
/// 16 bytes. The slot is found through the ISO 9660 directory, never by
/// searching for this, so it may appear elsewhere in the image.
pub const MAGIC: &[u8; 16] = b"AGENTBOOT-SLOT1\n";
const HEADER: usize = MAGIC.len() + 4;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiNetwork {
    pub ssid: String,
    /// WPA/WPA2/WPA3 personal passphrase; absent for an open network.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub psk: Option<String>,
}

impl fmt::Debug for WifiNetwork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WifiNetwork")
            .field("ssid", &self.ssid)
            .field("psk", &self.psk.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeToken {
    /// Long-lived OAuth token from `claude setup-token`, read by Claude Code as CLAUDE_CODE_OAUTH_TOKEN.
    pub token: String,
    /// When the token stops working (RFC 3339); setup-token tokens last one year.
    pub expires: String,
}

impl fmt::Debug for ClaudeToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeToken")
            .field("token", &"<redacted>")
            .field("expires", &self.expires)
            .finish()
    }
}

/// Validates a single-line OpenSSH public key (no embedded newlines or control characters).
pub fn validate_ssh_key(key: &str) -> Result<(), String> {
    if key.contains('\n') || key.contains('\r') || key.chars().any(char::is_control) {
        return Err("SSH public key must be a single line".into());
    }
    let kinds = [
        "ssh-ed25519",
        "ssh-rsa",
        "ecdsa-sha2-nistp256",
        "ecdsa-sha2-nistp384",
        "ecdsa-sha2-nistp521",
        "sk-ssh-ed25519@openssh.com",
        "sk-ecdsa-sha2-nistp256@openssh.com",
    ];
    let mut f = key.split_whitespace();
    match (f.next(), f.next()) {
        (Some(k), Some(b))
            if kinds.contains(&k)
                && !b.is_empty()
                && b.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c)) =>
        {
            Ok(())
        }
        _ => Err("not an OpenSSH public key".into()),
    }
}

/// Validates an IANA time zone name (no path traversal or unexpected characters).
pub fn is_valid_timezone(zone: &str) -> bool {
    !zone.is_empty()
        && !zone.starts_with('/')
        && !zone.contains("..")
        && zone
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/_+-".contains(c))
}

/// Validates a keyboard layout name ("us", "gb", "de-latin1"): it goes into
/// loadkeys, /etc/default/keyboard and the kiosk's environment.
pub fn is_valid_keyboard(layout: &str) -> bool {
    !layout.is_empty()
        && layout
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StickConfig {
    pub version: u32,
    /// When this configuration was written (RFC 3339).
    pub written: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub claude: Option<ClaudeToken>,
    #[serde(default)]
    pub wifi: Vec<WifiNetwork>,
    /// OpenSSH public keys allowed to log in as root.
    #[serde(default)]
    pub ssh_keys: Vec<String>,
    /// Console keymap name, e.g. "us", "gb", "de".
    pub keyboard: String,
    /// IANA time zone, e.g. "Australia/Melbourne".
    pub timezone: String,
}

pub fn encode(config: Option<&StickConfig>) -> Result<Vec<u8>> {
    let mut out = vec![0u8; SLOT_SIZE];
    out[..MAGIC.len()].copy_from_slice(MAGIC);
    if let Some(config) = config {
        let json = serde_json::to_vec(config)?;
        if HEADER + json.len() > SLOT_SIZE {
            bail!(
                "configuration is {} bytes; the slot holds {}",
                json.len(),
                SLOT_SIZE - HEADER
            );
        }
        out[MAGIC.len()..HEADER].copy_from_slice(&(json.len() as u32).to_le_bytes());
        out[HEADER..HEADER + json.len()].copy_from_slice(&json);
    }
    Ok(out)
}

/// The configuration, or None for an empty slot. Fails if the bytes are not a slot.
pub fn decode(bytes: &[u8]) -> Result<Option<StickConfig>> {
    if bytes.len() < SLOT_SIZE || &bytes[..MAGIC.len()] != MAGIC {
        bail!("not an agentboot configuration slot");
    }
    let len = u32::from_le_bytes(bytes[MAGIC.len()..HEADER].try_into().unwrap()) as usize;
    if len == 0 {
        return Ok(None);
    }
    if HEADER + len > SLOT_SIZE {
        bail!("configuration slot is corrupt (length out of range)");
    }
    let config: StickConfig = serde_json::from_slice(&bytes[HEADER..HEADER + len])
        .context("configuration slot is corrupt")?;
    if config.version != 1 {
        bail!("unsupported configuration version {}", config.version);
    }
    Ok(Some(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn sample() -> StickConfig {
        StickConfig {
            version: 1,
            written: "2026-11-28T00:00:00Z".into(),
            claude: Some(ClaudeToken {
                token: "sk-ant-oat01-test".into(),
                expires: "2027-11-28T00:00:00Z".into(),
            }),
            wifi: vec![
                WifiNetwork {
                    ssid: "Home".into(),
                    psk: Some("correct horse".into()),
                },
                WifiNetwork {
                    ssid: "Cafe".into(),
                    psk: None,
                },
            ],
            ssh_keys: vec!["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAItest test".into()],
            keyboard: "us".into(),
            timezone: "Australia/Melbourne".into(),
        }
    }

    #[test]
    fn round_trips() {
        let bytes = encode(Some(&sample())).unwrap();
        assert_eq!(bytes.len(), SLOT_SIZE);
        assert_eq!(decode(&bytes).unwrap(), Some(sample()));
    }

    #[test]
    fn empty_slot_is_none() {
        assert_eq!(decode(&encode(None).unwrap()).unwrap(), None);
    }

    #[test]
    fn refuses_non_slot() {
        assert!(decode(&vec![0u8; SLOT_SIZE])
            .unwrap_err()
            .to_string()
            .contains("not an agentboot configuration slot"));
    }

    #[test]
    fn refuses_oversize() {
        let mut big = sample();
        big.ssh_keys = vec!["x".repeat(SLOT_SIZE)];
        assert!(encode(Some(&big))
            .unwrap_err()
            .to_string()
            .contains("the slot holds"));
    }

    #[test]
    fn reads_the_typescript_format() {
        // The JSON field names the TypeScript version wrote (camelCase sshKeys).
        let json = br#"{"version":1,"written":"2026-11-28T00:00:00Z","wifi":[],"sshKeys":["k"],"keyboard":"us","timezone":"UTC"}"#;
        let mut bytes = encode(None).unwrap();
        bytes[16..20].copy_from_slice(&(json.len() as u32).to_le_bytes());
        bytes[20..20 + json.len()].copy_from_slice(json);
        let c = decode(&bytes).unwrap().unwrap();
        assert_eq!(c.ssh_keys, vec!["k".to_string()]);
        assert!(c.claude.is_none());
    }

    #[test]
    fn debug_redacts_secrets() {
        let dbg = format!("{:?}", sample());
        assert!(!dbg.contains("sk-ant-oat01-test"));
        assert!(!dbg.contains("correct horse"));
        assert!(dbg.contains("<redacted>"));
    }

    #[test]
    fn rejects_multiline_ssh_keys() {
        assert!(validate_ssh_key("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI test@host").is_ok());
        assert!(
            validate_ssh_key("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI a\nssh-ed25519 BBBB").is_err()
        );
        assert!(validate_ssh_key("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI a\r").is_err());
    }
}
