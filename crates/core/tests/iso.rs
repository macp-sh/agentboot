//! The slot inside a real ISO 9660 image, made by xorriso (the tool the build uses).

use agentboot_core::image::{read_slot, write_slot};
use agentboot_core::slot::{encode, ClaudeToken, StickConfig, MAGIC};
use std::fs;
use std::process::Command;

fn config() -> StickConfig {
    StickConfig {
        version: 1,
        written: "2026-11-28T00:00:00Z".into(),
        claude: Some(ClaudeToken {
            token: "sk-ant-oat01-test".into(),
            expires: "2027-11-28T00:00:00Z".into(),
        }),
        wifi: vec![],
        ssh_keys: vec![],
        keyboard: "us".into(),
        timezone: "UTC".into(),
    }
}

fn make_iso(dir: &std::path::Path) -> std::path::PathBuf {
    let root = dir.join("root");
    fs::create_dir_all(root.join("AGENTBOOT")).unwrap();
    fs::create_dir_all(root.join("casper")).unwrap();
    // filler before the slot, so the slot is not at the first data sector
    fs::write(root.join("casper/filler.bin"), vec![7u8; 300_000]).unwrap();
    fs::write(root.join("AGENTBOOT/SLOT.BIN"), encode(None).unwrap()).unwrap();
    let iso = dir.join("test.iso");
    let out = Command::new("xorriso")
        .args([
            "-as",
            "mkisofs",
            "-iso-level",
            "3",
            "-full-iso9660-filenames",
            "-J",
            "-joliet-long",
            "-r",
            "-V",
            "AGENTBOOT",
            "-o",
        ])
        .arg(&iso)
        .arg(&root)
        .output()
        .expect("xorriso must be installed to run this test");
    assert!(
        out.status.success(),
        "xorriso failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    iso
}

#[test]
fn fresh_image_has_empty_slot() {
    let dir = tempfile::tempdir().unwrap();
    let iso = make_iso(dir.path());
    assert_eq!(read_slot(&iso).unwrap(), None);
}

#[test]
fn writes_and_reads_back_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let iso = make_iso(dir.path());
    let size = fs::metadata(&iso).unwrap().len();
    write_slot(&iso, Some(&config())).unwrap();
    assert_eq!(fs::metadata(&iso).unwrap().len(), size);
    assert_eq!(read_slot(&iso).unwrap(), Some(config()));
    write_slot(&iso, None).unwrap();
    assert_eq!(read_slot(&iso).unwrap(), None);
}

#[test]
fn refuses_a_file_too_small_to_be_an_iso() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("small.bin");
    fs::write(&f, b"hello").unwrap();
    assert!(read_slot(&f)
        .unwrap_err()
        .to_string()
        .contains("not an ISO 9660 image"));
}

#[test]
fn refuses_non_iso() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("x.bin");
    fs::write(&f, vec![0u8; 64 * 1024]).unwrap();
    assert!(read_slot(&f)
        .unwrap_err()
        .to_string()
        .contains("not an ISO 9660 image"));
}

/// Where the slot's bytes start in the image file.
fn slot_offset(iso: &std::path::Path) -> usize {
    let data = fs::read(iso).unwrap();
    data.windows(MAGIC.len())
        .position(|w| w == MAGIC)
        .expect("slot magic in the image")
}

#[test]
fn rewrites_a_torn_slot_but_not_a_foreign_one() {
    let dir = tempfile::tempdir().unwrap();
    let iso = make_iso(dir.path());
    write_slot(&iso, Some(&config())).unwrap();
    let at = slot_offset(&iso);

    // A torn write: the magic survives, the JSON after the header doesn't.
    let mut data = fs::read(&iso).unwrap();
    data[at + MAGIC.len() + 4] = 0xff;
    fs::write(&iso, &data).unwrap();
    assert!(read_slot(&iso).is_err());
    write_slot(&iso, Some(&config())).unwrap();
    assert_eq!(read_slot(&iso).unwrap(), Some(config()));

    // Without the magic the bytes aren't a slot, so they stay untouched.
    data[at..at + MAGIC.len()].fill(0);
    fs::write(&iso, &data).unwrap();
    assert!(write_slot(&iso, None).is_err());
    assert_eq!(fs::read(&iso).unwrap(), data);
}
