//! Gathers what goes into a stick's slot: from flags when given, otherwise by
//! asking. Nothing here is specific to one person: networks, keys and the token
//! all come from whoever runs it.

use crate::host::{
    local_timezone, public_keys, saved_networks, saved_passphrase, validate_ssh_key, validate_wifi,
};
use agentboot_core::slot::{
    is_valid_keyboard, is_valid_timezone, ClaudeToken, StickConfig, WifiNetwork,
};
use anyhow::{bail, Context, Result};
use dialoguer::{theme::ColorfulTheme, Confirm, Input, MultiSelect, Password, Select};
use std::process::Command;

/// setup-token tokens last one year:
/// https://code.claude.com/docs/en/authentication.md#generate-a-long-lived-token
const TOKEN_DAYS: i64 = 365;

#[derive(Debug, Default, Clone, clap::Args)]
pub struct Flags {
    /// A Wi-Fi network as "SSID:passphrase", or "SSID" for an open one (repeatable)
    #[arg(long = "wifi", value_name = "SSID:PASSPHRASE")]
    pub wifi: Vec<String>,
    /// No Wi-Fi networks
    #[arg(long)]
    pub no_wifi: bool,
    /// Use CLAUDE_CODE_OAUTH_TOKEN from the environment as the Claude token
    #[arg(long)]
    pub claude_token_env: bool,
    /// No Claude token (sign in on the stick)
    #[arg(long)]
    pub no_claude: bool,
    /// An OpenSSH public key file allowed to log in as root (repeatable)
    #[arg(long = "ssh-key", value_name = "FILE.pub")]
    pub ssh_key: Vec<std::path::PathBuf>,
    /// No SSH keys (SSH stays off)
    #[arg(long)]
    pub no_ssh: bool,
    /// Console keymap, e.g. us, gb, de
    #[arg(long)]
    pub keyboard: Option<String>,
    /// IANA time zone, e.g. Australia/Melbourne
    #[arg(long)]
    pub timezone: Option<String>,
    /// Never ask: use flags and the existing slot only
    #[arg(long, short = 'y')]
    pub yes: bool,
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Seconds since the epoch to RFC 3339 UTC (Howard Hinnant's civil_from_days).
pub fn rfc3339(secs: i64) -> String {
    let z = secs.div_euclid(86_400) + 719_468;
    let rem = secs.rem_euclid(86_400);
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

pub fn validate_token(t: &str) -> Result<(), String> {
    if t.is_empty() {
        Err("the token is empty".into())
    } else if t.chars().any(char::is_whitespace) {
        Err("the token must not contain spaces or line breaks".into())
    } else if !t.starts_with("sk-ant-") {
        Err("that doesn't look like a Claude token (they start with sk-ant-)".into())
    } else {
        Ok(())
    }
}

fn token(t: String) -> ClaudeToken {
    ClaudeToken {
        token: t,
        expires: rfc3339(now() + TOKEN_DAYS * 86_400),
    }
}

fn claude(
    flags: &Flags,
    existing: Option<ClaudeToken>,
    theme: &ColorfulTheme,
) -> Result<Option<ClaudeToken>> {
    if flags.no_claude {
        return Ok(None);
    }
    if flags.claude_token_env {
        let t = std::env::var("CLAUDE_CODE_OAUTH_TOKEN").unwrap_or_default();
        validate_token(&t).map_err(|e| anyhow::anyhow!("CLAUDE_CODE_OAUTH_TOKEN: {e}"))?;
        return Ok(Some(token(t)));
    }
    if flags.yes {
        return Ok(existing);
    }
    let mut options = vec![
        "Create a new token now (opens your browser via claude setup-token)".to_string(),
        "Paste a token I already have".to_string(),
    ];
    if let Some(e) = &existing {
        options.push(format!(
            "Keep the current token (expires {})",
            e.expires.get(..10).unwrap_or("")
        ));
    }
    options.push("No token (sign in on the stick)".to_string());
    let default = if existing.is_some() { 2 } else { 0 };
    let choice = Select::with_theme(theme)
        .with_prompt("Claude sign-in for the stick")
        .items(&options)
        .default(default)
        .interact()?;
    let keep = existing.is_some() && choice == 2;
    if keep {
        return Ok(existing);
    }
    if choice == options.len() - 1 {
        return Ok(None);
    }
    if choice == 0 {
        println!("Approve the sign-in in your browser. When the token appears, copy it and paste it below.");
        let ok = Command::new("claude")
            .arg("setup-token")
            .status()
            .context("Claude Code is not installed here; install it or choose 'Paste a token'")?
            .success();
        if !ok {
            bail!("claude setup-token did not finish");
        }
    }
    let t: String = Password::with_theme(theme)
        .with_prompt("Paste the token")
        .validate_with(|v: &String| validate_token(v.trim()))
        .interact()?;
    Ok(Some(token(t.trim().to_string())))
}

fn ask_network(ssid: &str, theme: &ColorfulTheme) -> Result<WifiNetwork> {
    let s = ssid.to_string();
    let psk: String = Password::with_theme(theme)
        .with_prompt(format!(
            "Passphrase for \"{ssid}\" (empty for an open network)"
        ))
        .allow_empty_password(true)
        .validate_with(move |v: &String| {
            if v.is_empty() {
                Ok(())
            } else {
                validate_wifi(&s, Some(v))
            }
        })
        .interact()?;
    Ok(WifiNetwork {
        ssid: ssid.to_string(),
        psk: (!psk.is_empty()).then_some(psk),
    })
}

fn wifi(
    flags: &Flags,
    existing: Vec<WifiNetwork>,
    theme: &ColorfulTheme,
) -> Result<Vec<WifiNetwork>> {
    if flags.no_wifi {
        return Ok(vec![]);
    }
    if !flags.wifi.is_empty() {
        return flags
            .wifi
            .iter()
            .map(|v| {
                let (ssid, psk) = match v.split_once(':') {
                    Some((s, p)) => (s.to_string(), Some(p.to_string())),
                    None => (v.clone(), None),
                };
                validate_wifi(&ssid, psk.as_deref()).map_err(anyhow::Error::msg)?;
                Ok(WifiNetwork { ssid, psk })
            })
            .collect();
    }
    if flags.yes {
        return Ok(existing);
    }
    let saved: Vec<String> = saved_networks()
        .into_iter()
        .filter(|s| !existing.iter().any(|e| &e.ssid == s))
        .collect();
    let mut labels: Vec<String> = existing
        .iter()
        .map(|n| format!("{} (already on the stick)", n.ssid))
        .collect();
    labels.extend(saved.iter().map(|s| format!("{s} (saved on this machine)")));
    let mut nets = Vec::new();
    if !labels.is_empty() {
        let defaults: Vec<bool> = (0..labels.len()).map(|i| i < existing.len()).collect();
        let picked = MultiSelect::with_theme(theme)
            .with_prompt("Wi-Fi networks the stick should join (space to tick, enter to continue)")
            .items(&labels)
            .defaults(&defaults)
            .interact()?;
        for i in picked {
            if i < existing.len() {
                nets.push(existing[i].clone());
                continue;
            }
            let ssid = &saved[i - existing.len()];
            if cfg!(target_os = "macos") {
                println!("macOS may ask to allow access to the \"{ssid}\" password.");
            }
            match saved_passphrase(ssid) {
                Some(psk) => nets.push(WifiNetwork {
                    ssid: ssid.clone(),
                    psk: Some(psk),
                }),
                None => nets.push(ask_network(ssid, theme)?),
            }
        }
    }
    while Confirm::with_theme(theme)
        .with_prompt("Add a network by name?")
        .default(false)
        .interact()?
    {
        let ssid: String = Input::with_theme(theme)
            .with_prompt("Network name (SSID)")
            .validate_with(|v: &String| validate_wifi(v, None))
            .interact_text()?;
        nets.push(ask_network(&ssid, theme)?);
    }
    Ok(nets)
}

fn ssh(flags: &Flags, existing: Vec<String>, theme: &ColorfulTheme) -> Result<Vec<String>> {
    if flags.no_ssh {
        return Ok(vec![]);
    }
    if !flags.ssh_key.is_empty() {
        return flags
            .ssh_key
            .iter()
            .map(|f| {
                let k = std::fs::read_to_string(f)
                    .with_context(|| format!("can't read {}", f.display()))?
                    .trim()
                    .to_string();
                validate_ssh_key(&k)
                    .map_err(|_| anyhow::anyhow!("{} is not an OpenSSH public key", f.display()))?;
                Ok(k)
            })
            .collect();
    }
    if flags.yes {
        return Ok(existing);
    }
    let found: Vec<(std::path::PathBuf, String)> = public_keys()
        .into_iter()
        .filter(|(_, k)| !existing.contains(k))
        .collect();
    let mut labels: Vec<String> = existing
        .iter()
        .map(|k| {
            format!(
                "{} (already on the stick)",
                k.split_whitespace().nth(2).unwrap_or("key")
            )
        })
        .collect();
    labels.extend(found.iter().map(|(p, _)| p.display().to_string()));
    if labels.is_empty() {
        return Ok(vec![]);
    }
    let defaults: Vec<bool> = (0..labels.len())
        .map(|i| {
            if existing.is_empty() {
                i == 0
            } else {
                i < existing.len()
            }
        })
        .collect();
    let picked = MultiSelect::with_theme(theme)
        .with_prompt("SSH keys allowed to log in to the stick as root (none: SSH stays off)")
        .items(&labels)
        .defaults(&defaults)
        .interact()?;
    Ok(picked
        .into_iter()
        .map(|i| {
            if i < existing.len() {
                existing[i].clone()
            } else {
                found[i - existing.len()].1.clone()
            }
        })
        .collect())
}

pub fn collect(flags: &Flags, existing: Option<StickConfig>) -> Result<StickConfig> {
    // Checked before any prompt, and the same way the stick checks them:
    // ab-boot ignores a value that fails, so the stick would boot with us/UTC.
    if let Some(k) = flags.keyboard.as_deref().filter(|k| !is_valid_keyboard(k)) {
        bail!("--keyboard \"{k}\" is not a keyboard layout name (lower case, like us, gb or de)");
    }
    if let Some(z) = flags.timezone.as_deref() {
        if !is_valid_timezone(z)
            || !std::path::Path::new("/usr/share/zoneinfo")
                .join(z)
                .is_file()
        {
            bail!("--timezone \"{z}\" is not a time zone (like Australia/Melbourne)");
        }
    }
    let theme = ColorfulTheme::default();
    let e = existing.clone();
    let config = StickConfig {
        version: 1,
        written: rfc3339(now()),
        claude: claude(flags, e.as_ref().and_then(|c| c.claude.clone()), &theme)?,
        wifi: wifi(
            flags,
            e.as_ref().map(|c| c.wifi.clone()).unwrap_or_default(),
            &theme,
        )?,
        ssh_keys: ssh(
            flags,
            e.as_ref().map(|c| c.ssh_keys.clone()).unwrap_or_default(),
            &theme,
        )?,
        keyboard: flags
            .keyboard
            .clone()
            .or_else(|| e.as_ref().map(|c| c.keyboard.clone()))
            .unwrap_or_else(|| "us".into()),
        timezone: flags
            .timezone
            .clone()
            .or_else(|| e.as_ref().map(|c| c.timezone.clone()))
            .unwrap_or_else(local_timezone),
    };
    if !flags.yes {
        println!("\nThe stick will get:\n{}\n", summarise(Some(&config)));
        if !Confirm::with_theme(&theme)
            .with_prompt("Write this?")
            .default(true)
            .interact()?
        {
            bail!("nothing was written");
        }
    }
    Ok(config)
}

/// A summary safe to print: secrets are never shown.
pub fn summarise(c: Option<&StickConfig>) -> String {
    let Some(c) = c else {
        return "Empty slot: Claude signs in on the stick, Wi-Fi is picked at boot, SSH is off."
            .into();
    };
    let wifi = if c.wifi.is_empty() {
        "none (pick one at boot)".to_string()
    } else {
        c.wifi
            .iter()
            .map(|n| format!("{}{}", n.ssid, if n.psk.is_some() { "" } else { " (open)" }))
            .collect::<Vec<_>>()
            .join(", ")
    };
    [
        format!(
            "  Claude:   {}",
            c.claude
                .as_ref()
                .map(|t| format!(
                    "signed in (token expires {})",
                    t.expires.get(..10).unwrap_or("")
                ))
                .unwrap_or_else(|| "sign in on the stick".into())
        ),
        format!("  Wi-Fi:    {wifi}"),
        format!(
            "  SSH:      {}",
            if c.ssh_keys.is_empty() {
                "off".to_string()
            } else {
                format!("{} key(s), root login", c.ssh_keys.len())
            }
        ),
        format!("  Keyboard: {}", c.keyboard),
        format!("  Time:     {}", c.timezone),
        format!(
            "  Written:  {}",
            c.written.replace('T', " ").trim_end_matches('Z')
        ),
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_795_824_000), "2026-11-28T00:00:00Z");
    }

    #[test]
    fn tokens() {
        assert!(validate_token("sk-ant-oat01-abc").is_ok());
        assert!(validate_token("nope").is_err());
        assert!(validate_token("sk-ant- x").is_err());
    }
}
