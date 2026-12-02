//! Running commands. Every call fails soft: a missing or failing command gives
//! empty output and `ok: false`, never a crash, because the console must keep
//! running on any machine.

use std::process::{Command, Stdio};

pub struct Out {
    pub ok: bool,
    pub out: String,
    pub err: String,
}

pub fn run(cmd: &[&str]) -> Out {
    match Command::new(cmd[0])
        .args(&cmd[1..])
        .stdin(Stdio::null())
        .output()
    {
        Ok(o) => Out {
            ok: o.status.success(),
            out: String::from_utf8_lossy(&o.stdout).into_owned(),
            err: String::from_utf8_lossy(&o.stderr).into_owned(),
        },
        Err(e) => Out {
            ok: false,
            out: String::new(),
            err: e.to_string(),
        },
    }
}

/// Trimmed standard output, or "" when the command fails or isn't installed.
pub fn sh(cmd: &[&str]) -> String {
    let o = run(cmd);
    if o.ok {
        o.out.trim().to_string()
    } else {
        String::new()
    }
}

/// Runs a command on this terminal (for prompts like cryptsetup's passphrase).
pub fn interactive(cmd: &[&str]) -> bool {
    Command::new(cmd[0])
        .args(&cmd[1..])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Text from outside (a nearby access point's SSID, the disk being repaired's
/// os-release, a disk's model or label) made safe to print: a control
/// character there could be the start of an escape sequence the terminal acts
/// on. Each is shown as "?" so two names that differ only there still differ.
pub fn printable(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

pub fn now_rfc3339() -> String {
    rfc3339(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
    )
}

/// Seconds since the epoch to "YYYY-MM-DDTHH:MM:SSZ" (UTC), without a date library.
pub fn rfc3339(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Parses the date and time of an RFC 3339 string to seconds since the epoch (UTC; fractions ignored).
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.trim_end_matches('Z').split(':');
    let h = t.next()?.parse::<i64>().ok()?;
    let mi = t.next()?.parse::<i64>().ok()?;
    let sec = t
        .next()
        .and_then(|x| x.split('.').next())
        .and_then(|x| x.parse::<i64>().ok())
        .unwrap_or(0);
    Some(days_from_civil(y, m, day) * 86_400 + h * 3600 + mi * 60 + sec)
}

// Howard Hinnant's civil calendar algorithms, http://howardhinnant.github.io/date_algorithms.html
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printable_shows_control_characters_as_question_marks() {
        assert_eq!(printable("Home\x1b]52;c;aGk=\x07"), "Home?]52;c;aGk=?");
        assert_eq!(printable("Café 5G"), "Café 5G");
    }

    #[test]
    fn dates_round_trip() {
        for s in [0i64, 1_795_000_000, 1_830_000_123] {
            assert_eq!(parse_rfc3339(&rfc3339(s)), Some(s));
        }
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            parse_rfc3339("2027-11-27T14:52:11.916Z"),
            parse_rfc3339("2027-11-27T14:52:11Z")
        );
    }
}
