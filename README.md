<div align="center">

# agentboot

**Boot any machine into Claude Code.**

[![ci](https://github.com/macp-sh/agentboot/actions/workflows/ci.yml/badge.svg)](https://github.com/macp-sh/agentboot/actions/workflows/ci.yml)
[![MIT licence](https://img.shields.io/badge/licence-MIT-blue)](LICENSE)

A USB stick that boots any x86 PC straight into Claude Code, online and signed
in, with disk, recovery and boot-repair tools on board.

<img src=".github/readme/boot-menu.png" width="49%" alt="The agentboot boot menu: a round mint mascot under a starry sky, the agentboot wordmark, and a menu with Start, Start in text mode and Firmware setup">
<img src=".github/readme/console.png" width="49%" alt="The agentboot console: this machine's SSH address and disks, and a numbered menu starting with Start Claude Code in auto mode, with the network and Claude sign-in shown beside Wi-Fi and Sign in to Claude">

</div>

## What it's for

- A Linux or Windows machine that no longer boots: GRUB and EFI repair,
  initramfs rebuilds, Windows registry and password fixes.
- A failing disk: SMART triage, then an image with `ddrescue` before anything
  else touches it.
- Encrypted or layered storage: LUKS, BitLocker, LVM, mdadm and ZFS, unlocked
  and mounted read-only.
- Recovering, cloning or wiping disks, and checking hardware.
- Rescue over SSH on a machine with no screen.

## Make a stick

You need macOS or Linux and a USB stick you are happy to erase. Get the
`agentboot` CLI for your machine and `agentboot-amd64.iso` from
[Releases](https://github.com/macp-sh/agentboot/releases/latest), unpack the
CLI and put it on your PATH, then:

```sh
agentboot personalise --base agentboot-amd64.iso
agentboot flash agentboot-amd64-personal.iso
```

`personalise` adds your Claude token (a one-time approval in your browser),
the Wi-Fi networks your computer has saved and, optionally, your SSH key.
`flash` lists only removable disks and checks the stick after writing.

The ISO is rebuilt on the 1st and 15th of each month with current Ubuntu
packages and Claude Code, and boot-tested before it replaces the last one; the
release notes say when it was built. Check a download with
`sha256sum -c SHA256SUMS --ignore-missing`.

> [!WARNING]
> A personalised stick holds your Claude token and Wi-Fi passwords in plain
> text. Treat it like a key. The threat model is in [SECURITY.md](SECURITY.md).

### Build the ISO yourself

With Docker (the build runs in a privileged `linux/amd64` container), a
released CLI builds from its own release's source, downloaded the first time
and checked against a hash built into it:

```sh
agentboot build --personalise
```

To build from a checkout instead, with [Rust](https://rustup.rs):

```sh
git clone https://github.com/macp-sh/agentboot && cd agentboot
cargo install --path crates/cli
agentboot build --personalise
```

A full build takes 30 to 40 minutes under amd64 emulation (an Apple Silicon
Mac) and a few minutes on an x86 machine. `--personalise` then prints the
`flash` command to run.

## On boot

The boot menu starts by itself, then the console shows the machine's network,
disks and sign-in. If there is no network it opens Wi-Fi; if there is no token
it shows a QR code so you can sign in from your phone. Then it counts down
into Claude Code.

It works with BIOS and UEFI, with Secure Boot on. Nothing on the machine
changes until you ask:

- `ab-mount` unlocks and assembles the installed system and mounts it
  read-only, without replaying dirty journals; `ab-mount --rw` makes it
  writable for repairs.
- `ab-chroot` runs commands inside it, with `/dev`, `/proc`, `/sys`, `/run`
  and efivars bound in.
- Claude Code is told to look before it touches anything, to say what each
  write to a disk will do before it makes it, to back up a file before
  editing it, and never to write to the stick it booted from.
- SSH is off unless you added a key, and then takes keys only, with new host
  keys each boot.

On board, among others ([full list](image/packages.txt)):

| | |
|---|---|
| Disks | parted, gdisk, partclone, fsarchiver, clonezilla, ddrescue, nwipe, smartctl, nvme-cli |
| Filesystems and storage | ext4, XFS, btrfs, NTFS, exFAT, f2fs, cryptsetup, LVM, mdadm, ZFS |
| Recovery | testdisk and photorec, sleuthkit, foremost, ewf-tools |
| Boot and Windows | efibootmgr, os-prober, chntpw, hivex |
| Backup and network | rsync, rclone, restic, borg, sshfs, nmap, tcpdump, mtr, iperf3 |
| Hardware | lshw, inxi, dmidecode, lm-sensors, memtester, stress-ng, fio, fwupd |

## Commands

| | |
|---|---|
| `agentboot build` | Build the base ISO into `dist/`, in Docker (`--native` on an Ubuntu or Debian host as root, `--patch` for a quick rebuild that keeps the installed packages) |
| `agentboot personalise` | Copy a base ISO and fill its slot: Claude token, Wi-Fi networks, SSH keys |
| `agentboot flash` | Write an ISO to a USB stick, then check the stick matches |
| `agentboot refresh` | Update the slot on a written stick without reflashing |
| `agentboot inspect` | Show what an ISO's or stick's slot holds (secrets are never printed) |

Tokens last a year: `refresh` puts a new one on the stick. Every prompt has a
flag for scripted use: see `agentboot help`.

The build uses the Claude Code release the image was tested with; set
`CLAUDE_CODE_VERSION` to build with another.

## How it works

The base image is generic: it holds an empty 16 KiB slot file, and
personalising writes your details into a copy of it, so nothing personal is in
the published image or this repository. It is built on Ubuntu 24.04 and boots
through Ubuntu's signed boot chain, so it works with Secure Boot on.

## Development

`cargo test --workspace` needs `xorriso` (the slot tests build a real ISO):
`brew install xorriso` or `apt install xorriso`.

## Licence

[MIT](LICENSE). Not affiliated with Anthropic; Claude Code is used under
[Anthropic's terms](https://www.anthropic.com/legal).
