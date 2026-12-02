//! ab-mount: find the installed system on this machine's disks and mount it at /mnt.
//!   ab-mount            unlock (LUKS, BitLocker), assemble (mdadm, LVM, ZFS), mount read-only
//!   ab-mount --rw       mount the same system again, writable, for repairs
//!   ab-mount --unmount  undo all of it
//!   ab-mount --dry-run  print what it would unlock, assemble and mount, and change nothing
//! ab-chroot runs a shell (or a command) inside the mounted system.

use crate::status::RUN;
use crate::util::{interactive, printable, run};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{BufRead, Write};
use std::path::Path;

const MNT: &str = "/mnt";
const PROBE: &str = "/run/agentboot/probe";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Candidate {
    /// "linux" or "windows"
    kind: String,
    device: String,
    fstype: String,
    /// btrfs subvolume holding the root, or the ZFS dataset for fstype "zfs".
    subvol: Option<String>,
    os: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct MountState {
    root: Option<Candidate>,
    rw: bool,
    mounts: Vec<String>,
    zpools: Vec<String>,
    mappers: Vec<String>,
}

struct Dev {
    name: String,
    /// The whole disk this device is on.
    disk: String,
    path: String,
    fstype: Option<String>,
    size: String,
    label: Option<String>,
    mounted: bool,
    has_children: bool,
}

fn state_path() -> String {
    format!("{RUN}/mount.json")
}

fn load() -> MountState {
    fs::read_to_string(state_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save(s: &MountState) {
    let _ = fs::write(
        state_path(),
        serde_json::to_string_pretty(s).unwrap_or_default(),
    );
}

fn devices() -> Vec<Dev> {
    let out = run(&[
        "lsblk",
        "-J",
        "-o",
        "NAME,PATH,FSTYPE,TYPE,SIZE,LABEL,MOUNTPOINTS",
    ])
    .out;
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&out) else {
        return vec![];
    };
    let mut flat = Vec::new();
    fn walk(d: &serde_json::Value, disk: &str, flat: &mut Vec<Dev>) {
        let s = |k: &str| d[k].as_str().map(String::from);
        flat.push(Dev {
            name: s("name").unwrap_or_default(),
            disk: disk.to_string(),
            path: s("path").unwrap_or_default(),
            fstype: s("fstype"),
            size: s("size").unwrap_or_default(),
            label: s("label").map(|l| printable(&l)),
            mounted: d["mountpoints"]
                .as_array()
                .is_some_and(|m| m.iter().any(|x| x.is_string())),
            has_children: d["children"].as_array().is_some_and(|c| !c.is_empty()),
        });
        if let Some(children) = d["children"].as_array() {
            for c in children {
                walk(c, disk, flat);
            }
        }
    }
    for d in v["blockdevices"].as_array().into_iter().flatten() {
        let disk = d["name"].as_str().unwrap_or_default().to_string();
        walk(d, &disk, &mut flat);
    }
    flat
}

fn ask(q: &str) -> String {
    print!("{q}");
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    let _ = std::io::stdin().lock().read_line(&mut s);
    s.trim().to_string()
}

fn unlock(state: &mut MountState) {
    let boot = crate::boot::boot_disks();
    for d in devices() {
        if boot.contains(&d.disk) {
            continue;
        }
        let fstype = d.fstype.as_deref().unwrap_or("");
        let luks = fstype == "crypto_LUKS";
        let bitlocker = fstype == "BitLocker";
        if (!luks && !bitlocker) || d.has_children {
            continue;
        }
        let what = if luks { "LUKS" } else { "BitLocker" };
        let label = d
            .label
            .as_ref()
            .map(|l| format!(", {l}"))
            .unwrap_or_default();
        let a = ask(&format!(
            "Unlock {} ({}{label}, {what})? [Y/n] ",
            d.path, d.size
        ));
        if !a.is_empty() && !a.to_lowercase().starts_with('y') {
            continue;
        }
        let mapper = format!("ab-{}", d.name);
        if bitlocker {
            println!("Type the BitLocker password or the 48-digit recovery key.");
        }
        // Opening doesn't write to the disk; the filesystems inside are mounted read-only unless --rw.
        let ok = if luks {
            interactive(&["cryptsetup", "open", &d.path, &mapper])
        } else {
            interactive(&["cryptsetup", "bitlkOpen", &d.path, &mapper])
        };
        if ok {
            state.mappers.push(mapper);
        } else {
            println!("Could not unlock {}; skipping it.", d.path);
        }
    }
}

/// Runs a command built as owned strings; true when it succeeded.
fn run_owned(cmd: &[String]) -> bool {
    run(&cmd.iter().map(String::as_str).collect::<Vec<_>>()).ok
}

/// The commands that assemble arrays and volume groups (not ZFS, whose pools
/// are listed first), as assemble runs them.
fn assemble_cmds(rw: bool) -> Vec<Vec<String>> {
    let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    vec![
        if rw {
            v(&["mdadm", "--assemble", "--scan"])
        } else {
            v(&["mdadm", "--assemble", "--scan", "--readonly"])
        },
        v(&["vgchange", "-ay"]),
    ]
}

/// A pool `zpool import` offers: its name and its numeric id.
#[derive(Debug, PartialEq)]
struct Pool {
    name: String,
    id: String,
}

/// The zpool import command for one pool. By id, not name: the name comes from
/// the disk being repaired, and one starting with "-" would be read as an option.
fn zpool_import_cmd(pool: &Pool, rw: bool) -> Vec<String> {
    let mut a = vec!["zpool", "import", "-N", "-f", "-R", MNT];
    if !rw {
        a.extend(["-o", "readonly=on"]);
    }
    a.push(&pool.id);
    a.iter().map(|s| s.to_string()).collect()
}

fn pools() -> Vec<Pool> {
    parse_pools(&run(&["zpool", "import"]).out)
}

/// The pools in `zpool import` output, each "pool: <name>" followed by its
/// "id: <number>". A name ZFS itself would refuse (it must start with a letter
/// and hold only letters, digits and _-.:) is left out, since it is later
/// passed to `zpool export` by name.
/// https://openzfs.github.io/openzfs-docs/man/master/8/zpool-create.8.html
fn parse_pools(out: &str) -> Vec<Pool> {
    let valid = |n: &str| {
        n.starts_with(|c: char| c.is_ascii_alphabetic())
            && n.chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-.:".contains(c))
    };
    let mut found = Vec::new();
    let mut name: Option<String> = None;
    for l in out.lines().map(str::trim) {
        if let Some(n) = l.strip_prefix("pool: ") {
            name = Some(n.to_string());
        } else if let (Some(id), Some(n)) = (l.strip_prefix("id: "), name.take()) {
            if valid(&n) && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
                found.push(Pool {
                    name: n,
                    id: id.to_string(),
                });
            }
        }
    }
    found
}

fn assemble(state: &mut MountState, rw: bool) {
    let [md, lvm] = <[Vec<String>; 2]>::try_from(assemble_cmds(rw)).unwrap_or_default();
    // Read-only arrays start no resync or recovery, which would write to the
    // members. https://manpages.ubuntu.com/manpages/noble/man8/mdadm.8.html
    run_owned(&md);
    if rw {
        // Arrays a read-only run already started stay read-only until told
        // otherwise, and a writable mount on top of them would fail.
        for name in read_only_arrays(&fs::read_to_string("/proc/mdstat").unwrap_or_default()) {
            run(&["mdadm", "--readwrite", &format!("/dev/{name}")]);
        }
    }
    run_owned(&lvm);
    for pool in pools() {
        if run_owned(&zpool_import_cmd(&pool, rw)) {
            state.zpools.push(pool.name);
        }
    }
}

/// Arrays /proc/mdstat lists as "mdN : active (read-only) ...". "auto-read-only"
/// is left alone: the kernel makes those writable on their first write.
fn read_only_arrays(mdstat: &str) -> Vec<&str> {
    mdstat
        .lines()
        .filter_map(|l| l.split_once(" : "))
        .filter(|(_, rest)| rest.split_whitespace().any(|w| w == "(read-only)"))
        .map(|(name, _)| name.trim())
        .collect()
}

/// Mount options that don't write to the filesystem. A plain `ro` mount still
/// replays a dirty journal on ext3/ext4 (mount(8),
/// https://manpages.ubuntu.com/manpages/noble/man8/mount.8.html), and on XFS
/// (https://docs.kernel.org/admin-guide/xfs.html, norecovery) and btrfs
/// (https://btrfs.readthedocs.io/en/latest/ch-mount-options.html, nologreplay)
/// the same goes for their logs. That would write to a disk that may be
/// failing or that belongs to a hibernated system. Ubuntu's kernel mounts ext2
/// with the ext4 driver, which takes noload too.
fn mount_mode(fstype: &str, rw: bool) -> &'static str {
    match (rw, fstype) {
        (true, _) => "rw",
        (false, "ext2" | "ext3" | "ext4") => "ro,noload",
        (false, "xfs") => "ro,norecovery",
        (false, "btrfs") => "ro,nologreplay",
        (false, _) => "ro",
    }
}

fn os_name(root: &str) -> Option<String> {
    for f in ["etc/os-release", "usr/lib/os-release"] {
        if let Ok(text) = fs::read_to_string(format!("{root}/{f}")) {
            return Some(
                text.lines()
                    .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                    .map(|v| printable(v.trim_matches('"')))
                    .unwrap_or_else(|| "Linux".into()),
            );
        }
    }
    None
}

fn candidates(state: &MountState) -> Vec<Candidate> {
    let mut found = Vec::new();
    let _ = fs::create_dir_all(PROBE);
    // never the drive the live system booted from, all of its disks
    let boot = crate::boot::boot_disks();
    for d in devices() {
        if boot.contains(&d.disk) {
            continue;
        }
        let Some(fstype) = d.fstype.clone() else {
            continue;
        };
        if d.mounted || d.label.as_deref() == Some(agentboot_core::slot::VOLUME_LABEL) {
            continue;
        }
        match fstype.as_str() {
            "ext4" | "ext3" | "ext2" | "xfs" | "f2fs" => {
                if !run(&["mount", "-o", mount_mode(&fstype, false), &d.path, PROBE]).ok {
                    continue;
                }
                if let Some(os) = os_name(PROBE) {
                    found.push(Candidate {
                        kind: "linux".into(),
                        device: d.path.clone(),
                        fstype,
                        subvol: None,
                        os,
                    });
                }
                run(&["umount", PROBE]);
            }
            "btrfs" => {
                let opts = format!("{},subvolid=5", mount_mode("btrfs", false));
                if !run(&["mount", "-o", &opts, &d.path, PROBE]).ok {
                    continue;
                }
                for sub in [
                    "",
                    "@",
                    "@rootfs",
                    "root",
                    "rootfs",
                    "@/.snapshots/1/snapshot",
                ] {
                    let dir = if sub.is_empty() {
                        PROBE.to_string()
                    } else {
                        format!("{PROBE}/{sub}")
                    };
                    if let Some(os) = os_name(&dir) {
                        found.push(Candidate {
                            kind: "linux".into(),
                            device: d.path.clone(),
                            fstype: "btrfs".into(),
                            subvol: (!sub.is_empty()).then(|| sub.to_string()),
                            os,
                        });
                        break;
                    }
                }
                run(&["umount", PROBE]);
            }
            "ntfs" => {
                if !run(&["mount", "-t", "ntfs-3g", "-o", "ro", &d.path, PROBE]).ok {
                    continue;
                }
                if Path::new(&format!("{PROBE}/Windows/System32")).exists() {
                    found.push(Candidate {
                        kind: "windows".into(),
                        device: d.path.clone(),
                        fstype,
                        subvol: None,
                        os: "Windows".into(),
                    });
                }
                run(&["umount", PROBE]);
            }
            _ => {}
        }
    }
    if !state.zpools.is_empty() {
        for line in run(&[
            "zfs",
            "list",
            "-H",
            "-o",
            "name,mountpoint",
            "-t",
            "filesystem",
        ])
        .out
        .lines()
        {
            if let Some((name, "/")) = line.split_once('\t') {
                found.push(Candidate {
                    kind: "linux".into(),
                    device: name.into(),
                    fstype: "zfs".into(),
                    subvol: Some(name.into()),
                    os: format!("ZFS {name}"),
                });
            }
        }
    }
    found
}

fn must(cmd: &[&str]) -> Result<()> {
    let r = run(cmd);
    if !r.ok {
        bail!("{}: {}", cmd.join(" "), r.err.trim());
    }
    Ok(())
}

/// The command that mounts a found system's root at /mnt.
fn root_mount_cmd(c: &Candidate, rw: bool) -> Vec<String> {
    let mode = mount_mode(&c.fstype, rw);
    let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    match c.fstype.as_str() {
        "zfs" => {
            let ds = c.subvol.as_deref().unwrap_or("");
            if rw {
                v(&["zfs", "mount", ds])
            } else {
                v(&["zfs", "mount", "-o", "ro", ds])
            }
        }
        "ntfs" => v(&["mount", "-t", "ntfs-3g", "-o", mode, &c.device, MNT]),
        _ => {
            let opts = c
                .subvol
                .as_ref()
                .map(|s| format!("{mode},subvol={s}"))
                .unwrap_or_else(|| mode.to_string());
            v(&["mount", "-o", &opts, &c.device, MNT])
        }
    }
}

fn mount_root(c: &Candidate, rw: bool, mounts: &mut Vec<String>) -> Result<()> {
    let _ = fs::create_dir_all(MNT);
    let cmd = root_mount_cmd(c, rw);
    must(&cmd.iter().map(String::as_str).collect::<Vec<_>>())?;
    if c.fstype == "zfs" {
        run(&["zfs", "mount", "-a"]); // the pool's other datasets under the same altroot
    }
    mounts.push(MNT.into());
    Ok(())
}

/// ab-mount --dry-run: what a real run would do on this machine, changing
/// nothing. Finding the systems takes the same read-only probe mounts a real
/// run makes (no journal replay); unlocking and assembling are only listed,
/// so systems inside locked or unassembled volumes show up after a real run.
fn dry_run(rw: bool) -> Result<()> {
    let q = |c: &[String]| c.join(" ");
    println!(
        "ab-mount would, {}:",
        if rw { "writable" } else { "read-only" }
    );
    let boot = crate::boot::boot_disks();
    let locked: Vec<Dev> = devices()
        .into_iter()
        .filter(|d| {
            matches!(d.fstype.as_deref(), Some("crypto_LUKS" | "BitLocker"))
                && !d.has_children
                && !boot.contains(&d.disk)
        })
        .collect();
    for d in &locked {
        let verb = if d.fstype.as_deref() == Some("BitLocker") {
            "bitlkOpen"
        } else {
            "open"
        };
        println!(
            "  ask to unlock: cryptsetup {verb} {} ab-{}",
            d.path, d.name
        );
    }
    for c in assemble_cmds(rw) {
        println!("  run: {}", q(&c));
    }
    for pool in pools() {
        println!("  run: {}", q(&zpool_import_cmd(&pool, rw)));
    }
    let found = candidates(&MountState::default());
    if found.is_empty() {
        println!("  find no installed system on the disks as they are now");
    }
    for c in &found {
        println!(
            "  mount {} from {}: {}",
            c.os,
            c.device,
            q(&root_mount_cmd(c, rw))
        );
    }
    if found.iter().any(|c| c.kind == "linux") {
        println!(
            "  then the system's own filesystems from its fstab (/boot, /boot/efi, /home, ...)"
        );
    }
    Ok(())
}

/// The block device an fstab entry names, or None if it names anything else.
/// The fstab is the hostile disk's, so a path there could be a regular file
/// (mount would loop-mount it) or a partition on the stick this booted from.
fn resolve_spec(spec: &str, boot: &[String]) -> Option<String> {
    let dev = match spec.split_once('=') {
        Some((k @ ("UUID" | "LABEL" | "PARTUUID" | "PARTLABEL"), v)) => {
            run(&["blkid", "-t", &format!("{k}={v}"), "-o", "device"])
                .out
                .lines()
                .next()
                .map(String::from)?
        }
        _ => spec.to_string(),
    };
    // /dev/disk/by-*/ names and /dev/mapper/ entries are symlinks; lsblk lists
    // devices by their own names, so both sides are compared resolved.
    let real = fs::canonicalize(&dev).ok()?;
    let on: Vec<Dev> = devices()
        .into_iter()
        .filter(|d| fs::canonicalize(&d.path).ok().as_ref() == Some(&real))
        .collect();
    (!on.is_empty() && !on.iter().any(|d| boot.contains(&d.disk))).then_some(dev)
}

/// The filesystem actually on a device. The fstab's type can't be trusted: one
/// saying "auto" or "vfat" for an ext4 partition would get a plain `ro`
/// mount, and mount detects ext4 itself and replays its journal.
fn probe_fstype(dev: &str) -> Option<String> {
    let t = run(&["blkid", "-p", "-s", "TYPE", "-o", "value", "--", dev]).out;
    let t = t.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Mounts the system's own local filesystems from its fstab (/boot, /boot/efi, /home, ...).
fn mount_fstab(rw: bool, mounts: &mut Vec<String>) {
    let Ok(fstab) = fs::read_to_string(format!("{MNT}/etc/fstab")) else {
        return;
    };
    let boot = crate::boot::boot_disks();
    for raw in fstab.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 3 {
            continue;
        }
        let (spec, mp, kind, options) = (f[0], f[1], f[2], f.get(3).copied().unwrap_or("defaults"));
        if mp == "/"
            || !mp.starts_with('/')
            || [
                "swap", "tmpfs", "proc", "sysfs", "nfs", "nfs4", "cifs", "none",
            ]
            .contains(&kind)
        {
            continue;
        }
        if options.split(',').any(|o| o == "bind" || o == "noauto") {
            continue;
        }
        let Some(dev) = resolve_spec(spec, &boot) else {
            println!("  skipped {mp}: {spec} is not a disk on this machine");
            continue;
        };
        let Some(fstype) = probe_fstype(&dev) else {
            println!("  skipped {mp}: no filesystem found on {dev}");
            continue;
        };
        let mut opts = vec![mount_mode(&fstype, rw).to_string()];
        opts.extend(
            options
                .split(',')
                .filter(|o| o.starts_with("subvol=") || o.starts_with("subvolid="))
                .map(String::from),
        );
        let Some(target) = fstab_target(mp) else {
            println!("  skipped {mp}: it would mount outside {MNT}");
            continue;
        };
        let r = run(&[
            "mount",
            "-t",
            &fstype,
            "-o",
            &opts.join(","),
            "--",
            &dev,
            &target,
        ]);
        if r.ok {
            mounts.push(target);
        } else {
            println!("  skipped {mp}: {}", r.err.trim());
        }
    }
}

/// Where an fstab mount point goes under /mnt, made ready to mount on, or None
/// if it would land outside /mnt. The fstab and the directories it names come
/// from the disk being repaired, which may be hostile: a `..` or a symlinked
/// directory there would otherwise mount that disk over the live system (its
/// /usr, say) and run its code as root, or create directories outside /mnt.
fn fstab_target(mp: &str) -> Option<String> {
    fstab_target_under(Path::new(MNT), mp)
}

fn fstab_target_under(root: &Path, mp: &str) -> Option<String> {
    if !lexically_inside(mp) {
        return None;
    }
    let root_real = fs::canonicalize(root).ok()?;
    let mut cur = root_real.clone();
    for part in mp.split('/').filter(|p| !p.is_empty()) {
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(_) => {
                // Existing path (possibly a symlink): resolve before descending further.
                let real = fs::canonicalize(&cur).ok()?;
                if !real.starts_with(&root_real) {
                    return None;
                }
                cur = real;
            }
            Err(_) => {
                // Parent is already verified inside root_real; safe to create.
                fs::create_dir(&cur).ok()?;
            }
        }
    }
    let real = fs::canonicalize(&cur).ok()?;
    real.starts_with(&root_real)
        .then(|| real.to_string_lossy().into_owned())
}

/// An absolute mount point with no `.` or `..` components.
fn lexically_inside(mp: &str) -> bool {
    mp.starts_with('/') && mp.split('/').all(|c| c != ".." && c != ".")
}

fn unmount_all(s: &mut MountState, close_all: bool) {
    for m in s.mounts.iter().rev() {
        run(&["umount", "-l", m]);
    }
    run(&["umount", "-R", "-l", MNT]);
    for p in &s.zpools {
        run(&["zpool", "export", "-f", p]);
    }
    s.mounts.clear();
    s.zpools.clear();
    if close_all {
        run(&["vgchange", "-an"]);
        for m in &s.mappers {
            run(&["cryptsetup", "close", m]);
        }
        s.mappers.clear();
    }
}

pub fn mount(args: &[String]) -> Result<()> {
    let mut state = load();
    if args.iter().any(|a| a == "--unmount") {
        if state.mounts.is_empty() && state.mappers.is_empty() && state.zpools.is_empty() {
            println!("Nothing is mounted by ab-mount.");
            return Ok(());
        }
        unmount_all(&mut state, true);
        save(&MountState::default());
        println!("Unmounted.");
        return Ok(());
    }
    let rw = args.iter().any(|a| a == "--rw");
    if args.iter().any(|a| a == "--dry-run") {
        return dry_run(rw);
    }
    if !state.mounts.is_empty() {
        unmount_all(&mut state, false);
    }
    state.rw = rw;
    unlock(&mut state);
    assemble(&mut state, rw);
    let root = match state.root.clone() {
        Some(r) => r,
        None => {
            let found = candidates(&state);
            if found.is_empty() {
                bail!("no installed system found. `lsblk -f` lists what is on the disks; mount by hand with mount -o ro DEVICE /mnt");
            }
            if found.len() == 1 {
                found[0].clone()
            } else {
                for (i, c) in found.iter().enumerate() {
                    let sub = c
                        .subvol
                        .as_ref()
                        .filter(|_| c.fstype == "btrfs")
                        .map(|s| format!(" ({s})"))
                        .unwrap_or_default();
                    println!("  {}. {}  {}{sub}", i + 1, c.os, c.device);
                }
                let pick: usize = ask(&format!("Which system? [1-{}] ", found.len()))
                    .parse()
                    .unwrap_or(1);
                found[pick.clamp(1, found.len()) - 1].clone()
            }
        }
    };
    let mut mounts = Vec::new();
    mount_root(&root, rw, &mut mounts)?;
    if root.kind == "linux" {
        mount_fstab(rw, &mut mounts);
    }
    state.mounts = mounts;
    state.root = Some(root.clone());
    save(&state);
    println!(
        "{} is mounted {} at {MNT}.{}",
        root.os,
        if rw { "writable" } else { "read-only" },
        if rw {
            ""
        } else {
            " ab-mount --rw makes it writable."
        }
    );
    if root.kind == "linux" {
        println!("ab-chroot runs commands inside it.");
    }
    Ok(())
}

pub fn chroot(args: &[String]) -> Result<i32> {
    let state = load();
    if state.mounts.is_empty() || state.root.as_ref().map(|r| r.kind.as_str()) != Some("linux") {
        bail!("mount a Linux system first with ab-mount");
    }
    if !state.rw {
        println!("Note: the system is read-only; ab-mount --rw first to change anything.");
    }
    let mut binds = vec!["dev", "dev/pts", "proc", "sys", "run"];
    if Path::new("/sys/firmware/efi/efivars").exists() {
        binds.push("sys/firmware/efi/efivars");
    }
    let mut done = Vec::new();
    let mnt_real = fs::canonicalize(MNT).unwrap_or_else(|_| Path::new(MNT).to_path_buf());
    for b in binds {
        let target = format!("{MNT}/{b}");
        let Ok(real) = fs::canonicalize(&target) else {
            continue;
        };
        if !real.starts_with(&mnt_real) {
            continue;
        }
        let real_s = real.to_string_lossy().into_owned();
        if run(&["mount", "--bind", &format!("/{b}"), &real_s]).ok {
            done.push(real_s);
        }
    }
    let mut cmd = vec!["chroot", MNT];
    let owned: Vec<String> = if args.is_empty() {
        vec!["/bin/bash".into(), "-l".into()]
    } else {
        args.to_vec()
    };
    cmd.extend(owned.iter().map(String::as_str));
    let ok = interactive(&cmd);
    for m in done.iter().rev() {
        run(&["umount", "-l", m]);
    }
    Ok(if ok { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fstab_mount_points_stay_under_mnt() {
        assert!(lexically_inside("/boot/efi"));
        assert!(lexically_inside("/home"));
        assert!(!lexically_inside("/../usr"));
        assert!(!lexically_inside("/boot/../../etc"));
        assert!(!lexically_inside("/./boot"));
        assert!(!lexically_inside("boot"));
    }

    #[test]
    fn fstab_target_refuses_symlink_escape_without_creating_dirs() {
        let base = std::env::temp_dir().join(format!("ab-mount-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let mnt = base.join("mnt");
        let outside = base.join("outside");
        fs::create_dir_all(&mnt).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, mnt.join("escape")).unwrap();

        assert!(fstab_target_under(&mnt, "/escape/evil").is_none());
        assert!(!outside.join("evil").exists());
        assert!(fstab_target_under(&mnt, "/boot/efi").is_some());
        assert!(mnt.join("boot/efi").is_dir());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn dry_run_and_real_run_share_their_commands() {
        let c = Candidate {
            kind: "linux".into(),
            device: "/dev/nvme0n1p2".into(),
            fstype: "ext4".into(),
            subvol: None,
            os: "Debian 13".into(),
        };
        assert_eq!(
            root_mount_cmd(&c, false).join(" "),
            "mount -o ro,noload /dev/nvme0n1p2 /mnt"
        );
        assert_eq!(
            root_mount_cmd(&c, true).join(" "),
            "mount -o rw /dev/nvme0n1p2 /mnt"
        );
        let tank = Pool {
            name: "tank".into(),
            id: "1234567890".into(),
        };
        assert!(zpool_import_cmd(&tank, false)
            .join(" ")
            .ends_with("-o readonly=on 1234567890"));
        assert!(!zpool_import_cmd(&tank, true).contains(&"readonly=on".to_string()));
        assert!(assemble_cmds(false)[0].contains(&"--readonly".to_string()));
    }

    #[test]
    fn pools_are_imported_by_id_and_odd_names_left_out() {
        let out = "   pool: tank
     id: 1234567890
  state: ONLINE

   pool: -o
     id: 42

   pool: rpool
     id: 987
";
        assert_eq!(
            parse_pools(out),
            vec![
                Pool {
                    name: "tank".into(),
                    id: "1234567890".into()
                },
                Pool {
                    name: "rpool".into(),
                    id: "987".into()
                },
            ]
        );
    }

    #[test]
    fn finds_read_only_arrays() {
        let mdstat = "Personalities : [raid1]\nmd127 : active (read-only) raid1 sdb1[1] sda1[0]\n      1046528 blocks super 1.2 [2/2] [UU]\n\nmd126 : active (auto-read-only) raid1 sdc1[0] sdd1[1]\nmd125 : active raid1 sde1[0] sdf1[1]\nunused devices: <none>\n";
        assert_eq!(read_only_arrays(mdstat), vec!["md127"]);
    }

    #[test]
    fn read_only_mounts_skip_log_replay() {
        assert_eq!(mount_mode("ext4", false), "ro,noload");
        assert_eq!(mount_mode("xfs", false), "ro,norecovery");
        assert_eq!(mount_mode("btrfs", false), "ro,nologreplay");
        assert_eq!(mount_mode("vfat", false), "ro");
        assert_eq!(mount_mode("ext4", true), "rw");
    }
}
