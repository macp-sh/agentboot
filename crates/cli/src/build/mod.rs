//! `agentboot build`: the image build (image.rs) runs as root on Ubuntu 24.04
//! amd64. Anywhere Docker runs (macOS included, through amd64 emulation) it
//! builds in the container from build/Dockerfile, which compiles this CLI and
//! the live tools for Linux and runs `agentboot build --native` inside;
//! `--native` runs it directly on an Ubuntu or Debian host with the tools.

pub mod image;
pub mod theme;

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

const IMAGE_TAG: &str = "agentboot-builder";
/// The chroot needs a Linux filesystem (device nodes, ownership), so work lives
/// in a Docker volume, which also keeps the package caches between builds.
const WORK_VOLUME: &str = "agentboot-work";

/// The repo checkout: the nearest directory up from here with image/theme/theme.json.
pub fn repo_root() -> Result<PathBuf> {
    let mut dir = std::env::current_dir()?;
    loop {
        if dir.join("image/theme/theme.json").exists() {
            return Ok(dir);
        }
        if !dir.pop() {
            bail!("run agentboot build from inside the agentboot repo (no image/theme/theme.json above here)");
        }
    }
}

fn run(cmd: &mut Command) -> Result<()> {
    let status = cmd
        .status()
        .with_context(|| format!("can't run {:?}", cmd.get_program()))?;
    if !status.success() {
        bail!("failed: {cmd:?}");
    }
    Ok(())
}

pub struct Options {
    pub native: bool,
    /// A quick rebuild from the last full build's tree (image::patch).
    pub patch: bool,
    pub src: Option<PathBuf>,
    pub work: Option<PathBuf>,
    pub out: Option<PathBuf>,
    pub live: Option<PathBuf>,
}

/// Builds the base ISO; returns its path on this machine.
pub fn build(o: Options) -> Result<PathBuf> {
    let repo = match &o.src {
        Some(s) => s.clone(),
        None => repo_root()?,
    };
    let out = o.out.clone().unwrap_or_else(|| repo.join("dist"));
    if o.native {
        let live = match o.live {
            Some(l) => l,
            None => sibling_live()?,
        };
        let paths = image::Paths {
            work: o.work.unwrap_or_else(|| repo.join("work")),
            src: repo,
            out,
            live,
        };
        return if o.patch {
            image::patch(paths)
        } else {
            image::build(paths)
        };
    }
    std::fs::create_dir_all(&out)?;
    run(Command::new("docker")
        .args(["build", "--platform", "linux/amd64", "-t", IMAGE_TAG, "-f"])
        .arg(repo.join("build/Dockerfile"))
        .arg(&repo))?;
    let mut cmd = Command::new("docker");
    cmd.args(["run", "--rm", "--privileged", "--platform", "linux/amd64"])
        .arg("-v")
        .arg(format!("{}:/src:ro", repo.display()))
        .arg("-v")
        .arg(format!("{WORK_VOLUME}:/work"))
        .arg("-v")
        .arg(format!("{}:/out", out.display()));
    if let Ok(v) = std::env::var("CLAUDE_CODE_VERSION") {
        cmd.arg("-e").arg(format!("CLAUDE_CODE_VERSION={v}"));
    }
    cmd.args([
        IMAGE_TAG,
        "agentboot",
        "build",
        "--native",
        "--src",
        "/src",
        "--work",
        "/work",
        "--out",
        "/out",
        "--live",
        "/usr/local/lib/agentboot/ab-live",
    ]);
    if o.patch {
        cmd.arg("--patch");
    }
    run(&mut cmd)?;
    newest_base(&out)
}

/// ab-live next to this binary (cargo's target directory), for native builds.
fn sibling_live() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let live = exe.with_file_name("ab-live");
    if live.exists() {
        Ok(live)
    } else {
        bail!("ab-live not found next to {}; build it (cargo build --release -p agentboot-live) or pass --live", exe.display())
    }
}

/// The newest base ISO in a directory, full build or quick rebuild (not
/// personalised copies).
pub fn newest_base(dir: &Path) -> Result<PathBuf> {
    let mut isos: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|r| r.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    isos.retain(|p| {
        let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        n.starts_with("agentboot-")
            && (n.ends_with("-amd64.iso") || n.ends_with("-amd64-patch.iso"))
    });
    // newest first by time: a full build and a quick rebuild on the same day
    // share a date
    isos.sort_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
    isos.pop().with_context(|| {
        format!(
            "no base ISO in {}: run `agentboot build` or pass --base",
            dir.display()
        )
    })
}
