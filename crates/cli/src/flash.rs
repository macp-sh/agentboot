//! Writing an ISO to a stick: raw writes with progress, a flush, then a
//! read-back check that the stick matches the image. Writing a disk needs
//! root, so the privileged step is this same binary under sudo (a hidden
//! command), and only that step runs as root.

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

const CHUNK: usize = 4 << 20;

pub fn is_block_device(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.file_type().is_block_device() || m.file_type().is_char_device())
        .unwrap_or(false)
}

fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

fn progress(label: &str, done: u64, total: u64, started: Instant) {
    let secs = started.elapsed().as_secs_f64().max(0.001);
    let mbps = done as f64 / secs / 1e6;
    eprint!(
        "\r{label} {:>5.1}%  {:>6.0} MB of {:.0} MB  {mbps:>5.1} MB/s ",
        done as f64 * 100.0 / total.max(1) as f64,
        done as f64 / 1e6,
        total as f64 / 1e6
    );
}

/// Writes `iso` to `target` and verifies it. As root (or for a regular file) it
/// does the work here; otherwise it runs itself under sudo.
pub fn write_image(iso: &Path, target: &Path, verify: bool) -> Result<()> {
    if is_block_device(target) && !is_root() {
        let exe = std::env::current_exe()?;
        let mut cmd = Command::new("sudo");
        cmd.arg(exe).arg("__write-image").arg(iso).arg(target);
        if !verify {
            cmd.arg("--no-verify");
        }
        eprintln!("Writing needs administrator rights; sudo may ask for your password.");
        if !cmd.status()?.success() {
            bail!("writing the stick failed");
        }
        return Ok(());
    }
    write_direct(iso, target, verify)
}

pub fn write_direct(iso: &Path, target: &Path, verify: bool) -> Result<()> {
    let total = std::fs::metadata(iso)?.len();
    let mut src = File::open(iso).with_context(|| format!("can't open {}", iso.display()))?;
    let block = is_block_device(target);
    let mut dst = OpenOptions::new()
        .write(true)
        .create(!block)
        .truncate(!block)
        .open(target)
        .with_context(|| format!("can't open {} for writing", target.display()))?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    let started = Instant::now();
    loop {
        let n = read_full(&mut src, &mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        dst.write_all(&buf[..n])?;
        done += n as u64;
        progress("Writing  ", done, total, started);
    }
    dst.sync_all()?;
    drop(dst);
    eprintln!();
    if !verify {
        return Ok(());
    }
    let want = hash.finalize();
    let mut back = File::open(target)?;
    drop_cache(&back)?;
    let mut hash = Sha256::new();
    let mut left = total;
    let started = Instant::now();
    while left > 0 {
        let n = (left as usize).min(CHUNK);
        back.read_exact(&mut buf[..n])
            .context("reading the stick back failed")?;
        hash.update(&buf[..n]);
        left -= n as u64;
        progress("Verifying", total - left, total, started);
    }
    eprintln!();
    if hash.finalize() != want {
        bail!("the stick doesn't match the image: the write failed or the stick is faulty");
    }
    eprintln!("Verified: the stick matches the image.");
    Ok(())
}

/// Drops the target's cached pages, so the read-back comes from the stick and
/// not from the copies Linux kept while writing. Those pages are clean after
/// sync_all, and POSIX_FADV_DONTNEED evicts clean pages; on a block device it
/// acts on the device's own cache.
/// https://man7.org/linux/man-pages/man2/posix_fadvise.2.html
#[cfg(target_os = "linux")]
fn drop_cache(f: &File) -> Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor is open for the whole call; offset 0 with length 0
    // covers the whole file.
    let err = unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    if err != 0 {
        bail!(
            "can't drop the cache before verifying: {}",
            std::io::Error::from_raw_os_error(err)
        );
    }
    Ok(())
}

/// macOS: the device is written and read through its raw (/dev/rdisk) node,
/// which doesn't go through the buffer cache.
#[cfg(not(target_os = "linux"))]
fn drop_cache(_: &File) -> Result<()> {
    Ok(())
}

fn read_full(r: &mut File, buf: &mut [u8]) -> Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// Runs `agentboot <hidden> <device>` under sudo, passing `input` on stdin and returning stdout.
pub fn sudo_self(hidden: &str, device: &str, input: Option<&[u8]>) -> Result<Vec<u8>> {
    let exe = std::env::current_exe()?;
    if is_root() || !is_block_device(Path::new(device)) {
        let mut child = Command::new(exe)
            .arg(hidden)
            .arg(device)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()?;
        if let Some(i) = input {
            child.stdin.take().unwrap().write_all(i)?;
        }
        drop(child.stdin.take());
        let out = child.wait_with_output()?;
        if !out.status.success() {
            bail!("{hidden} failed on {device}");
        }
        return Ok(out.stdout);
    }
    let mut child = Command::new("sudo")
        .arg(exe)
        .arg(hidden)
        .arg(device)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    if let Some(i) = input {
        child.stdin.take().unwrap().write_all(i)?;
    }
    drop(child.stdin.take());
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("{hidden} failed on {device}: is it an agentboot stick?");
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_verifies_a_file_target() {
        let dir = tempfile::tempdir().unwrap();
        let iso = dir.path().join("a.iso");
        let data: Vec<u8> = (0..(9 << 20)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&iso, &data).unwrap();
        let out = dir.path().join("stick.img");
        write_direct(&iso, &out, true).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), data);
    }
}
