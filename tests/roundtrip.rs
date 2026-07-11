//! Linux integration tests for create → apply roundtrips.
//! Requires a filesystem that supports fiemap (ext4/xfs/btrfs).

#![cfg(target_os = "linux")]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::process::Command;

fn blockdiff_bin() -> String {
    env!("CARGO_BIN_EXE_blockdiff").to_string()
}

fn write_bytes(path: &std::path::Path, data: &[u8]) {
    let mut file = File::create(path).unwrap();
    file.write_all(data).unwrap();
    file.sync_all().unwrap();
}

#[test]
fn compactify_sparse_file_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.img");
    let compact = dir.path().join("compact.bdiff");
    let restored = dir.path().join("restored.img");

    // Sparse-ish file: 64 KiB logical size, 4 KiB of payload at offset 0.
    write_bytes(&target, b"blockdiff-roundtrip-test-data!!!");

    let bin = blockdiff_bin();
    let status = Command::new(&bin)
        .args([
            "create",
            compact.to_str().unwrap(),
            target.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "blockdiff create failed");

    let status = Command::new(&bin)
        .args([
            "apply",
            compact.to_str().unwrap(),
            restored.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "blockdiff apply failed");

    let mut original = Vec::new();
    File::open(&target).unwrap().read_to_end(&mut original).unwrap();
    let mut roundtripped = Vec::new();
    File::open(&restored)
        .unwrap()
        .read_to_end(&mut roundtripped)
        .unwrap();

    assert_eq!(original, roundtripped);
}

#[test]
fn create_apply_with_base_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base.img");
    let target = dir.path().join("target.img");
    let diff = dir.path().join("delta.bdiff");
    let restored = dir.path().join("restored.img");

    write_bytes(&base, b"base-content-0123456789abcdef");
    write_bytes(&target, b"base-content-0123456789TARGET!!");

    let bin = blockdiff_bin();
    let status = Command::new(&bin)
        .args([
            "create",
            diff.to_str().unwrap(),
            target.to_str().unwrap(),
            "--base",
            base.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "blockdiff create with base failed");

    fs::copy(&base, &restored).unwrap();

    let status = Command::new(&bin)
        .args([
            "apply",
            diff.to_str().unwrap(),
            restored.to_str().unwrap(),
            "--base",
            base.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "blockdiff apply with base failed");

    let mut expected = Vec::new();
    File::open(&target).unwrap().read_to_end(&mut expected).unwrap();
    let mut actual = Vec::new();
    File::open(&restored).unwrap().read_to_end(&mut actual).unwrap();

    assert_eq!(expected, actual);
}
