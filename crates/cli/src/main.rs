//! agentboot: build an ISO that boots any machine into Claude Code, personalise
//! it, and write it to a USB stick.

mod build;
mod collect;
mod flash;
mod host;

use agentboot_core::image::{read_slot, write_slot};
use agentboot_core::slot::StickConfig;
use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use dialoguer::{theme::ColorfulTheme, Confirm, Select};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "agentboot",
    version,
    about = "Boot any machine into Claude Code: build, personalise and write the agentboot stick"
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Build the base ISO into dist/ (in Docker; --native on an Ubuntu or Debian host as root)
    Build {
        /// Run the image build here instead of in Docker (Linux, as root)
        #[arg(long)]
        native: bool,
        /// Then personalise a copy, as `agentboot personalise`
        #[arg(long)]
        personalise: bool,
        /// Quick rebuild from the last full build: re-applies image/rootfs, the
        /// live tools, theme and configuration without reinstalling packages
        /// (a full build is needed after changing packages.txt)
        #[arg(long)]
        patch: bool,
        #[arg(long, hide = true)]
        src: Option<PathBuf>,
        #[arg(long, hide = true)]
        work: Option<PathBuf>,
        #[arg(long, hide = true)]
        out: Option<PathBuf>,
        #[arg(long, hide = true)]
        live: Option<PathBuf>,
        #[command(flatten)]
        flags: collect::Flags,
    },
    /// Copy a base ISO and fill its slot: Claude token, Wi-Fi networks, SSH keys
    #[command(alias = "personalize")]
    Personalise {
        /// The base ISO (default: the newest in dist/)
        #[arg(long)]
        base: Option<PathBuf>,
        /// Where to write the personalised ISO (default: next to the base, -personal.iso)
        #[arg(long)]
        out: Option<PathBuf>,
        #[command(flatten)]
        flags: collect::Flags,
    },
    /// Write an ISO to a USB stick (erases the stick), then check the stick matches
    Flash {
        iso: PathBuf,
        /// The stick: /dev/diskN on macOS, /dev/sdX on Linux, or an image file
        #[arg(long)]
        device: Option<String>,
        /// Don't ask before erasing
        #[arg(long, short = 'y')]
        yes: bool,
        /// Skip reading the stick back
        #[arg(long)]
        no_verify: bool,
        /// Allow a device that isn't a removable disk (for testing with loop devices)
        #[arg(long, hide = true)]
        force: bool,
    },
    /// Update the slot on a written stick in place, without reflashing
    Refresh {
        #[arg(long)]
        device: Option<String>,
        #[arg(long, hide = true)]
        force: bool,
        #[command(flatten)]
        flags: collect::Flags,
    },
    /// Show what an ISO's or stick's slot holds (secrets are never printed)
    Inspect { path: String },
    #[command(name = "__write-image", hide = true)]
    WriteImage {
        iso: PathBuf,
        device: PathBuf,
        #[arg(long)]
        no_verify: bool,
    },
    #[command(name = "__read-slot", hide = true)]
    ReadSlot { device: PathBuf },
    #[command(name = "__write-slot", hide = true)]
    WriteSlot { device: PathBuf },
}

fn personalise(
    base: Option<PathBuf>,
    out: Option<PathBuf>,
    flags: &collect::Flags,
) -> Result<PathBuf> {
    let base = match base {
        Some(b) => b,
        None => build::newest_base(
            &build::repo_root()
                .map(|r| r.join("dist"))
                .unwrap_or_else(|_| PathBuf::from("dist")),
        )?,
    };
    let existing = read_slot(&base)?;
    let config = collect::collect(flags, existing)?;
    let out = out.unwrap_or_else(|| default_out(&base));
    // Same path, or the same file through another name: copying it onto
    // itself would truncate the base.
    if out == base || std::fs::canonicalize(&out).ok() == Some(std::fs::canonicalize(&base)?) {
        bail!(
            "the output would overwrite the base ISO {}; choose another --out",
            base.display()
        );
    }
    // The token and Wi-Fi passwords about to go in are for the owner only, so
    // the file is created 0600 rather than copied (which takes the base's
    // mode, usually 0644, and follows a symlink already at `out`). An old
    // output is replaced, not opened: a reader could still hold it open.
    match std::fs::remove_file(&out) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(e).with_context(|| format!("can't replace {}", out.display()))
        }
        _ => {}
    }
    let mut dst = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&out)
        .with_context(|| format!("can't create {}", out.display()))?;
    std::io::copy(&mut std::fs::File::open(&base)?, &mut dst)
        .with_context(|| format!("can't copy {} to {}", base.display(), out.display()))?;
    dst.sync_all()?;
    drop(dst);
    write_slot(&out, Some(&config))?;
    println!("Wrote {}. It holds your token and Wi-Fi passwords in plain text: keep it private.\nNext: agentboot flash {}", out.display(), out.display());
    Ok(out)
}

/// `<stem>-personal.iso` beside the base. Replacing ".iso" anywhere in the
/// path would also rewrite a directory named like `x.iso.d`.
fn default_out(base: &Path) -> PathBuf {
    let stem = base.file_stem().unwrap_or_default().to_string_lossy();
    base.with_file_name(format!("{stem}-personal.iso"))
}

/// The stick to write: given with --device, or picked from removable disks.
fn pick_disk(device: Option<String>, force: bool) -> Result<String> {
    if let Some(d) = device {
        if !flash::is_block_device(Path::new(&d)) {
            return Ok(d); // an image file: writing it is harmless
        }
        let disks = host::removable_disks();
        let found = disks
            .iter()
            .any(|x| x.device == d || x.device.replace("/dev/r", "/dev/") == d);
        if !found && !force {
            bail!("{d} is not a removable disk; agentboot only writes to external USB disks");
        }
        // macOS writes the raw device (/dev/rdiskN), much faster than the buffered one
        return Ok(if cfg!(target_os = "macos") && d.starts_with("/dev/disk") {
            d.replace("/dev/disk", "/dev/rdisk")
        } else {
            d
        });
    }
    let disks = host::removable_disks();
    if disks.is_empty() {
        bail!("no USB stick found; plug one in");
    }
    let labels: Vec<String> = disks
        .iter()
        .map(|d| format!("{}  {}", d.name, host::gib(d.bytes)))
        .collect();
    let i = Select::with_theme(&ColorfulTheme::default())
        .with_prompt("Which stick?")
        .items(&labels)
        .default(0)
        .interact()?;
    Ok(disks[i].device.clone())
}

fn slot_on(device: &str) -> Result<Option<StickConfig>> {
    let out = flash::sudo_self("__read-slot", device, None)?;
    Ok(serde_json::from_slice(&out)?)
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Cmd::Build {
            native,
            patch,
            personalise: then,
            src,
            work,
            out,
            live,
            flags,
        } => {
            let iso = build::build(build::Options {
                native,
                patch,
                src,
                work,
                out,
                live,
            })?;
            if then {
                personalise(Some(iso), None, &flags)?;
            }
        }
        Cmd::Personalise { base, out, flags } => {
            personalise(base, out, &flags)?;
        }
        Cmd::Flash {
            iso,
            device,
            yes,
            no_verify,
            force,
        } => {
            read_slot(&iso).context("that isn't an agentboot ISO")?;
            let dev = pick_disk(device, force)?;
            let block = flash::is_block_device(Path::new(&dev));
            if block
                && !yes
                && !Confirm::with_theme(&ColorfulTheme::default())
                    .with_prompt(format!("Erase {dev} and write {}?", iso.display()))
                    .default(false)
                    .interact()?
            {
                bail!("nothing was written");
            }
            if block {
                host::unmount_disk(&dev)?;
            }
            flash::write_image(&iso, Path::new(&dev), !no_verify)?;
            if block {
                host::eject(&dev);
            }
            println!(
                "Done. Boot the machine from the stick (usually F12, F11 or Esc at power-on)."
            );
        }
        Cmd::Refresh {
            device,
            force,
            flags,
        } => {
            let dev = pick_disk(device, force)?;
            if flash::is_block_device(Path::new(&dev)) {
                host::unmount_disk(&dev)?;
            }
            let existing = slot_on(&dev)?;
            let config = collect::collect(&flags, existing)?;
            flash::sudo_self("__write-slot", &dev, Some(&serde_json::to_vec(&config)?))?;
            println!("Updated {dev}.");
        }
        Cmd::Inspect { path } => {
            let config = if flash::is_block_device(Path::new(&path)) {
                slot_on(&path)?
            } else {
                read_slot(Path::new(&path))?
            };
            println!("{}", collect::summarise(config.as_ref()));
        }
        Cmd::WriteImage {
            iso,
            device,
            no_verify,
        } => flash::write_direct(&iso, &device, !no_verify)?,
        Cmd::ReadSlot { device } => print!("{}", serde_json::to_string(&read_slot(&device)?)?),
        Cmd::WriteSlot { device } => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            let config: StickConfig = serde_json::from_str(&s)?;
            write_slot(&device, Some(&config))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_iso_sits_beside_the_base() {
        assert_eq!(
            default_out(Path::new("/x/dist.iso.d/agentboot-2026.11.28-amd64.iso")),
            PathBuf::from("/x/dist.iso.d/agentboot-2026.11.28-amd64-personal.iso")
        );
        assert_eq!(
            default_out(Path::new("base")),
            PathBuf::from("base-personal.iso")
        );
    }
}
