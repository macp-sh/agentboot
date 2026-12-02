//! Builds the base ISO. Runs as root on Ubuntu 24.04 amd64: inside the builder
//! container (`agentboot build`), or directly with `agentboot build --native`.
//!
//! 1. Unpack Ubuntu's minimal base into work/chroot and install image/packages.txt.
//! 2. Add Claude Code, the live tools (ab-live), the theme and image/rootfs.
//! 3. Squash it, and assemble a hybrid ISO that boots BIOS and UEFI with Secure
//!    Boot, using Ubuntu's signed shim and GRUB.
//!
//! The ISO assembly follows https://github.com/mvallim/live-custom-ubuntu-from-scratch
//! (scripts/build.sh, noble), which documents the signed-boot layout.

use super::theme::*;
use crate::collect::rfc3339;
use agentboot_core::layout::{AVATAR, COMET_CELLS};
use agentboot_core::slot::{encode, SLOT_DIR, SLOT_FILE, VOLUME_LABEL};
use agentboot_core::theme::Theme;
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SUITE: &str = "noble";
const MIRROR: &str = "http://archive.ubuntu.com/ubuntu";

/// Ubuntu's official minimal root filesystem, pinned by checksum from
/// https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/SHA256SUMS.
/// Used instead of debootstrap: debootstrap's second stage unmounts /proc and
/// remounts it from inside the chroot, which Rosetta (amd64 emulation on Apple
/// Silicon Docker hosts) cannot run. apt brings it up to date.
const BASE_URL: &str = "https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ubuntu-base-24.04.5-base-amd64.tar.gz";
const BASE_SHA256: &str = "e77b6f10c2590cef872b33ee9f635a0e3fd1f57fb074c0e52b5c7f56147a0c86";

/// Claude Code's downloads, checked the same way as the official installer
/// (https://claude.ai/install.sh): manifest.json, SHA-256.
const CLAUDE_BASE: &str = "https://downloads.claude.ai/claude-code-releases";
/// Google Sans Flex (SIL OFL, no Reserved Font Names), the theme's sans: the
/// wordmark, captions and GRUB's countdown. Not packaged by Ubuntu, so it comes
/// from Google Fonts' repository at a pinned commit, checked by SHA-256. Only
/// images rendered from it and a GRUB font converted from it reach the stick;
/// the GRUB font is renamed, as Google's trademark notes ask of modified
/// versions. https://github.com/google/fonts/blob/main/ofl/googlesansflex/TRADEMARKS.md
const SANS_URL: &str = "https://raw.githubusercontent.com/google/fonts/fa826bb2a3e26df8c1bee99351fc0d039aeed7d2/ofl/googlesansflex/GoogleSansFlex%5BROND,opsz,slnt,wdth,wght%5D.ttf";
const SANS_SHA256: &str = "a9ac770798857d5e8ac593ced42b22e40a7c08cec98319f92b0eccc2783a77ba";
/// The Claude Code release the image is built and tested with. The phone
/// sign-in reads `claude setup-token`'s output and error messages, ab-claude
/// relies on IS_SANDBOX, and /root/.claude.json pre-seeds onboarding keys, all
/// as this release has them; a newer release can change any of those. Bump it
/// once boottest passes on the new release. CLAUDE_CODE_VERSION overrides it.
const CLAUDE_CODE_VERSION: &str = "2.1.332";

pub struct Paths {
    pub src: PathBuf,
    pub work: PathBuf,
    pub out: PathBuf,
    pub live: PathBuf,
}

struct Build {
    p: Paths,
    chroot: PathBuf,
    image: PathBuf,
    stage: PathBuf,
    theme: Theme,
    /// A quick rebuild (patch): for trying changes, never for release. It says
    /// so in its file name, build notes and version, and compresses at zstd 3
    /// rather than the full build's 19.
    patch: bool,
}

fn log(msg: &str) {
    println!("\n==> {msg}");
}

fn sh(cmd: &[&str]) -> Result<()> {
    let status = Command::new(cmd[0])
        .args(&cmd[1..])
        .status()
        .with_context(|| format!("can't run {}", cmd[0]))?;
    if !status.success() {
        bail!("failed ({status}): {}", cmd.join(" "));
    }
    Ok(())
}

fn sh_out(cmd: &[&str]) -> Result<String> {
    let o = Command::new(cmd[0])
        .args(&cmd[1..])
        .stderr(Stdio::inherit())
        .output()?;
    if !o.status.success() {
        bail!("failed: {}", cmd.join(" "));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

fn write(path: &Path, content: impl AsRef<[u8]>, mode: u32) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, content).with_context(|| format!("can't write {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

pub(crate) fn download(url: &str) -> Result<Vec<u8>> {
    let mut res = ureq::get(url)
        .call()
        .with_context(|| format!("download failed: {url}"))?;
    Ok(res.body_mut().with_config().limit(1 << 30).read_to_vec()?)
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    rfc3339(secs)[..10].replace('-', ".")
}

impl Build {
    fn in_chroot(&self, script: &str) -> Result<()> {
        let chroot = self.chroot.to_str().unwrap();
        let full = format!("set -euo pipefail\n{script}");
        sh(&[
            "chroot",
            chroot,
            "/usr/bin/env",
            "-i",
            "HOME=/root",
            "PATH=/usr/sbin:/usr/bin:/sbin:/bin",
            "DEBIAN_FRONTEND=noninteractive",
            "LANG=C.UTF-8",
            "/bin/bash",
            "-c",
            &full,
        ])
    }

    fn c(&self, rel: &str) -> PathBuf {
        self.chroot.join(rel)
    }

    fn mount(&self) -> Result<()> {
        for m in ["dev", "dev/pts", "proc", "sys", "run"] {
            fs::create_dir_all(self.c(m))?;
        }
        let c = |r: &str| self.c(r).to_str().unwrap().to_string();
        sh(&["mount", "--bind", "/dev", &c("dev")])?;
        sh(&["mount", "-t", "devpts", "devpts", &c("dev/pts")])?;
        sh(&["mount", "-t", "proc", "proc", &c("proc")])?;
        sh(&["mount", "-t", "sysfs", "sysfs", &c("sys")])?;
        sh(&["mount", "-t", "tmpfs", "tmpfs", &c("run")])?;
        // apt's download cache survives between builds in the work volume
        let archives = self.p.work.join("apt-archives");
        fs::create_dir_all(archives.join("partial"))?;
        fs::create_dir_all(self.c("var/cache/apt/archives"))?;
        sh(&[
            "mount",
            "--bind",
            archives.to_str().unwrap(),
            &c("var/cache/apt/archives"),
        ])
    }

    fn unmount(&self) {
        for m in [
            "var/cache/apt/archives",
            "run",
            "sys",
            "proc",
            "dev/pts",
            "dev",
        ] {
            let _ = Command::new("umount")
                .args(["-lf"])
                .arg(self.c(m))
                .stderr(Stdio::null())
                .status();
        }
    }

    fn packages(&self) -> Result<Vec<String>> {
        let text = fs::read_to_string(self.p.src.join("image/packages.txt"))?;
        Ok(text
            .lines()
            .map(|l| l.split('#').next().unwrap_or("").trim().to_string())
            .filter(|l| !l.is_empty())
            .collect())
    }

    fn bootstrap(&self) -> Result<()> {
        log("Ubuntu base");
        self.unmount();
        for d in [&self.chroot, &self.image, &self.stage] {
            let _ = fs::remove_dir_all(d);
        }
        let tarball = self.p.work.join("ubuntu-base.tar.gz");
        let ok = fs::read(&tarball)
            .map(|b| sha256_hex(&b) == BASE_SHA256)
            .unwrap_or(false);
        if !ok {
            let data = download(BASE_URL)?;
            if sha256_hex(&data) != BASE_SHA256 {
                bail!("Ubuntu base checksum mismatch");
            }
            fs::write(&tarball, data)?;
        }
        fs::create_dir_all(&self.chroot)?;
        sh(&[
            "tar",
            "-xzpf",
            tarball.to_str().unwrap(),
            "-C",
            self.chroot.to_str().unwrap(),
            "--numeric-owner",
        ])?;
        write(&self.c("etc/apt/sources.list.d/ubuntu.sources"), format!("Types: deb\nURIs: {MIRROR}\nSuites: {SUITE} {SUITE}-updates {SUITE}-security\nComponents: main restricted universe multiverse\nSigned-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg\n"), 0o644)?;
        let _ = fs::remove_file(self.c("etc/apt/sources.list"));
        // Name resolution for apt during the build; configure() points it at NetworkManager.
        let _ = fs::remove_file(self.c("etc/resolv.conf"));
        fs::copy("/etc/resolv.conf", self.c("etc/resolv.conf"))?;
        // Nothing starts services inside the chroot while packages install.
        write(
            &self.c("usr/sbin/policy-rc.d"),
            "#!/bin/sh\nexit 101\n",
            0o755,
        )?;
        write(&self.c("etc/hostname"), "agentboot\n", 0o644)?;
        self.mount()
    }

    fn install_packages(&self) -> Result<()> {
        let pkgs = self.packages()?;
        log(&format!("apt: {} packages", pkgs.len()));
        self.in_chroot(&format!(
            "echo 'APT::Install-Recommends \"false\";' > /etc/apt/apt.conf.d/99-no-recommends
# Clonezilla and zfs ask questions at install; take the defaults.
apt-get update
apt-get -y -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold dist-upgrade
apt-get -y -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold install {}
apt-get -y autoremove --purge",
            pkgs.join(" ")
        ))
    }

    fn install_claude(&self) -> Result<()> {
        let version =
            std::env::var("CLAUDE_CODE_VERSION").unwrap_or_else(|_| CLAUDE_CODE_VERSION.into());
        let version = version.trim().to_string();
        let parts: Vec<&str> = version.split('.').collect();
        if parts.len() != 3
            || !parts
                .iter()
                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        {
            bail!("unexpected Claude Code version \"{version}\"");
        }
        log(&format!("Claude Code {version}"));
        let manifest: serde_json::Value = serde_json::from_slice(&download(&format!(
            "{CLAUDE_BASE}/{version}/manifest.json"
        ))?)?;
        let want = manifest["platforms"]["linux-x64"]["checksum"]
            .as_str()
            .unwrap_or("")
            .to_string();
        if want.len() != 64 {
            bail!("linux-x64 missing from the Claude Code manifest");
        }
        let bin = download(&format!("{CLAUDE_BASE}/{version}/linux-x64/claude"))?;
        let got = sha256_hex(&bin);
        if got != want {
            bail!("Claude Code checksum mismatch: {got} != {want}");
        }
        write(&self.c("usr/local/bin/claude"), bin, 0o755)?;
        write(
            &self.c("usr/share/agentboot/claude-version"),
            format!("{version}\n"),
            0o644,
        )
    }

    fn overlay(&self) -> Result<()> {
        log("image/rootfs");
        // Runs after install_packages, so files here replace the packages' own
        // conffiles (chrony.conf, NetworkManager's conf.d). Nothing calls dpkg
        // after this, so no maintainer script gets the chance to put them back.
        // tar sets root ownership, whatever the checkout's owner is.
        // image/rootfs/root/.claude.json pre-answers Claude Code's first-run
        // questions (theme, folder trust for /root and /mnt). Those keys are what
        // Claude Code writes itself after onboarding, not a documented interface;
        // the boot test checks Claude Code still starts straight into its prompt.
        sh(&[
            "bash",
            "-euc",
            r#"tar -C "$1" --owner=0 --group=0 -cf - . | tar -C "$2" -xpf -"#,
            "_",
            self.p.src.join("image/rootfs").to_str().unwrap(),
            self.chroot.to_str().unwrap(),
        ])
    }

    fn live_tools(&self) -> Result<()> {
        log("live tools");
        let dest = self.c("usr/local/lib/agentboot/ab-live");
        fs::create_dir_all(dest.parent().unwrap())?;
        fs::copy(&self.p.live, &dest)
            .with_context(|| format!("live tools binary not found at {}", self.p.live.display()))?;
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o755))?;
        // Their source, read-only beside them, so Claude can read what ab-mount
        // and the rest do (the briefing says where it is).
        let src = self.c("usr/share/agentboot/src");
        let _ = fs::remove_dir_all(&src);
        sh(&[
            "cp",
            "-r",
            self.p.src.join("crates/live/src").to_str().unwrap(),
            src.to_str().unwrap(),
        ])?;
        sh(&["chmod", "-R", "a-w", src.to_str().unwrap()])?;
        for name in [
            "ab-boot",
            "ab-status",
            "ab-mount",
            "ab-chroot",
            "ab-wifi",
            "ab-console",
        ] {
            let link = self.c(&format!("usr/local/bin/{name}"));
            let _ = fs::remove_file(&link);
            std::os::unix::fs::symlink("/usr/local/lib/agentboot/ab-live", &link)?;
        }
        Ok(())
    }

    fn render(&self, svg: &str, png: &Path, width: Option<u32>) -> Result<()> {
        let tmp = png.with_extension("svg");
        write(&tmp, svg, 0o644)?;
        let mut cmd = Command::new("rsvg-convert");
        if let Some(w) = width {
            cmd.arg("-w").arg(w.to_string());
        }
        // The system's fonts plus the downloaded sans (sans_font).
        cmd.env("FONTCONFIG_FILE", self.fonts_dir().join("fonts.conf"));
        let status = cmd
            .arg("-o")
            .arg(png)
            .arg(&tmp)
            .status()
            .context("can't run rsvg-convert")?;
        if !status.success() {
            bail!("rsvg-convert failed ({status}) on {}", tmp.display());
        }
        fs::remove_file(tmp)?;
        Ok(())
    }

    fn fonts_dir(&self) -> PathBuf {
        self.p.work.join("fonts")
    }

    /// The theme's sans in the work directory, downloaded once and checked,
    /// with a fontconfig file that adds it to the system's fonts for
    /// rsvg-convert only. Returns the font's path.
    fn sans_font(&self) -> Result<PathBuf> {
        let dir = self.fonts_dir();
        let ttf = dir.join("GoogleSansFlex.ttf");
        let current = fs::read(&ttf).is_ok_and(|b| sha256_hex(&b) == SANS_SHA256);
        if !current {
            let data = download(SANS_URL)?;
            let got = sha256_hex(&data);
            if got != SANS_SHA256 {
                bail!("Google Sans Flex checksum mismatch: {got} != {SANS_SHA256}");
            }
            write(&ttf, data, 0o644)?;
        }
        write(
            &dir.join("fonts.conf"),
            format!(
                r#"<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig>
  <include ignore_missing="yes">/etc/fonts/fonts.conf</include>
  <dir>{}</dir>
  <cachedir>{}</cachedir>
</fontconfig>
"#,
                dir.display(),
                dir.join("cache").display()
            ),
            0o644,
        )?;
        Ok(ttf)
    }

    fn theme(&self) -> Result<()> {
        let t = &self.theme;
        log(&format!("theme {}", t.name));
        let sans = self.sans_font()?;
        let theme_dir = self.p.src.join("image/theme");
        let share = self.c("usr/share/agentboot");
        fs::create_dir_all(&share)?;
        fs::copy(theme_dir.join("theme.json"), share.join("theme.json"))?;
        fs::copy(theme_dir.join(&t.logo), share.join("logo.txt"))?;
        // the phone sign-in page shows the mascot (crates/live/src/signin.rs)
        fs::copy(theme_dir.join(&t.mascot), share.join("avatar.svg"))?;
        write(
            &share.join("version"),
            format!("{}\n", self.version()),
            0o644,
        )?;
        write(&self.c("etc/xdg/foot/foot.ini"), foot_ini(t), 0o644)?;
        write(&self.c("etc/tmux.conf"), tmux_conf(t), 0o644)?;

        let mascot = mascot_svg(t, &fs::read_to_string(theme_dir.join(&t.mascot))?);
        let (wm_svg, wm_width) = wordmark_svg(t);

        // Plymouth: the thinned sky, avatar, caption and the comet's frames
        let ply = self.c(&format!("usr/share/plymouth/themes/{}", t.name));
        fs::create_dir_all(&ply)?;
        for (name, content) in plymouth_files(t) {
            write(&ply.join(name), content, 0o644)?;
        }
        self.render(&sky_svg(t, 0.75), &ply.join("background.png"), None)?;
        self.render(&mascot, &ply.join("mascot.png"), Some(AVATAR))?;
        // one caption per Plymouth mode (theme.rs picks it with Plymouth.GetMode())
        for (mode, text) in [
            ("boot", "starting up"),
            ("reboot", "restarting"),
            ("shutdown", "shutting down"),
        ] {
            self.render(
                &caption_svg(t, text),
                &ply.join(format!("caption-{mode}.png")),
                None,
            )?;
        }
        for i in 0..COMET_CELLS {
            self.render(
                &comet_svg(t, i, COMET_CELLS, true),
                &ply.join(format!("comet-{i}-a.png")),
                None,
            )?;
            self.render(
                &comet_svg(t, i, COMET_CELLS, false),
                &ply.join(format!("comet-{i}-b.png")),
                None,
            )?;
        }
        if !self
            .c("usr/lib/x86_64-linux-gnu/plymouth/script.so")
            .exists()
        {
            bail!("Plymouth's script plugin is missing");
        }
        let def = format!("/usr/share/plymouth/themes/{0}/{0}.plymouth", t.name);
        self.in_chroot(&format!("update-alternatives --install /usr/share/plymouth/themes/default.plymouth default.plymouth {def} 300\nupdate-alternatives --set default.plymouth {def}"))?;

        // GRUB theme, on the ISO itself (GRUB reads it before Linux starts)
        let grub = self.image.join(format!("boot/grub/themes/{}", t.name));
        fs::create_dir_all(&grub)?;
        self.render(&sky_svg(t, 0.0), &grub.join("background.png"), None)?;
        self.render(&mascot, &grub.join("mascot.png"), Some(AVATAR))?;
        self.render(&wm_svg, &grub.join("wordmark.png"), None)?;
        for (name, svg) in select_svgs(t) {
            self.render(&svg, &grub.join(format!("{name}.png")), None)?;
        }
        let mut names = Vec::new();
        // The sans goes into the chroot for grub-mkfont only; the live system
        // itself shows no sans text.
        fs::copy(&sans, self.c("tmp/ab-sans.ttf"))?;
        for (role, size, file, name) in [
            (
                "menu",
                16,
                "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
                None,
            ),
            // Its variable font's default instance: weight 400.
            ("caption", 14, "/tmp/ab-sans.ttf", Some("agentboot sans")),
        ] {
            let out = format!("/tmp/ab-{role}.pf2");
            let rename = name.map(|n| format!("-n '{n}' ")).unwrap_or_default();
            self.in_chroot(&format!("grub-mkfont {rename}-s {size} -o {out} {file}"))?;
            let dest = grub.join(format!("{role}.pf2"));
            fs::copy(self.c(out.trim_start_matches('/')), &dest)?;
            names.push(pf2_name(&dest)?);
        }
        write(
            &grub.join("theme.txt"),
            grub_theme(t, &names[0], &names[1], wm_width),
            0o644,
        )
    }

    fn configure(&self) -> Result<()> {
        log("system configuration");
        self.in_chroot(
            "# Live boots land in the kiosk terminal (or the text console); SSH starts
# only when the slot holds keys (ab-boot), and every stick makes its own host
# keys at boot rather than sharing the image's.
systemctl set-default graphical.target
systemctl enable ab-boot.service ab-kiosk.service ab-ready.service chrony.service
systemctl disable ssh.service ssh.socket 2>/dev/null || true
rm -f /etc/ssh/ssh_host_*
# Stock services a live stick doesn't want waiting on the network
systemctl mask systemd-networkd-wait-online.service NetworkManager-wait-online.service 2>/dev/null || true
systemctl mask apt-daily.timer apt-daily-upgrade.timer motd-news.timer 2>/dev/null || true
# casper verifies /cdrom/md5sum.txt on every boot and fails, on screen, when it is
# missing; this image has none (its slot is rewritten after the build, so a list
# could never cover it). https://git.launchpad.net/ubuntu/+source/casper/plain/casper-md5check/casper-md5check.c?h=applied/ubuntu/noble-updates
systemctl mask casper-md5check.service 2>/dev/null || true
passwd -d root
ln -sf /usr/share/zoneinfo/UTC /etc/localtime
: > /etc/machine-id
# NetworkManager writes resolv.conf here (there is no systemd-resolved on the stick).
ln -sf /run/NetworkManager/resolv.conf /etc/resolv.conf
rm -f /usr/sbin/policy-rc.d
update-initramfs -u -k all",
        )?;
        self.in_chroot("apt-get clean; rm -rf /var/lib/apt/lists/* /tmp/* /var/tmp/* /root/.cache")
    }

    fn grub_cfg(&self) -> String {
        let n = &self.theme.name;
        format!(
            r#"# Generated by agentboot (crates/cli/src/build/image.rs)
search --no-floppy --set=root --file /{SLOT_DIR}/{SLOT_FILE}
set prefix=($root)/boot/grub

# UEFI: the signed GRUB has gfxterm and png built in, and under Secure Boot it refuses
# to load modules from disk. BIOS: the standalone core carries them to load here.
if [ "$grub_platform" = "pc" ]; then
  insmod all_video
  insmod gfxterm
  insmod png
fi
# The theme is drawn in square pixels, so a mode with another shape than the
# screen stretches the round avatar: GRUB has to run at the panel's native mode.
# BIOS: "auto" takes the largest mode no bigger than the EDID's preferred one
# (grub_vbe_get_preferred_mode, grub-core/video/i386/pc/vbe.c).
# UEFI: "auto" keeps whatever mode the firmware is in (grub_video_gop_setup,
# grub-core/video/efi_gop.c), often 800x600 from removable media, and there is
# no way to read the EDID from grub.cfg. The firmware's GOP lists modes up to
# the panel's native one, so ask for modes largest area first: the first the
# firmware offers is the biggest it has, which is the native one.
# https://www.gnu.org/software/grub/manual/grub/html_node/gfxmode.html
if [ "$grub_platform" = "pc" ]; then
  set gfxmode=auto
else
  set gfxmode=3840x2160,2880x1800,3440x1440,2560x1600,2560x1440,2560x1080,1920x1200,1920x1080,1680x1050,1600x900,1280x1024,1440x900,1366x768,1280x800,1280x720,1024x768,auto
fi
set gfxpayload=keep
# Under Secure Boot, Ubuntu's signed GRUB refuses font files ("prohibited by
# secure boot policy", grub-core/kern/efi/sb.c) and sets shim_lock=y; the theme
# then falls back to GRUB's built-in font. Skip them there rather than print errors.
if [ "$shim_lock" != "y" ]; then
  loadfont $prefix/themes/{n}/menu.pf2
  loadfont $prefix/themes/{n}/caption.pf2
fi
terminal_output gfxterm
set theme=$prefix/themes/{n}/theme.txt
set menu_color_normal=white/black
set menu_color_highlight=black/light-gray

set default=0
set timeout=5

# --hotkey makes the number shown in each title choose it; any single character
# other than an alias is taken as the key (grub-core/commands/menuentry.c).
# https://www.gnu.org/software/grub/manual/grub/html_node/menuentry.html
menuentry "1  Start" --hotkey=1 {{
  linux /casper/vmlinuz boot=casper hostname=agentboot noprompt quiet splash ---
  initrd /casper/initrd
}}
# multi-user.target leaves out graphical.target, which pulls in the kiosk, so
# getty@tty1 keeps its login; ab.console=text stays as ab-kiosk's own condition.
menuentry "2  Start in text mode" --hotkey=2 {{
  linux /casper/vmlinuz boot=casper hostname=agentboot noprompt nomodeset ab.console=text systemd.unit=multi-user.target ---
  initrd /casper/initrd
}}
if [ "$grub_platform" = "efi" ]; then
  menuentry "3  Firmware setup" --hotkey=3 {{
    fwsetup
  }}
fi
"#
        )
    }

    /// The build's version: the date, with "-patch" for a quick rebuild.
    fn version(&self) -> String {
        if self.patch {
            format!("{}-patch", today())
        } else {
            today()
        }
    }

    fn assemble(&self) -> Result<PathBuf> {
        log("ISO");
        fs::create_dir_all(self.image.join("casper"))?;
        fs::create_dir_all(&self.stage)?;
        let mut kernels: Vec<String> = fs::read_dir(self.c("boot"))?
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|f| f.starts_with("vmlinuz-"))
            .collect();
        kernels.sort();
        let kernel = kernels.pop().context("no kernel in the chroot")?;
        let kver = kernel.trim_start_matches("vmlinuz-").to_string();
        fs::copy(
            self.c(&format!("boot/{kernel}")),
            self.image.join("casper/vmlinuz"),
        )?;
        fs::copy(
            self.c(&format!("boot/initrd.img-{kver}")),
            self.image.join("casper/initrd"),
        )?;

        // The configuration slot: empty in the base image, filled by `agentboot personalise`.
        write(
            &self.image.join(format!("{SLOT_DIR}/{SLOT_FILE}")),
            encode(None)?,
            0o644,
        )?;
        write(
            &self.image.join(".disk/info"),
            format!(
                "{} {} (Ubuntu 24.04 amd64)\n",
                self.theme.title,
                self.version()
            ),
            0o644,
        )?;
        write(
            &self.image.join("boot/grub/grub.cfg"),
            self.grub_cfg(),
            0o644,
        )?;

        // Signed boot chain: shim (signed by Microsoft) loads GRUB (signed by Canonical).
        let shim = ["shimx64.efi.signed.latest", "shimx64.efi.signed"]
            .iter()
            .map(|f| self.c(&format!("usr/lib/shim/{f}")))
            .find(|p| p.exists())
            .context("signed shim not found")?;
        fs::copy(shim, self.stage.join("bootx64.efi"))?;
        fs::copy(
            self.c("usr/lib/shim/mmx64.efi"),
            self.stage.join("mmx64.efi"),
        )?;
        fs::copy(
            self.c("usr/lib/grub/x86_64-efi-signed/grubx64.efi.signed"),
            self.stage.join("grubx64.efi"),
        )?;
        fs::copy(
            self.image.join("boot/grub/grub.cfg"),
            self.stage.join("grub.cfg"),
        )?;
        sh(&[
            "bash",
            "-euc",
            r#"cd "$1"
rm -f efiboot.img
dd if=/dev/zero of=efiboot.img bs=1M count=10 status=none
mkfs.vfat -F 16 efiboot.img >/dev/null
LC_CTYPE=C mmd -i efiboot.img efi efi/ubuntu efi/boot
LC_CTYPE=C mcopy -i efiboot.img bootx64.efi ::efi/boot/bootx64.efi
LC_CTYPE=C mcopy -i efiboot.img mmx64.efi ::efi/boot/mmx64.efi
LC_CTYPE=C mcopy -i efiboot.img grubx64.efi ::efi/boot/grubx64.efi
LC_CTYPE=C mcopy -i efiboot.img grub.cfg ::efi/ubuntu/grub.cfg"#,
            "_",
            self.stage.to_str().unwrap(),
        ])?;

        // BIOS: a standalone GRUB core with the modules the menu and theme need.
        write(&self.c("tmp/bios-grub.cfg"), self.grub_cfg(), 0o644)?;
        self.in_chroot(
            "grub-mkstandalone --format=i386-pc --output=/tmp/core.img \\
  --install-modules=\"linux16 linux normal iso9660 biosdisk memdisk search search_fs_file tar ls all_video gfxterm gfxmenu png font echo test\" \\
  --modules=\"linux16 linux normal iso9660 biosdisk search\" \\
  --locales=\"\" --fonts=\"\" \"boot/grub/grub.cfg=/tmp/bios-grub.cfg\"
cat /usr/lib/grub/i386-pc/cdboot.img /tmp/core.img > /tmp/bios.img",
        )?;
        fs::copy(self.c("tmp/bios.img"), self.stage.join("bios.img"))?;
        // GRUB's i386-pc modules must sit on the ISO for insmod and the theme to work in BIOS mode.
        sh(&[
            "cp",
            "-r",
            self.c("usr/lib/grub/i386-pc").to_str().unwrap(),
            self.image.join("boot/grub/i386-pc").to_str().unwrap(),
        ])?;

        log("squashfs");
        let squash = self.image.join("casper/filesystem.squashfs");
        let _ = fs::remove_file(&squash);
        sh(&[
            "mksquashfs",
            self.chroot.to_str().unwrap(),
            squash.to_str().unwrap(),
            "-noappend",
            "-no-duplicates",
            "-no-recovery",
            "-comp",
            "zstd",
            "-Xcompression-level",
            if self.patch { "3" } else { "19" },
            "-b",
            "1M",
            "-wildcards",
            "-e",
            "proc/*",
            "sys/*",
            "dev/*",
            "run/*",
            "tmp/*",
            "var/cache/apt/archives/*",
            "boot/*",
        ])?;
        let du = sh_out(&["du", "-sx", "--block-size=1", self.chroot.to_str().unwrap()])?;
        write(
            &self.image.join("casper/filesystem.size"),
            du.split('\t').next().unwrap_or("0"),
            0o644,
        )?;

        let date = today();
        fs::create_dir_all(&self.p.out)?;
        let iso = self.p.out.join(if self.patch {
            format!("agentboot-{date}-amd64-patch.iso")
        } else {
            format!("agentboot-{date}-amd64.iso")
        });
        let _ = fs::remove_file(&iso);
        let st = |f: &str| {
            format!(
                "{}={}",
                f,
                self.stage.join(f.rsplit('/').next().unwrap()).display()
            )
        };
        let mbr = self.c("usr/lib/grub/i386-pc/boot_hybrid.img");
        let efiboot = self.stage.join("efiboot.img");
        sh(&[
            "xorriso",
            "-as",
            "mkisofs",
            "-iso-level",
            "3",
            "-full-iso9660-filenames",
            "-J",
            "-joliet-long",
            "-r",
            "-volid",
            VOLUME_LABEL,
            "-output",
            iso.to_str().unwrap(),
            "-eltorito-boot",
            "isolinux/bios.img",
            "-no-emul-boot",
            "-boot-load-size",
            "4",
            "-boot-info-table",
            "--eltorito-catalog",
            "boot.catalog",
            "--grub2-boot-info",
            "--grub2-mbr",
            mbr.to_str().unwrap(),
            "-partition_offset",
            "16",
            "--mbr-force-bootable",
            "-eltorito-alt-boot",
            "-no-emul-boot",
            "-e",
            "isolinux/efiboot.img",
            "-append_partition",
            "2",
            "28732ac11ff8d211ba4b00a0c93ec93b",
            efiboot.to_str().unwrap(),
            "-appended_part_as_gpt",
            "-iso_mbr_part_type",
            "a2a0d0ebe5b9334487c068b6b72699c7",
            "-e",
            "--interval:appended_partition_2:::",
            "-graft-points",
            &st("/EFI/boot/bootx64.efi"),
            &st("/EFI/boot/mmx64.efi"),
            &st("/EFI/boot/grubx64.efi"),
            &format!(
                "/EFI/ubuntu/grub.cfg={}",
                self.stage.join("grub.cfg").display()
            ),
            &st("/isolinux/bios.img"),
            &st("/isolinux/efiboot.img"),
            self.image.to_str().unwrap(),
        ])?;
        // Facts about this build for the release notes.
        let claude = fs::read_to_string(self.c("usr/share/agentboot/claude-version"))?
            .trim()
            .to_string();
        write(
            &iso.with_extension("json"),
            serde_json::to_string_pretty(
                &serde_json::json!({ "date": date, "kernel": kver, "claudeCode": claude, "patch": self.patch }),
            )? + "\n",
            0o644,
        )?;
        let mut hasher = Sha256::new();
        let mut f = fs::File::open(&iso)?;
        let mut buf = [0u8; 64 * 1024];
        let mut len = 0u64;
        loop {
            let n = std::io::Read::read(&mut f, &mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            len += n as u64;
        }
        let digest: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let name = iso.file_name().unwrap().to_string_lossy().into_owned();
        write(
            &PathBuf::from(format!("{}.sha256", iso.display())),
            format!("{digest}  {name}\n"),
            0o644,
        )?;
        // GitHub release assets must be under 2 GiB each:
        // https://docs.github.com/en/repositories/releasing-projects-on-github/about-releases#storage-and-bandwidth-quotas
        let gib = len as f64 / (1u64 << 30) as f64;
        if gib >= 2.0 {
            bail!("ISO is {gib:.2} GiB; releases take files under 2 GiB");
        }
        log(&format!("built {} ({gib:.2} GiB)", iso.display()));
        Ok(iso)
    }
}

/// GRUB refers to a font by the name inside its .pf2 file (the "NAME" section).
fn pf2_name(path: &Path) -> Result<String> {
    let b = fs::read(path)?;
    let at = b
        .windows(4)
        .position(|w| w == b"NAME")
        .context("no NAME in the GRUB font")?;
    let len = u32::from_be_bytes(b[at + 4..at + 8].try_into()?) as usize;
    Ok(String::from_utf8_lossy(&b[at + 8..at + 8 + len])
        .trim_end_matches('\0')
        .to_string())
}

pub fn build(p: Paths) -> Result<PathBuf> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        bail!("the native image build must run as root (`agentboot build` runs it in Docker)");
    }
    let theme: Theme =
        serde_json::from_str(&fs::read_to_string(p.src.join("image/theme/theme.json"))?)?;
    let b = Build {
        chroot: p.work.join("chroot"),
        image: p.work.join("image"),
        stage: p.work.join("stage"),
        p,
        theme,
        patch: false,
    };
    fs::create_dir_all(&b.p.work)?;
    let result = (|| {
        b.bootstrap()?;
        b.install_packages()?;
        b.install_claude()?;
        b.overlay()?;
        b.live_tools()?;
        b.theme()?;
        b.configure()
    })();
    b.unmount();
    result?;
    b.assemble()
}

/// A quick rebuild for trying changes: starts from the last full build's tree,
/// still in the work directory (only the next full build clears it), and runs
/// every step after the packages with the full build's own code: image/rootfs,
/// the live tools, the theme (foot, tmux, GRUB, Plymouth), the system
/// configuration (which rebuilds the initramfs) and the ISO. It skips the
/// Ubuntu base, the packages and the Claude Code download, and compresses
/// faster. A change to packages.txt or the base needs a full build; so does
/// removing a file from image/rootfs, which this leaves in place.
pub fn patch(p: Paths) -> Result<PathBuf> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        bail!("the native image build must run as root (`agentboot build` runs it in Docker)");
    }
    let theme: Theme =
        serde_json::from_str(&fs::read_to_string(p.src.join("image/theme/theme.json"))?)?;
    let b = Build {
        chroot: p.work.join("chroot"),
        image: p.work.join("image"),
        stage: p.work.join("stage"),
        p,
        theme,
        patch: true,
    };
    if !b.c("usr/share/agentboot/claude-version").exists() {
        bail!(
            "no full build to start from in {}: run `agentboot build` first",
            b.p.work.display()
        );
    }
    log("quick rebuild from the last full build");
    // The ISO tree and staging are made again from the build tree, as in a
    // full build (assemble copies GRUB's modules into a directory it expects
    // to be new).
    for d in [&b.image, &b.stage] {
        let _ = fs::remove_dir_all(d);
    }
    b.unmount();
    b.mount()?;
    let result = (|| {
        b.overlay()?;
        b.live_tools()?;
        b.theme()?;
        b.configure()
    })();
    b.unmount();
    result?;
    b.assemble()
}
