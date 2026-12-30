//! Deterministic unit tests for pure-Rust hashing (NIST FIPS 180-4 SHA-256 + BLAKE3)
//! and deterministic ZIP, `.tar.gz`, and `.deb` (`ar`) archive writers.

use crate::android::zip::{read_zip_entries, read_zip_entry_data};
use crate::bundle::archive::{
    ArchiveEntry, blake3_hex, gunzip_bytes, normalize_archive_path, sha256_hex, write_bundle_zip,
    write_deb_archive, write_tar_gz,
};
use crate::bundle::pipeline::short_sha_prefix;

fn read_u16_le(bytes: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([bytes[off], bytes[off + 1]])
}

fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

/// Parses Central Directory & Local File Header metadata from a ZIP slice and returns
/// `(name, version_made_by, lfh_flags, cd_flags, mod_time, mod_date, external_attrs)`.
fn parse_zip_cd_metadata(zip: &[u8]) -> Vec<(String, u16, u16, u16, u16, u16, u32)> {
    let eocd = zip.len() - 22;
    assert_eq!(read_u32_le(zip, eocd), 0x0605_4b50);
    let count = read_u16_le(zip, eocd + 10) as usize;
    let mut pos = read_u32_le(zip, eocd + 16) as usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        assert_eq!(read_u32_le(zip, pos), 0x0201_4b50);
        let version_made_by = read_u16_le(zip, pos + 4);
        let cd_flags = read_u16_le(zip, pos + 8);
        let mod_time = read_u16_le(zip, pos + 12);
        let mod_date = read_u16_le(zip, pos + 14);
        let name_len = read_u16_le(zip, pos + 28) as usize;
        let extra_len = read_u16_le(zip, pos + 30) as usize;
        let comment_len = read_u16_le(zip, pos + 32) as usize;
        let external_attrs = read_u32_le(zip, pos + 38);
        let lfh_off = read_u32_le(zip, pos + 42) as usize;
        assert_eq!(read_u32_le(zip, lfh_off), 0x0403_4b50);
        let lfh_flags = read_u16_le(zip, lfh_off + 6);
        let name = String::from_utf8(zip[pos + 46..pos + 46 + name_len].to_vec()).unwrap();
        out.push((name, version_made_by, lfh_flags, cd_flags, mod_time, mod_date, external_attrs));
        pos += 46 + name_len + extra_len + comment_len;
    }
    out
}

/// Parses POSIX ustar / GNU LongLink entries from an uncompressed tar buffer.
/// Returns `(full_path, mode, mtime, uid, gid, uname, gname, payload)`.
pub(super) fn parse_tar_entries(tar: &[u8]) -> Vec<(String, u32, u64, u64, u64, String, String, Vec<u8>)> {
    let mut pos = 0usize;
    let mut pending_long_name: Option<String> = None;
    let mut out = Vec::new();
    while pos + 512 <= tar.len() {
        let hdr = &tar[pos..pos + 512];
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        assert_eq!(&hdr[257..263], b"ustar\0", "expected ustar magic");
        let parse_oct = |slice: &[u8]| -> u64 {
            let s = std::str::from_utf8(slice)
                .unwrap()
                .trim_matches(|c: char| c == '\0' || c == ' ');
            if s.is_empty() { 0 } else { u64::from_str_radix(s, 8).unwrap() }
        };
        let parse_cstr = |slice: &[u8]| -> String {
            let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
            String::from_utf8(slice[..end].to_vec()).unwrap()
        };

        // Verify tar header checksum.
        let expected_sum = parse_oct(&hdr[148..156]) as u32;
        let mut actual_sum = 0u32;
        for (i, &b) in hdr.iter().enumerate() {
            actual_sum += if (148..156).contains(&i) { u32::from(b' ') } else { u32::from(b) };
        }
        assert_eq!(actual_sum, expected_sum, "tar header checksum mismatch");

        let name = parse_cstr(&hdr[0..100]);
        let mode = parse_oct(&hdr[100..108]) as u32;
        let uid = parse_oct(&hdr[108..116]);
        let gid = parse_oct(&hdr[116..124]);
        let size = parse_oct(&hdr[124..136]) as usize;
        let mtime = parse_oct(&hdr[136..148]);
        let typeflag = hdr[156];
        let uname = parse_cstr(&hdr[265..297]);
        let gname = parse_cstr(&hdr[297..329]);
        let prefix = parse_cstr(&hdr[345..500]);

        let data_start = pos + 512;
        let data_end = data_start + size;
        let payload = tar[data_start..data_end].to_vec();
        let blocks = size.div_ceil(512);
        pos = data_start + blocks * 512;

        if typeflag == b'L' {
            let trimmed = payload.strip_suffix(&[0]).unwrap_or(&payload);
            pending_long_name = Some(String::from_utf8(trimmed.to_vec()).unwrap());
            continue;
        }
        let full_path = if let Some(long) = pending_long_name.take() {
            long
        } else if !prefix.is_empty() {
            format!("{prefix}/{name}")
        } else {
            name
        };
        out.push((full_path, mode, mtime, uid, gid, uname, gname, payload));
    }
    out
}

/// Parses Unix `ar` archive members, returning `(name, mode, data)`.
pub(super) fn parse_ar_members(ar: &[u8]) -> Vec<(String, String, Vec<u8>)> {
    assert_eq!(&ar[..8], b"!<arch>\n");
    let mut pos = 8usize;
    let mut out = Vec::new();
    while pos < ar.len() {
        assert!(pos + 60 <= ar.len(), "truncated ar member header");
        let hdr = &ar[pos..pos + 60];
        assert_eq!(&hdr[58..60], b"`\n");
        let name = std::str::from_utf8(&hdr[0..16]).unwrap().trim().to_string();
        let mode = std::str::from_utf8(&hdr[40..48]).unwrap().trim().to_string();
        let size: usize = std::str::from_utf8(&hdr[48..58]).unwrap().trim().parse().unwrap();
        let start = pos + 60;
        let end = start + size;
        out.push((name, mode, ar[start..end].to_vec()));
        pos = end;
        if size % 2 == 1 {
            assert_eq!(ar[pos], b'\n', "expected even-byte newline pad in ar member");
            pos += 1;
        }
    }
    out
}

#[test]
fn sha256_matches_nist_fips_180_4_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    let million_a = vec![b'a'; 1_000_000];
    assert_eq!(
        sha256_hex(&million_a),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
    // Empty BLAKE3 standard vector.
    assert_eq!(
        blake3_hex(b""),
        "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
    );
}

#[test]
fn bundle_zip_is_deterministic_sets_unix_permissions_and_rejects_traversal() {
    let entries_a = vec![
        ArchiveEntry::file("App.app/Contents/Info.plist", b"<plist/>".to_vec()),
        ArchiveEntry::executable("App.app/Contents/MacOS/demo", b"ELF-OR-MACHO".to_vec()),
    ];
    let entries_b = vec![entries_a[1].clone(), entries_a[0].clone()];

    let zip_a = write_bundle_zip(&entries_a).unwrap();
    let zip_b = write_bundle_zip(&entries_b).unwrap();
    assert_eq!(zip_a, zip_b, "ZIP output must be byte-identical regardless of input order");

    let summary = read_zip_entries(&zip_a).unwrap();
    assert_eq!(summary.len(), 2);
    assert_eq!(summary[0].name, "App.app/Contents/Info.plist");
    assert_eq!(summary[1].name, "App.app/Contents/MacOS/demo");
    assert_eq!(
        read_zip_entry_data(&zip_a, "App.app/Contents/MacOS/demo").unwrap(),
        b"ELF-OR-MACHO"
    );

    let cd = parse_zip_cd_metadata(&zip_a);
    assert_eq!(cd[0].1, 0x0314);
    assert_eq!(cd[0].2, 0x0800); // LFH UTF-8 flag
    assert_eq!(cd[0].3, 0x0800); // CDH UTF-8 flag
    assert_eq!(cd[0].4, 0x0000);
    assert_eq!(cd[0].5, 0x0021);
    assert_eq!(cd[0].6, 0o100644 << 16);
    assert_eq!(cd[1].1, 0x0314);
    assert_eq!(cd[1].2, 0x0800);
    assert_eq!(cd[1].3, 0x0800);
    assert_eq!(cd[1].6, 0o100755 << 16);

    for bad in [
        "../escape.txt",
        "a/../../escape.txt",
        "/etc/passwd",
        "\\windows\\system32",
        "C:\\evil.exe",
        "C:/evil.exe",
        "bad\0name",
        "",
    ] {
        assert!(normalize_archive_path(bad).is_err(), "expected rejection for {bad:?}");
        assert!(write_bundle_zip(&[ArchiveEntry::file(bad, b"x".to_vec())]).is_err());
    }
}

#[test]
fn tar_gz_is_deterministic_handles_long_paths_and_sets_modes() {
    let ustar_long = format!(
        "demo-linux-x86_64/usr/share/demo/{}/{}",
        "nested-segment-0123456789".repeat(3),
        "asset.dat"
    );
    assert!(ustar_long.len() > 100 && ustar_long.len() < 255);

    let gnu_long = format!(
        "demo-linux-x86_64/usr/share/{}/file.bin",
        "very-long-single-segment-".repeat(6)
    );
    assert!(gnu_long.len() > 150);

    let entries_a = vec![
        ArchiveEntry::file(&gnu_long, b"gnu-long".to_vec()),
        ArchiveEntry::executable("demo-linux-x86_64/usr/bin/demo", b"bin-bytes".to_vec()),
        ArchiveEntry::file(&ustar_long, b"ustar-long".to_vec()),
    ];
    let entries_b = vec![entries_a[1].clone(), entries_a[2].clone(), entries_a[0].clone()];

    let gz_a = write_tar_gz(&entries_a).unwrap();
    let gz_b = write_tar_gz(&entries_b).unwrap();
    assert_eq!(gz_a, gz_b, ".tar.gz must be byte-identical regardless of input order");
    assert_eq!(&gz_a[0..10], &[0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0x02, 0x03]);

    let raw_tar = gunzip_bytes(&gz_a).unwrap();
    let parsed = parse_tar_entries(&raw_tar);
    assert_eq!(parsed.len(), 3);

    let bin = parsed.iter().find(|e| e.0 == "demo-linux-x86_64/usr/bin/demo").unwrap();
    assert_eq!(bin.1, 0o755);
    assert_eq!(bin.2, 0);
    assert_eq!(bin.3, 0);
    assert_eq!(bin.4, 0);
    assert_eq!(bin.5, "root");
    assert_eq!(bin.6, "root");
    assert_eq!(bin.7, b"bin-bytes");

    let ustar_entry = parsed.iter().find(|e| e.0 == ustar_long).unwrap();
    assert_eq!(ustar_entry.1, 0o644);
    assert_eq!(ustar_entry.7, b"ustar-long");

    let gnu_entry = parsed.iter().find(|e| e.0 == gnu_long).unwrap();
    assert_eq!(gnu_entry.1, 0o644);
    assert_eq!(gnu_entry.7, b"gnu-long");

    assert!(write_tar_gz(&[ArchiveEntry::file("../bad", b"x".to_vec())]).is_err());
}

#[test]
fn deb_archive_has_valid_ar_framing_and_deterministic_tarballs() {
    let control = vec![
        ArchiveEntry::file("control", b"Package: demo\nVersion: 1.0.0\n".to_vec()),
        ArchiveEntry::executable("postinst", b"#!/bin/sh\necho ok\n".to_vec()),
    ];
    let data = vec![
        ArchiveEntry::executable("usr/bin/demo", b"ELF-DEMO".to_vec()),
        ArchiveEntry::file("usr/share/applications/com.example.demo.desktop", b"[Desktop Entry]\n".to_vec()),
    ];

    let deb_a = write_deb_archive(&control, &data).unwrap();
    let deb_b = write_deb_archive(&control, &data).unwrap();
    assert_eq!(deb_a, deb_b, ".deb output must be byte-identical");

    let members = parse_ar_members(&deb_a);
    assert_eq!(members.len(), 3);
    assert_eq!(members[0].0, "debian-binary");
    assert_eq!(members[0].1, "100644");
    assert_eq!(members[0].2, b"2.0\n");

    assert_eq!(members[1].0, "control.tar.gz");
    let ctrl_tar = parse_tar_entries(&gunzip_bytes(&members[1].2).unwrap());
    assert!(ctrl_tar.iter().any(|e| e.0 == "./control" && e.1 == 0o644));
    assert!(ctrl_tar.iter().any(|e| e.0 == "./postinst" && e.1 == 0o755));

    assert_eq!(members[2].0, "data.tar.gz");
    let data_tar = parse_tar_entries(&gunzip_bytes(&members[2].2).unwrap());
    assert!(data_tar.iter().any(|e| e.0 == "./usr/bin/demo" && e.1 == 0o755 && e.7 == b"ELF-DEMO"));
    assert!(data_tar.iter().any(|e| e.0 == "./usr/share/applications/com.example.demo.desktop" && e.1 == 0o644));
}

#[test]
fn short_sha_prefix_handles_short_and_utf8_inputs() {
    assert_eq!(short_sha_prefix(""), "");
    assert_eq!(short_sha_prefix("deadbeef"), "deadbeef");
    assert_eq!(short_sha_prefix("0123456789ab"), "0123456789ab");
    assert_eq!(short_sha_prefix("0123456789abcdef"), "0123456789ab");
    assert_eq!(short_sha_prefix("\u{00e9}\u{00e9}\u{00e9}"), "\u{00e9}\u{00e9}\u{00e9}");
    assert_eq!(short_sha_prefix("0123456789a\u{00e9}bc"), "0123456789a\u{00e9}");
    assert_eq!(short_sha_prefix("🦀🦀🦀🦀"), "🦀🦀🦀🦀");
}

#[cfg(any(unix, windows))]
mod symlink_tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::CliError;
    use crate::bundle::archive::{collect_dir_entries, copy_path_recursive, non_symlink_metadata};
    use crate::bundle::pipeline::dir_byte_size;

    static SYM_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let id = SYM_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "rune-cli-archive-sym-{tag}-{}-{id}",
                std::process::id()
            ));
            fs::remove_dir_all(&dir).ok();
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    fn assert_symlink_err(err: CliError, ctx: &str) {
        assert!(
            err.message.contains("symlink") || err.message.contains("reparse"),
            "{ctx}: unexpected error: {}",
            err.message
        );
    }

    fn assert_dir_rejected(dir: &Path, dst: &Path) {
        let empty = BTreeSet::new();
        assert_symlink_err(
            collect_dir_entries(dir, "", &empty).unwrap_err(),
            "collect_dir_entries",
        );
        assert_symlink_err(
            copy_path_recursive(dir, dst).unwrap_err(),
            "copy_path_recursive",
        );
        assert_symlink_err(dir_byte_size(dir).unwrap_err(), "dir_byte_size");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_self_referential_and_external_file_symlinks() {
        use std::os::unix::fs::symlink;

        let td = TempDir::new("unix");
        let secret = td.path().join("outside-secret.txt");
        fs::write(&secret, b"secret").unwrap();
        assert!(non_symlink_metadata(&secret).unwrap().is_file());

        let ext_dir = td.path().join("ext");
        fs::create_dir_all(&ext_dir).unwrap();
        let leak = ext_dir.join("leak.txt");
        symlink(&secret, &leak).unwrap();
        assert_symlink_err(non_symlink_metadata(&leak).unwrap_err(), "non_symlink_metadata");
        assert_symlink_err(
            copy_path_recursive(&leak, &td.path().join("leak-copy")).unwrap_err(),
            "copy_path_recursive leaf",
        );
        assert_dir_rejected(&ext_dir, &td.path().join("dst-ext"));

        let cycle_dir = td.path().join("cycle");
        fs::create_dir_all(&cycle_dir).unwrap();
        symlink(&cycle_dir, cycle_dir.join("parent-loop")).unwrap();
        assert_dir_rejected(&cycle_dir, &td.path().join("dst-cycle"));

        let self_dir = td.path().join("self-ref");
        fs::create_dir_all(&self_dir).unwrap();
        let self_link = self_dir.join("self");
        symlink(&self_link, &self_link).unwrap();
        assert_dir_rejected(&self_dir, &td.path().join("dst-self"));
    }

    #[cfg(windows)]
    fn create_windows_junction(link: &Path, target: &Path) {
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .expect("invoke cmd mklink /J");
        assert!(
            out.status.success(),
            "mklink /J {} -> {} failed ({}): {}{}",
            link.display(),
            target.display(),
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }

    #[cfg(windows)]
    #[test]
    fn rejects_self_referential_and_external_file_symlinks() {
        use std::os::windows::fs::{symlink_dir, symlink_file};

        const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

        let td = TempDir::new("win");
        let secret = td.path().join("outside-secret.txt");
        fs::write(&secret, b"secret").unwrap();
        assert!(non_symlink_metadata(&secret).unwrap().is_file());

        let ext_dir = td.path().join("ext");
        fs::create_dir_all(&ext_dir).unwrap();
        let leak = ext_dir.join("leak.txt");
        match symlink_file(&secret, &leak) {
            Ok(()) => {
                assert_symlink_err(non_symlink_metadata(&leak).unwrap_err(), "non_symlink_metadata");
                assert_symlink_err(
                    copy_path_recursive(&leak, &td.path().join("leak-copy")).unwrap_err(),
                    "copy_path_recursive leaf",
                );
                assert_dir_rejected(&ext_dir, &td.path().join("dst-ext"));
                fs::remove_file(&leak).ok();
            }
            Err(err) if err.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => {
                // Fall back to an NTFS directory junction, which needs no symlink privilege.
                let outside_dir = td.path().join("outside-dir");
                fs::create_dir_all(&outside_dir).unwrap();
                fs::write(outside_dir.join("secret.txt"), b"secret").unwrap();
                let leak_dir = ext_dir.join("leak-dir");
                create_windows_junction(&leak_dir, &outside_dir);
                assert_symlink_err(
                    non_symlink_metadata(&leak_dir).unwrap_err(),
                    "non_symlink_metadata junction",
                );
                assert_symlink_err(
                    copy_path_recursive(&leak_dir, &td.path().join("leak-dir-copy")).unwrap_err(),
                    "copy_path_recursive junction leaf",
                );
                assert_dir_rejected(&ext_dir, &td.path().join("dst-ext"));
                fs::remove_dir(&leak_dir).ok();
            }
            Err(err) => panic!("unexpected symlink_file error: {err}"),
        }

        let cycle_dir = td.path().join("cycle");
        fs::create_dir_all(&cycle_dir).unwrap();
        let loop_link = cycle_dir.join("parent-loop");
        match symlink_dir(&cycle_dir, &loop_link) {
            Ok(()) => {}
            Err(err) if err.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => {
                create_windows_junction(&loop_link, &cycle_dir);
            }
            Err(err) => panic!("unexpected symlink_dir error: {err}"),
        }
        assert_symlink_err(
            non_symlink_metadata(&loop_link).unwrap_err(),
            "non_symlink_metadata cycle",
        );
        assert_symlink_err(
            copy_path_recursive(&loop_link, &td.path().join("loop-copy")).unwrap_err(),
            "copy_path_recursive cycle leaf",
        );
        assert_dir_rejected(&cycle_dir, &td.path().join("dst-cycle"));
        fs::remove_dir(&loop_link).ok();
    }
}