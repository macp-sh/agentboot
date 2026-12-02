//! Reads and writes the configuration slot in an ISO file or on a written stick.

use crate::iso9660::{find_file, Extent};
use crate::slot::{decode, encode, StickConfig, MAGIC, SLOT_DIR, SLOT_FILE, SLOT_SIZE};
use anyhow::{bail, Context, Result};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::Path;

fn locate(f: &File) -> Result<Extent> {
    let extent = find_file(
        |offset, len| {
            let mut buf = vec![0u8; len];
            f.read_exact_at(&mut buf, offset).map_err(|e| {
                if e.kind() == std::io::ErrorKind::UnexpectedEof {
                    anyhow::anyhow!("not an ISO 9660 image (too small)")
                } else {
                    e.into()
                }
            })?;
            Ok(buf)
        },
        &[SLOT_DIR, SLOT_FILE],
    )?;
    if extent.size as usize != SLOT_SIZE {
        bail!(
            "slot is {} bytes, expected {SLOT_SIZE}: not an agentboot image",
            extent.size
        );
    }
    Ok(extent)
}

pub fn read_slot(path: &Path) -> Result<Option<StickConfig>> {
    let f = File::open(path).with_context(|| format!("can't open {}", path.display()))?;
    let Extent { offset, .. } = locate(&f)?;
    let mut buf = vec![0u8; SLOT_SIZE];
    f.read_exact_at(&mut buf, offset)?;
    decode(&buf)
}

pub fn write_slot(path: &Path, config: Option<&StickConfig>) -> Result<()> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("can't open {} for writing", path.display()))?;
    let Extent { offset, .. } = locate(&f)?;
    let mut current = vec![0u8; SLOT_SIZE];
    f.read_exact_at(&mut current, offset)?;
    // Refuses to write over anything that is not a slot. A slot whose magic is
    // there but whose contents don't decode (a write torn by pulling the stick)
    // is still ours, and rewriting it is the only way to fix it.
    if let Err(e) = decode(&current) {
        if !current.starts_with(MAGIC) {
            return Err(e);
        }
    }
    f.write_all_at(&encode(config)?, offset)?;
    f.sync_all()?;
    Ok(())
}
