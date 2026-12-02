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

/// The SHA-256 of this release's source archive, set by the release workflow
/// (.github/workflows/release.yml) when it builds the binaries. Unset in a
/// build from a checkout.
const SOURCE_SHA256: Option<&str> = option_env!("AGENTBOOT_SRC_SHA256");
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What the image is built from: the checkout this runs in or, for a released
/// binary run anywhere else, the source of its own release, downloaded once
/// and checked against the hash built into it.
fn source() -> Result<PathBuf> {
    match (repo_root(), SOURCE_SHA256) {
        (Ok(repo), _) => Ok(repo),
        (Err(_), Some(sha)) => release_source(sha),
        (Err(e), None) => Err(e),
    }
}

fn release_source(sha: &str) -> Result<PathBuf> {
    let cache = cache_dir()?.join(format!("src-{VERSION}"));
    if cache.join("image/theme/theme.json").exists() {
        return Ok(cache);
    }
    let url = format!(
        "https://github.com/macp-sh/agentboot/releases/download/v{VERSION}/agentboot-src-{VERSION}.tar.gz"
    );
    eprintln!("Downloading the agentboot {VERSION} source to build from...");
    let data = image::download(&url)?;
    let got = image::sha256_hex(&data);
    if got != sha {
        bail!("the source from {url} does not match this release (SHA-256 {got}, expected {sha})");
    }
    // Unpacked beside the cache and renamed into place, so an interrupted
    // download never leaves a half-unpacked tree that looks complete.
    let parent = cache.parent().context("cache path has no parent")?;
    std::fs::create_dir_all(parent)?;
    let staging = parent.join(format!(".src-{VERSION}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    let archive = staging.join("src.tar.gz");
    std::fs::write(&archive, &data)?;
    // The archive holds one top-level folder, agentboot-<version>/.
    run(Command::new("tar")
        .arg("-xzf")
        .arg(&archive)
        .arg("-C")
        .arg(&staging)
        .arg("--strip-components=1"))?;
    std::fs::remove_file(&archive)?;
    let _ = std::fs::remove_dir_all(&cache);
    std::fs::rename(&staging, &cache)?;
    Ok(cache)
}

/// Where downloaded sources are kept: $XDG_CACHE_HOME, else ~/Library/Caches
/// on macOS and ~/.cache elsewhere.
fn cache_dir() -> Result<PathBuf> {
    if let Some(x) = std::env::var_os("XDG_CACHE_HOME").filter(|x| !x.is_empty()) {
        return Ok(PathBuf::from(x).join("agentboot"));
    }
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
    Ok(if cfg!(target_os = "macos") {
        home.join("Library/Caches/agentboot")
    } else {
        home.join(".cache/agentboot")
    })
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
    let checkout = o.src.is_some() || repo_root().is_ok();
    let repo = match &o.src {
        Some(s) => s.clone(),
        None => source()?,
    };
    // Outside a checkout the ISO goes to dist/ where this runs, the same place
    // `personalise` looks for it by default.
    let out = o.out.clone().unwrap_or_else(|| {
        if checkout {
            repo.join("dist")
        } else {
            PathBuf::from("dist")
        }
    });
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
