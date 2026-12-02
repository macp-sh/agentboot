//! Finds a file's byte range in an ISO 9660 image, read from a file or straight
//! from a USB stick the image was written to. Only the primary volume
//! descriptor's directory tree is walked; that is enough because the slot path
//! uses names that are already valid ISO 9660 names (AGENTBOOT/SLOT.BIN).
//! Layout: ECMA-119, https://ecma-international.org/publications-and-standards/standards/ecma-119/

use anyhow::{bail, Result};

const SECTOR: usize = 2048;
/// Upper bound on a single ISO 9660 directory extent we will read into memory.
const MAX_DIR_SIZE: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    pub offset: u64,
    pub size: u64,
}

struct Record {
    length: usize,
    lba: u32,
    size: u32,
    is_dir: bool,
    name: Vec<u8>,
}

fn record(b: &[u8], at: usize) -> Result<Record> {
    if at.checked_add(33).is_none_or(|end| end > b.len()) {
        bail!("corrupt ISO 9660 directory record (truncated header)");
    }
    let length = b[at] as usize;
    if length < 33 || at.checked_add(length).is_none_or(|end| end > b.len()) {
        bail!("corrupt ISO 9660 directory record (invalid length {length})");
    }
    let name_len = b[at + 32] as usize;
    if 33 + name_len > length {
        bail!("corrupt ISO 9660 directory record (name exceeds record)");
    }
    Ok(Record {
        length,
        lba: u32::from_le_bytes(b[at + 2..at + 6].try_into().unwrap()),
        size: u32::from_le_bytes(b[at + 10..at + 14].try_into().unwrap()),
        is_dir: b[at + 25] & 0x02 != 0,
        name: b[at + 33..at + 33 + name_len].to_vec(),
    })
}

fn same_name(iso: &[u8], wanted: &str) -> bool {
    let s = String::from_utf8_lossy(iso);
    let s = s.split(';').next().unwrap_or("");
    s.trim_end_matches('.').eq_ignore_ascii_case(wanted)
}

/// `read(offset, length)` returns `length` bytes at `offset`; reads are whole
/// 2048-byte sectors at sector offsets, which macOS raw disks require.
pub fn find_file(
    mut read: impl FnMut(u64, usize) -> Result<Vec<u8>>,
    path: &[&str],
) -> Result<Extent> {
    let pvd = read(16 * SECTOR as u64, SECTOR)?;
    if pvd.len() < 190 || pvd[0] != 1 || &pvd[1..6] != b"CD001" {
        bail!("not an ISO 9660 image (no primary volume descriptor)");
    }
    let block = u16::from_le_bytes([pvd[128], pvd[129]]) as u64;
    if block == 0 || !block.is_power_of_two() || block > 65536 {
        bail!("not an ISO 9660 image (invalid logical block size {block})");
    }
    let mut current = record(&pvd, 156)?;
    for (i, part) in path.iter().enumerate() {
        if !current.is_dir {
            bail!("{} is not a directory", path[..i].join("/"));
        }
        let dir_size = current.size as usize;
        if dir_size > MAX_DIR_SIZE {
            bail!("corrupt ISO 9660 directory (size {dir_size} exceeds limit)");
        }
        let len = dir_size.div_ceil(SECTOR) * SECTOR;
        let offset = (current.lba as u64)
            .checked_mul(block)
            .ok_or_else(|| anyhow::anyhow!("corrupt ISO 9660 directory (LBA overflow)"))?;
        let dir = read(offset, len)?;
        if dir.len() < dir_size {
            bail!("corrupt ISO 9660 directory (short read)");
        }
        let mut found = None;
        let mut at = 0usize;
        while at < dir_size {
            if dir[at] == 0 {
                at = (at / SECTOR + 1) * SECTOR; // records never cross a sector; zero pads the rest
                continue;
            }
            let r = record(&dir, at)?;
            let special = r.name == [0] || r.name == [1];
            if !r.name.is_empty() && !special && same_name(&r.name, part) {
                found = Some(r);
                break;
            }
            at += r.length;
        }
        match found {
            Some(r) => current = r,
            None => bail!("{} not found in the image", path[..=i].join("/")),
        }
    }
    let offset = (current.lba as u64)
        .checked_mul(block)
        .ok_or_else(|| anyhow::anyhow!("corrupt ISO 9660 file (LBA overflow)"))?;
    Ok(Extent {
        offset,
        size: current.size as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_pvd(block: u16, root_size: u32) -> Vec<u8> {
        let mut pvd = vec![0u8; SECTOR];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[128..130].copy_from_slice(&block.to_le_bytes());
        // Root directory record at offset 156 (34 bytes)
        pvd[156] = 34;
        pvd[156 + 2..156 + 6].copy_from_slice(&20u32.to_le_bytes());
        pvd[156 + 10..156 + 14].copy_from_slice(&root_size.to_le_bytes());
        pvd[156 + 25] = 0x02;
        pvd[156 + 32] = 1;
        pvd[156 + 33] = 0;
        pvd
    }

    #[test]
    fn rejects_zero_block_size() {
        let pvd = fake_pvd(0, 2048);
        let err = find_file(|_, _| Ok(pvd.clone()), &["A"]).unwrap_err();
        assert!(err.to_string().contains("invalid logical block size"));
    }

    #[test]
    fn rejects_oversized_directory() {
        let pvd = fake_pvd(2048, (MAX_DIR_SIZE as u32) + 1);
        let err = find_file(|_, _| Ok(pvd.clone()), &["A"]).unwrap_err();
        assert!(err.to_string().contains("exceeds limit"));
    }

    #[test]
    fn rejects_corrupt_directory_record_name_len() {
        let pvd = fake_pvd(2048, 2048);
        let mut dir = vec![0u8; SECTOR];
        dir[0] = 40; // record length 40
        dir[32] = 200; // name_len 200 > 40 - 33
        let err = find_file(
            |off, _| {
                if off == 16 * SECTOR as u64 {
                    Ok(pvd.clone())
                } else {
                    Ok(dir.clone())
                }
            },
            &["A"],
        )
        .unwrap_err();
        assert!(err.to_string().contains("name exceeds record"));
    }
}
