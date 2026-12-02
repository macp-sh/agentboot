//! Boots a personalised agentboot ISO in QEMU and checks it end to end. Runs on
//! Linux with KVM, qemu-system-x86, ovmf and openssh-client:
//!   boot-test dist/agentboot-....iso [--bios] [--out test-output]
//! UEFI mode boots with Secure Boot on (OVMF with Microsoft's keys enrolled), so
//! it proves the signed shim and GRUB chain. --bios boots through SeaBIOS.
//! Writes the serial log and periodic screenshots to the output directory.

use agentboot_core::image::write_slot;
use agentboot_core::slot::{ClaudeToken, StickConfig, WifiNetwork};
use anyhow::{bail, Context, Result};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "sk-ant-oat01-boot-test-not-a-real-token";

fn run(cmd: &mut Command) -> Result<String> {
    let o = cmd
        .output()
        .with_context(|| format!("can't run {:?}", cmd.get_program()))?;
    if !o.status.success() {
        bail!("{:?} failed: {}", cmd, String::from_utf8_lossy(&o.stderr));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// QEMU's monitor: a screenshot of the display.
fn screenshot(qmp: &Path, file: &Path) {
    let Ok(mut s) = UnixStream::connect(qmp) else {
        return;
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let mut reader = BufReader::new(s.try_clone().unwrap());
    let mut greeting = String::new();
    let _ = reader.read_line(&mut greeting);
    let _ = writeln!(s, r#"{{"execute":"qmp_capabilities"}}"#);
    let _ = writeln!(
        s,
        r#"{{"execute":"screendump","arguments":{{"filename":"{}","format":"png"}}}}"#,
        file.display()
    );
    std::thread::sleep(Duration::from_millis(500));
}

fn ssh(key: &Path, cmd: &str) -> String {
    Command::new("ssh")
        .arg("-i")
        .arg(key)
        .args([
            "-p",
            "2222",
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "LogLevel=ERROR",
            "root@127.0.0.1",
            cmd,
        ])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

struct Qemu(Child);
impl Drop for Qemu {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let base = PathBuf::from(
        args.iter()
            .find(|a| !a.starts_with("--"))
            .context("usage: boot-test ISO [--bios] [--out DIR]")?,
    );
    let bios = args.iter().any(|a| a == "--bios");
    let out = args
        .iter()
        .position(|a| a == "--out")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("test-output"));
    let mode = if bios { "bios" } else { "uefi-secureboot" };
    std::fs::create_dir_all(&out)?;
    let key = out.join("id_ed25519");
    if !key.exists() {
        run(Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key))?;
    }

    // Personalise exactly as `agentboot personalise` does: a copy with its slot filled.
    let iso = out.join(format!("boot-{mode}.iso"));
    std::fs::copy(&base, &iso)?;
    let config = StickConfig {
        version: 1,
        written: "2026-11-28T00:00:00Z".into(),
        claude: Some(ClaudeToken {
            token: TOKEN.into(),
            expires: "2099-01-01T00:00:00Z".into(),
        }),
        wifi: vec![WifiNetwork {
            ssid: "Test Network".into(),
            psk: Some("correct horse battery".into()),
        }],
        ssh_keys: vec![std::fs::read_to_string(key.with_extension("pub"))?
            .trim()
            .to_string()],
        keyboard: "us".into(),
        timezone: "Australia/Melbourne".into(),
    };
    write_slot(&iso, Some(&config))?;

    let serial = out.join(format!("serial-{mode}.log"));
    let qmp = out.join(format!("qmp-{mode}.sock"));
    let _ = std::fs::remove_file(&serial);
    let _ = std::fs::remove_file(&qmp);
    let mut cmd = Command::new("qemu-system-x86_64");
    if !bios {
        // Debian's and Ubuntu's ovmf package: the Secure Boot build, and variables with Microsoft's keys enrolled.
        let vars = out.join("OVMF_VARS.fd");
        std::fs::copy("/usr/share/OVMF/OVMF_VARS_4M.ms.fd", &vars)?;
        cmd.args([
            "-machine",
            "q35,smm=on",
            "-global",
            "driver=cfi.pflash01,property=secure,value=on",
            "-drive",
            "if=pflash,format=raw,unit=0,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.secboot.fd",
        ])
        .arg("-drive")
        .arg(format!(
            "if=pflash,format=raw,unit=1,file={}",
            vars.display()
        ));
    }
    cmd.args(["-enable-kvm", "-cpu", "host", "-m", "4096", "-smp", "2"])
        .arg("-drive")
        .arg(format!("file={},media=cdrom,readonly=on", iso.display()))
        .args(["-vga", "std", "-display", "none"])
        .arg("-serial")
        .arg(format!("file:{}", serial.display()))
        .arg("-qmp")
        .arg(format!("unix:{},server,nowait", qmp.display()))
        .args([
            "-netdev",
            "user,id=n0,hostfwd=tcp:127.0.0.1:2222-:22",
            "-device",
            "virtio-net-pci,netdev=n0",
        ])
        .stdout(Stdio::null());
    let _qemu = Qemu(cmd.spawn().context("can't start qemu-system-x86_64")?);

    let started = Instant::now();
    let mut report = String::new();
    let mut shot = 0;
    while started.elapsed() < Duration::from_secs(480) {
        std::thread::sleep(Duration::from_secs(3));
        shot += 1;
        screenshot(&qmp, &out.join(format!("{mode}-{shot:03}.png")));
        let mut log = String::new();
        if let Ok(mut f) = std::fs::File::open(&serial) {
            let _ = f.read_to_string(&mut log);
        }
        if let (Some(a), Some(b)) = (log.find("AGENTBOOT-READY"), log.find("AGENTBOOT-END")) {
            report = log[a + 15..b].to_string();
            break;
        }
    }
    if report.is_empty() {
        bail!("no readiness report on the serial console within 8 minutes (see {} and the screenshots)", serial.display());
    }
    println!("{report}");

    let state: serde_json::Value = report
        .find('{')
        .zip(report.rfind('}'))
        .and_then(|(a, b)| serde_json::from_str(&report[a..=b]).ok())
        .unwrap_or_default();
    let mut failures = 0;
    let mut check = |ok: bool, what: &str| {
        println!("{} {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            failures += 1;
        }
    };
    check(state["slot"] == "applied", "the slot was read and applied");
    check(
        state["wifi"]
            .as_array()
            .is_some_and(|w| w.iter().any(|n| n == "Test Network")),
        "the Wi-Fi network was added",
    );
    check(state["ssh"] == true, "SSH started for the slot's key");
    check(
        state["claude"]["expires"].is_string(),
        "the Claude token was handed to the shell",
    );
    check(
        state["timezone"] == "Australia/Melbourne",
        "the time zone was set",
    );
    check(
        report.contains("claude: ")
            && report
                .split("claude: ")
                .nth(1)
                .is_some_and(|r| r.chars().next().is_some_and(|c| c.is_ascii_digit())),
        "Claude Code runs",
    );
    check(
        report.contains("kiosk: active"),
        "the kiosk terminal is running",
    );
    check(report.contains("session: up"), "the tmux session is up");
    check(
        report.contains("console: running"),
        "the console is running",
    );
    check(report.contains("zfs: loaded"), "the ZFS module loads");
    if !bios {
        check(report.contains("secureboot: 1"), "Secure Boot is on");
    }
    // In through SSH with the slot's key, as a person would.
    let shell = ssh(&key, &format!("bash -lc 'test \"$CLAUDE_CODE_OAUTH_TOKEN\" = {TOKEN} && echo token-in-shell; ab-status | head -3'"));
    check(
        shell.contains("token-in-shell"),
        "SSH login works and the shell has the token",
    );
    check(
        ssh(&key, "cat /root/.claude/settings.json").contains("statusLine"),
        "Claude Code's settings are in place",
    );
    // The console counts down into Claude Code, which runs in window 2 (the
    // menu keeps window 1), in the default mode, and is the window on screen.
    std::thread::sleep(Duration::from_secs(8));
    let pane = ssh(&key, "tmux capture-pane -p -t agentboot:2");
    let active = ssh(
        &key,
        "tmux display-message -p -t agentboot '#{window_index}'",
    );
    // "Claude Code v…" is its own header; the waiting screen only says "Claude
    // Code isn't running", and a warning to accept would block it
    check(
        pane.contains("Claude Code v") && !pane.contains("WARNING") && active.trim() == "2",
        "the countdown handed over to Claude Code",
    );
    check(
        ssh(&key, "ps -o args= -C claude").contains("--permission-mode auto"),
        "Claude Code started in auto mode",
    );
    check(
        ssh(&key, "tmux capture-pane -p -t agentboot:1").contains("── Menu"),
        "the menu stayed in window 1",
    );
    if !bios {
        // The phone sign-in against this image's Claude Code (UEFI only: one
        // made-up code per build is enough to reach Claude's token server).
        let signin = ssh(&key, "/usr/local/lib/agentboot/ab-live signin-check");
        print!("{signin}");
        check(
            signin.contains("signin-check: passed"),
            "the phone sign-in reads Claude Code's link and replies",
        );
    }
    screenshot(&qmp, &out.join(format!("{mode}-final.png")));
    if failures > 0 {
        bail!("{failures} check(s) failed in {mode}");
    }
    println!("\n{mode}: all checks passed");
    Ok(())
}
