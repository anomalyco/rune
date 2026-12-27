//! Cross-OS unit tests for Authenticode-safe `RNWINSETUP_V1` PE overlays, PE32/PE32+ security
//! directory parsing, SHA-256 tamper rejection, and strict ZIP path-traversal refusal.

#![forbid(unsafe_code)]

use std::io::Cursor;
use std::path::{Path, PathBuf};

use super::{
    IMAGE_SIZEOF_SECTION_HEADER, MAX_ZIP_TOTAL_BYTES, OVERLAY_FOOTER_SIZE, OVERLAY_MAGIC,
    SetupMeta, append_overlay, build_test_zip, extract_archive, extract_overlay_payload,
    extract_zip_bytes, parse_pe_layout_reader, read_bounded_archive_bytes, read_overlay_from_bytes,
    strip_pe_cert_table,
};
use crate::win_install::product::{ProductSpec, WinFileAssoc};

/// Builds a minimal syntactically valid unsigned PE32 (`pe32_plus = false`) or PE32+
/// (`pe32_plus = true`) executable buffer with 16 data directory slots and a body stub.
fn make_minimal_pe(pe32_plus: bool, body_len: usize) -> Vec<u8> {
    let lfanew: usize = 0x80;
    let opt_size: usize = if pe32_plus { 240 } else { 224 };
    let headers_end = lfanew + 24 + opt_size;
    let mut buf = vec![0u8; headers_end + body_len];
    buf[0..2].copy_from_slice(b"MZ");
    buf[0x3C..0x40].copy_from_slice(&(lfanew as u32).to_le_bytes());
    buf[lfanew..lfanew + 4].copy_from_slice(b"PE\0\0");
    // SizeOfOptionalHeader at COFF + 16 (lfanew + 20)
    buf[lfanew + 20..lfanew + 22].copy_from_slice(&(opt_size as u16).to_le_bytes());
    let opt = lfanew + 24;
    let magic: u16 = if pe32_plus { 0x020B } else { 0x010B };
    buf[opt..opt + 2].copy_from_slice(&magic.to_le_bytes());
    // NumberOfRvaAndSizes = 16
    let num_rva_off = opt + if pe32_plus { 108 } else { 92 };
    buf[num_rva_off..num_rva_off + 4].copy_from_slice(&16u32.to_le_bytes());
    // Non-zero stub bytes
    for (i, b) in buf[headers_end..].iter_mut().enumerate() {
        *b = ((i * 31 + 7) & 0xFF) as u8;
    }
    buf
}

/// Simulates Authenticode `signtool` appending a `WIN_CERTIFICATE` blob at the end of a PE
/// image (optionally inserting `pre_pad` zero alignment bytes) and populating
/// `DataDirectory[IMAGE_DIRECTORY_ENTRY_SECURITY]` + `CheckSum`.
fn simulate_authenticode_sign(pe: &mut Vec<u8>, pre_pad: usize, cert_len: usize) -> u64 {
    let mut cursor = Cursor::new(pe.as_slice());
    let (layout, _) = parse_pe_layout_reader(&mut cursor).expect("parse PE before signing");
    pe.resize(pe.len() + pre_pad, 0);
    let cert_offset = pe.len() as u64;
    let mut cert = vec![0xA5u8; cert_len];
    if cert.len() >= 8 {
        cert[0..4].copy_from_slice(&(cert_len as u32).to_le_bytes());
        cert[4..6].copy_from_slice(&0x0200u16.to_le_bytes()); // WIN_CERT_REVISION_2_0
        cert[6..8].copy_from_slice(&0x0002u16.to_le_bytes()); // WIN_CERT_TYPE_PKCS_SIGNED_DATA
    }
    pe.extend_from_slice(&cert);
    let sec_off = layout.security_dir_offset.expect("security dir slot") as usize;
    pe[sec_off..sec_off + 4].copy_from_slice(&(cert_offset as u32).to_le_bytes());
    pe[sec_off + 4..sec_off + 8].copy_from_slice(&(cert_len as u32).to_le_bytes());
    let cs_off = layout.checksum_offset as usize;
    pe[cs_off..cs_off + 4].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
    cert_offset
}

fn sample_meta() -> SetupMeta {
    let spec = ProductSpec::new("Acme Studio", "com.acme.studio", "acme.exe", "2.3.4")
        .with_scheme("acme")
        .with_extra_schemes(vec!["acme-beta".into(), "ACME://".into()])
        .with_file_types(vec![
            WinFileAssoc::new(".acmedoc", "com.acme.studio.doc")
                .with_mime("application/x-acme-doc")
                .with_description("Acme Document")
                .with_role("Editor"),
        ])
        .with_app_artifact("acme", "desktop")
        .with_channels("beta", "dev");
    SetupMeta::from_product(&spec)
}

#[test]
fn pe32_and_pe32_plus_unsigned_and_signed_overlay_roundtrip() {
    let zip = build_test_zip(&[
        ("acme.exe", b"MZ-fake-app-binary-payload-1234567890"),
        ("assets/readme.txt", b"hello from RNWINSETUP_V1"),
    ]);
    let meta = sample_meta();

    for pe32_plus in [false, true] {
        // Odd body length tests 8-byte alignment padding before payload/meta/footer.
        let mut pe = make_minimal_pe(pe32_plus, 137);
        assert!(read_overlay_from_bytes(&pe).unwrap().is_none());

        let footer = append_overlay(&mut pe, &zip, &meta).expect("append overlay");
        assert_eq!(pe.len() % 8, 0, "overlay end must be 8-byte aligned");
        assert_eq!(footer.payload_offset % 8, 0);
        assert_eq!(footer.meta_offset % 8, 0);
        assert_eq!(&pe[pe.len() - OVERLAY_FOOTER_SIZE..pe.len() - OVERLAY_FOOTER_SIZE + 16], &OVERLAY_MAGIC);

        let unsigned_info = read_overlay_from_bytes(&pe)
            .expect("read unsigned overlay")
            .expect("overlay present");
        assert_eq!(unsigned_info.overlay_end, pe.len() as u64);
        assert_eq!(unsigned_info.footer, footer);
        assert_eq!(unsigned_info.meta, meta);

        // Simulate Authenticode signing appending WIN_CERTIFICATE after the overlay.
        let mut signed = pe.clone();
        let cert_offset = simulate_authenticode_sign(&mut signed, 0, 512);
        let signed_info = read_overlay_from_bytes(&signed)
            .expect("read signed overlay")
            .expect("signed overlay present");
        assert_eq!(signed_info.overlay_end, cert_offset);
        assert_eq!(signed_info.footer, footer);
        assert_eq!(signed_info.meta, meta);

        // Also accept external signers that insert 1..7 zero alignment bytes before WIN_CERTIFICATE.
        let mut padded_signed = pe.clone();
        let padded_cert_off = simulate_authenticode_sign(&mut padded_signed, 4, 256);
        let padded_info = read_overlay_from_bytes(&padded_signed)
            .expect("read zero-padded signed overlay")
            .expect("padded overlay present");
        assert_eq!(padded_info.overlay_end, padded_cert_off);
        assert_eq!(padded_info.footer, footer);

        // Strip certificate table cleanly and confirm re-appending works.
        assert!(strip_pe_cert_table(&mut signed).expect("strip cert"));
        assert_eq!(signed.len(), pe.len());
        assert!(!strip_pe_cert_table(&mut signed).expect("already unsigned"));
    }
}

#[test]
fn signed_pe_without_overlay_returns_none_and_tampered_payload_fails_sha256() {
    let mut plain_signed = make_minimal_pe(true, 256);
    simulate_authenticode_sign(&mut plain_signed, 0, 128);
    assert!(
        read_overlay_from_bytes(&plain_signed)
            .expect("signed PE without overlay")
            .is_none()
    );

    let zip = build_test_zip(&[("acme.exe", b"clean-payload-content")]);
    let meta = sample_meta();
    let mut setup = make_minimal_pe(true, 128);
    let footer = append_overlay(&mut setup, &zip, &meta).unwrap();
    simulate_authenticode_sign(&mut setup, 0, 256);

    // Flip one bit inside the payload region while keeping footer & cert intact.
    setup[footer.payload_offset as usize] ^= 0x01;
    let err = read_overlay_from_bytes(&setup).unwrap_err();
    assert!(
        err.contains("SHA-256"),
        "expected SHA-256 mismatch error, got: {err}"
    );
}

#[test]
fn overlay_extracts_valid_zip_and_refuses_traversal_and_unsafe_entries() {
    let sb = std::env::temp_dir().join(format!("rune-overlay-zip-test-{}", std::process::id()));
    std::fs::remove_dir_all(&sb).ok();

    let zip = build_test_zip(&[
        ("acme.exe", b"binary-bytes-v2"),
        ("sub/config.json", b"{\"ok\":true}"),
    ]);
    let mut setup = make_minimal_pe(true, 64);
    let meta = sample_meta();
    append_overlay(&mut setup, &zip, &meta).unwrap();
    simulate_authenticode_sign(&mut setup, 0, 128);

    let info = read_overlay_from_bytes(&setup).unwrap().unwrap();
    let out_dir = sb.join("extracted");
    let mut cursor = Cursor::new(setup.as_slice());
    extract_overlay_payload(&mut cursor, &info, &out_dir).expect("extract valid zip overlay");
    assert_eq!(
        std::fs::read(out_dir.join("acme.exe")).unwrap(),
        b"binary-bytes-v2"
    );
    assert_eq!(
        std::fs::read(out_dir.join("sub").join("config.json")).unwrap(),
        b"{\"ok\":true}"
    );

    // Unsafe archive entries must all be refused before writing anything outside dest.
    for bad_name in [
        "../escape.txt",
        "sub/../../escape.txt",
        "/abs/path.txt",
        "dir\\backslash.txt",
        "C:drive.txt",
        "CON.txt",
        "trailing.",
    ] {
        let bad_zip = build_test_zip(&[(bad_name, b"evil")]);
        let bad_dir = sb.join("bad-out");
        let err = extract_zip_bytes(&bad_zip, &bad_dir).unwrap_err();
        assert!(
            err.contains("unsafe archive path"),
            "expected unsafe path refusal for {bad_name:?}, got: {err}"
        );
    }

    // Duplicate case-colliding entries must be refused.
    let dup_zip = build_test_zip(&[("Acme.exe", b"one"), ("acme.exe", b"two")]);
    let dup_err = extract_zip_bytes(&dup_zip, &sb.join("dup-out")).unwrap_err();
    assert!(dup_err.contains("duplicate"), "got: {dup_err}");

    // CRC-32 corruption inside ZIP must be refused.
    let mut corrupt_zip = build_test_zip(&[("acme.exe", b"stored-bytes")]);
    // Flip a byte in the stored file body inside the local file entry.
    let pos = corrupt_zip
        .windows(b"stored-bytes".len())
        .position(|w| w == b"stored-bytes")
        .expect("stored payload present");
    corrupt_zip[pos] ^= 0xFF;
    let crc_err = extract_zip_bytes(&corrupt_zip, &sb.join("crc-out")).unwrap_err();
    assert!(crc_err.contains("CRC-32"), "got: {crc_err}");

    std::fs::remove_dir_all(&sb).ok();
}

#[test]
fn setup_meta_merge_and_effective_schemes_deduplicate() {
    let protected = PathBuf::from(r"C:\Data\KeepSafe");
    let host = ProductSpec::new("Host", "com.host.app", "host.exe", "1.0.0")
        .with_protected_data_dirs(vec![protected.clone()]);
    let meta = sample_meta();
    let merged = meta.merge_onto(&host);
    assert_eq!(merged.name, "Acme Studio");
    assert_eq!(merged.version, "2.3.4");
    assert_eq!(merged.exe, "acme.exe");
    assert_eq!(merged.protected_data_dirs, vec![protected]);
    assert_eq!(merged.effective_schemes(), vec!["acme", "acme-beta"]);
    assert_eq!(merged.file_types.len(), 1);
    assert_eq!(merged.file_types[0].normalized_ext(), "acmedoc");
    assert_eq!(
        merged.file_types[0].effective_prog_id(&merged.app_id),
        "com.acme.studio.doc"
    );
    assert!(meta.family_prefix.is_empty());
    assert!(merged.family_prefix.is_empty());
    let opted = ProductSpec::new("Acme Studio", "com.acme.studio", "acme.exe", "2.3.4")
        .with_family("com.acme.studio", vec!["com.acme.legacy".to_owned()]);
    let round = SetupMeta::from_product(&opted).to_product();
    assert_eq!(round.family_prefix, "com.acme.studio");
    assert_eq!(round.family_ids, vec!["com.acme.legacy"]);
}

#[test]
fn pe_layout_accounts_for_section_headers_and_rejects_section_table_overlap() {
    let section_count: usize = 3;
    let section_table_bytes = section_count * IMAGE_SIZEOF_SECTION_HEADER as usize;
    let zip = build_test_zip(&[("acme.exe", b"payload")]);
    let meta = sample_meta();

    for pe32_plus in [false, true] {
        let opt_end = (0x80 + 24 + if pe32_plus { 240 } else { 224 }) as u64;
        let mut pe = make_minimal_pe(pe32_plus, section_table_bytes + 64);
        pe[0x80 + 6..0x80 + 8].copy_from_slice(&(section_count as u16).to_le_bytes());

        let (layout, file_len) = parse_pe_layout_reader(&mut Cursor::new(pe.as_slice()))
            .expect("parse PE with sections");
        assert_eq!(layout.headers_end, opt_end + section_table_bytes as u64);
        assert_eq!(file_len, pe.len() as u64);

        let mut signed = pe.clone();
        append_overlay(&mut signed, &zip, &meta).expect("append overlay after section table");
        simulate_authenticode_sign(&mut signed, 0, 128);
        assert!(read_overlay_from_bytes(&signed).expect("read signed").is_some());

        // Reject a security directory pointing inside the section header table.
        let mut bad_cert = pe.clone();
        let sec_off = layout.security_dir_offset.expect("security dir slot") as usize;
        bad_cert[sec_off..sec_off + 4].copy_from_slice(&((opt_end + 40) as u32).to_le_bytes());
        bad_cert[sec_off + 4..sec_off + 8].copy_from_slice(&16u32.to_le_bytes());
        let (bad_layout, bad_len) =
            parse_pe_layout_reader(&mut Cursor::new(bad_cert.as_slice())).expect("parse bad cert");
        let cert_err = bad_layout.overlay_end(bad_len).unwrap_err();
        assert!(cert_err.contains("overlaps PE headers"), "got: {cert_err}");

        // Reject an overlay payload offset pointing inside the section header table.
        let mut bad_overlay = pe.clone();
        let mut footer = append_overlay(&mut bad_overlay, &zip, &meta).expect("append overlay");
        footer.payload_offset = opt_end;
        let footer_start = bad_overlay.len() - OVERLAY_FOOTER_SIZE;
        bad_overlay[footer_start..].copy_from_slice(&footer.to_bytes());
        let overlay_err = read_overlay_from_bytes(&bad_overlay).unwrap_err();
        assert!(overlay_err.contains("overlap PE headers"), "got: {overlay_err}");

        let mut exact = make_minimal_pe(pe32_plus, section_table_bytes);
        exact[0x80 + 6..0x80 + 8].copy_from_slice(&(section_count as u16).to_le_bytes());
        let (exact_layout, exact_len) =
            parse_pe_layout_reader(&mut Cursor::new(exact.as_slice())).expect("exact EOF sections");
        assert_eq!(exact_layout.headers_end, exact_len);

        let mut truncated = make_minimal_pe(pe32_plus, section_table_bytes - 1);
        truncated[0x80 + 6..0x80 + 8].copy_from_slice(&(section_count as u16).to_le_bytes());
        let trunc_err =
            parse_pe_layout_reader(&mut Cursor::new(truncated.as_slice())).unwrap_err();
        assert_eq!(trunc_err, "PE section table extends past EOF");
    }
}

#[test]
fn extract_archive_and_bounded_reader_enforce_max_archive_size() {
    let path = Path::new("sample.zip");
    let exact = read_bounded_archive_bytes(Cursor::new(b"abcd".as_slice()), Some(4), 4, path)
        .expect("exact-size archive reads cleanly");
    assert_eq!(exact, b"abcd");

    let mut untouched = Cursor::new(b"abc".as_slice());
    let known_err = read_bounded_archive_bytes(&mut untouched, Some(5), 4, path).unwrap_err();
    assert!(
        known_err.contains("exceeds maximum archive size"),
        "got: {known_err}"
    );
    assert_eq!(untouched.position(), 0);

    for known_len in [None, Some(2)] {
        let mut reader = Cursor::new(b"abcdef".as_slice());
        let err = read_bounded_archive_bytes(&mut reader, known_len, 4, path).unwrap_err();
        assert!(err.contains("exceeds maximum archive size"), "got: {err}");
        assert_eq!(reader.position(), 5);
    }

    let inflated = read_bounded_archive_bytes(
        Cursor::new(b"".as_slice()),
        Some(1024 * 1024),
        MAX_ZIP_TOTAL_BYTES,
        path,
    )
    .expect("empty reader with large known_len succeeds");
    assert!(inflated.is_empty());
    assert!(inflated.capacity() <= 64 * 1024);

    let max_ok = read_bounded_archive_bytes(Cursor::new(b"ok".as_slice()), None, u64::MAX, path)
        .expect("u64::MAX limit must not overflow");
    assert_eq!(max_ok, b"ok");

    let sb =
        std::env::temp_dir().join(format!("rune-overlay-archive-cap-{}", std::process::id()));
    std::fs::remove_dir_all(&sb).ok();
    std::fs::create_dir_all(&sb).expect("create sandbox");

    let zip_path = sb.join("valid.zip");
    let zip = build_test_zip(&[("acme.exe", b"hello-zip")]);
    std::fs::write(&zip_path, &zip).expect("write valid zip");
    let out_dir = sb.join("out");
    extract_archive(&zip_path, &out_dir).expect("extract valid zip");
    assert_eq!(std::fs::read(out_dir.join("acme.exe")).unwrap(), b"hello-zip");

    let short_path = sb.join("short.zip");
    std::fs::write(&short_path, b"PK").expect("write short archive");
    let short_err = extract_archive(&short_path, &sb.join("short-out")).unwrap_err();
    assert!(short_err.contains("ZIP archive too small"), "got: {short_err}");

    let huge_path = sb.join("huge.zip");
    let huge_ready = {
        let huge = std::fs::File::create(&huge_path).expect("create oversized archive");
        huge.set_len(MAX_ZIP_TOTAL_BYTES + 1).is_ok()
    };
    if huge_ready {
        let huge_out = sb.join("huge-out");
        let huge_err = extract_archive(&huge_path, &huge_out).unwrap_err();
        assert!(
            huge_err.contains("exceeds maximum archive size"),
            "got: {huge_err}"
        );
        assert!(!huge_out.exists());
    }

    std::fs::remove_dir_all(&sb).ok();
}

fn locate_test_zip_headers(zip: &[u8], index: usize) -> (usize, usize) {
    let eocd = zip.len() - 22;
    let mut pos = u32::from_le_bytes(zip[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
    for i in 0..=index {
        let name_len = u16::from_le_bytes(zip[pos + 28..pos + 30].try_into().unwrap()) as usize;
        let extra_len = u16::from_le_bytes(zip[pos + 30..pos + 32].try_into().unwrap()) as usize;
        let comment_len = u16::from_le_bytes(zip[pos + 32..pos + 34].try_into().unwrap()) as usize;
        if i == index {
            let lfh = u32::from_le_bytes(zip[pos + 42..pos + 46].try_into().unwrap()) as usize;
            return (pos, lfh);
        }
        pos += 46 + name_len + extra_len + comment_len;
    }
    unreachable!("entry index out of range");
}

#[test]
fn zip_preflight_validates_names_collisions_lfh_and_caps_before_creating_dest() {
    let sb = std::env::temp_dir().join(format!("rune-zip-preflight-{}", std::process::id()));
    std::fs::remove_dir_all(&sb).ok();
    std::fs::create_dir_all(&sb).unwrap();
    let mut case_id = 0usize;
    let mut assert_rejected_clean = |zip: &[u8], needle: &str, label: &str| {
        case_id += 1;
        let dest = sb.join(format!("reject-{case_id}"));
        let err = extract_zip_bytes(zip, &dest).unwrap_err();
        assert!(
            err.contains(needle),
            "{label}: expected {needle:?} in {err:?}"
        );
        assert!(
            !dest.exists(),
            "{label}: destination directory must not be created on preflight failure"
        );
    };

    for bad_name in [
        "CON .txt",
        "nul   .cfg",
        "CONIN$",
        "conout$.log",
        "COM0",
        "lpt0.txt",
        "COM\u{00b9}",
        "LPT\u{00b2}",
        "com\u{00b3}.bin",
        "del\x7f.txt",
        "ctrl\u{0085}.txt",
    ] {
        let zip = build_test_zip(&[("first.txt", b"ok"), (bad_name, b"bad")]);
        assert_rejected_clean(&zip, "unsafe archive path", bad_name);
    }

    let ok_names = sb.join("ok-names");
    let valid_zip = build_test_zip(&[
        ("COM10.txt", b"ten"),
        ("console.txt", b"con"),
        ("sub/item.txt", b"nested"),
        ("sub/", b""),
    ]);
    extract_zip_bytes(&valid_zip, &ok_names).unwrap();
    assert_eq!(std::fs::read(ok_names.join("sub/item.txt")).unwrap(), b"nested");

    // 1-to-1 simple uppercase leaves `ß` (U+00DF) distinct from `ss` and `İ` (U+0130) distinct
    // from `i\u{0307}` (matching NTFS `$UpCase`). On case-/normalization-insensitive macOS APFS
    // they can still collide on disk after preflight passes, so accept only the post-preflight
    // overwrite refusal there.
    for (dir_name, first, second, label) in [
        ("sharp-s", "\u{00df}.txt", "ss.txt", "sharp s"),
        ("dotted-i", "\u{0130}.txt", "i\u{0307}.txt", "dotted I"),
    ] {
        let pair_dir = sb.join(dir_name);
        match extract_zip_bytes(&build_test_zip(&[(first, b"1"), (second, b"2")]), &pair_dir) {
            Ok(()) => {}
            Err(err) if cfg!(target_os = "macos") && err.contains("refusing to overwrite") => {
                assert!(
                    pair_dir.is_dir(),
                    "{label}: expected preflight to create destination before overwrite refusal"
                );
            }
            Err(err) => panic!("expected simple-uppercase distinctness for {label}, got: {err}"),
        }
    }

    assert_rejected_clean(
        &build_test_zip(&[
            ("first.txt", b"ok"),
            ("Caf\u{00e9}.txt", b"1"),
            ("CAF\u{00c9}.txt", b"2"),
        ]),
        "duplicate",
        "unicode case-fold duplicate file",
    );
    assert_rejected_clean(
        &build_test_zip(&[("sub/", b""), ("SUB/", b"")]),
        "duplicate",
        "case-fold duplicate dir",
    );
    assert_rejected_clean(
        &build_test_zip(&[("first.txt", b"ok"), ("pkg", b"f"), ("PKG/a.txt", b"n")]),
        "collides",
        "file before nested file",
    );
    assert_rejected_clean(
        &build_test_zip(&[("first.txt", b"ok"), ("pkg/a.txt", b"n"), ("PKG", b"f")]),
        "collides",
        "nested file before file",
    );
    assert_rejected_clean(
        &build_test_zip(&[("first.txt", b"ok"), ("pkg", b"f"), ("PKG/", b"")]),
        "collides",
        "file before dir",
    );
    assert_rejected_clean(
        &build_test_zip(&[("first.txt", b"ok"), ("pkg/", b""), ("PKG", b"f")]),
        "collides",
        "dir before file",
    );

    let base = build_test_zip(&[("first.txt", b"ok"), ("second.txt", b"short")]);
    let (cd1, lfh1) = locate_test_zip_headers(&base, 1);

    let mut lfh_enc = base.clone();
    lfh_enc[lfh1 + 6] |= 0x01;
    assert_rejected_clean(&lfh_enc, "encrypted", "lfh encrypted flag");

    let mut lfh_method = base.clone();
    lfh_method[lfh1 + 8] ^= 8;
    assert_rejected_clean(&lfh_method, "compression method mismatch", "lfh method");

    let mut lfh_name = base.clone();
    lfh_name[lfh1 + 30] = b'x';
    assert_rejected_clean(&lfh_name, "filename mismatch", "lfh filename");

    let mut lfh_oob = base.clone();
    lfh_oob[cd1 + 42..cd1 + 46].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_rejected_clean(&lfh_oob, "corrupt ZIP local file header", "lfh offset overflow");

    let mut lfh_extra = base.clone();
    lfh_extra[lfh1 + 28..lfh1 + 30].copy_from_slice(&u16::MAX.to_le_bytes());
    assert_rejected_clean(&lfh_extra, "ZIP local header offset overflow", "lfh extra overflow");

    let compressible = [b'a'; 200];
    let mut big_entry = build_test_zip(&[("first.txt", b"ok"), ("big.bin", &compressible)]);
    let (big_cd, _) = locate_test_zip_headers(&big_entry, 1);
    big_entry[big_cd + 24..big_cd + 28].copy_from_slice(&((1u32 << 30) + 1).to_le_bytes());
    assert_rejected_clean(&big_entry, "maximum entry size", "entry byte cap");

    let mut big_total = build_test_zip(&[
        ("a.bin", &compressible),
        ("b.bin", &compressible),
        ("c.bin", &compressible),
    ]);
    for idx in 0..3 {
        let (cd, _) = locate_test_zip_headers(&big_total, idx);
        big_total[cd + 24..cd + 28].copy_from_slice(&(1u32 << 30).to_le_bytes());
    }
    assert_rejected_clean(&big_total, "maximum total extracted size", "total byte cap");

    let mut bad_crc = base.clone();
    bad_crc[cd1 + 16] ^= 0xFF;
    assert_rejected_clean(&bad_crc, "CRC-32", "late entry CRC-32 mismatch");

    let mut bad_deflate = build_test_zip(&[("first.txt", b"ok"), ("second.bin", &compressible)]);
    let (_, lfh_d1) = locate_test_zip_headers(&bad_deflate, 1);
    bad_deflate[lfh_d1 + 30 + "second.bin".len()] = 0x06; // reserved invalid DEFLATE BTYPE=11
    assert_rejected_clean(&bad_deflate, "inflating", "late entry corrupt deflate stream");

    assert_rejected_clean(
        &build_test_zip(&[("first.txt", b"ok"), ("dir/", b"payload")]),
        "non-zero uncompressed size",
        "directory entry with payload",
    );

    let mut bad_dir_crc = build_test_zip(&[("first.txt", b"ok"), ("dir/", b"")]);
    let (dir_cd, _) = locate_test_zip_headers(&bad_dir_crc, 1);
    bad_dir_crc[dir_cd + 16] ^= 0xFF;
    assert_rejected_clean(&bad_dir_crc, "CRC-32", "directory entry CRC-32 mismatch");

    let mut trailing_dir = build_test_zip(&[("first.txt", b"ok"), ("dir/", &[0x03, 0x00, 0xFF])]);
    let (td_cd, td_lfh) = locate_test_zip_headers(&trailing_dir, 1);
    trailing_dir[td_lfh + 8..td_lfh + 10].copy_from_slice(&8u16.to_le_bytes());
    trailing_dir[td_lfh + 14..td_lfh + 18].copy_from_slice(&0u32.to_le_bytes());
    trailing_dir[td_lfh + 22..td_lfh + 26].copy_from_slice(&0u32.to_le_bytes());
    trailing_dir[td_cd + 10..td_cd + 12].copy_from_slice(&8u16.to_le_bytes());
    trailing_dir[td_cd + 16..td_cd + 20].copy_from_slice(&0u32.to_le_bytes());
    trailing_dir[td_cd + 24..td_cd + 28].copy_from_slice(&0u32.to_le_bytes());
    assert_rejected_clean(
        &trailing_dir,
        "trailing compressed bytes",
        "directory entry with trailing deflate byte",
    );

    let mut empty_deflate_dir = build_test_zip(&[("dir/", &[0x03, 0x00])]);
    let (ed_cd, ed_lfh) = locate_test_zip_headers(&empty_deflate_dir, 0);
    empty_deflate_dir[ed_lfh + 8..ed_lfh + 10].copy_from_slice(&8u16.to_le_bytes());
    empty_deflate_dir[ed_lfh + 14..ed_lfh + 18].copy_from_slice(&0u32.to_le_bytes());
    empty_deflate_dir[ed_lfh + 22..ed_lfh + 26].copy_from_slice(&0u32.to_le_bytes());
    empty_deflate_dir[ed_cd + 10..ed_cd + 12].copy_from_slice(&8u16.to_le_bytes());
    empty_deflate_dir[ed_cd + 16..ed_cd + 20].copy_from_slice(&0u32.to_le_bytes());
    empty_deflate_dir[ed_cd + 24..ed_cd + 28].copy_from_slice(&0u32.to_le_bytes());
    let ed_out = sb.join("empty-deflate-dir");
    extract_zip_bytes(&empty_deflate_dir, &ed_out).unwrap();
    assert!(ed_out.join("dir").is_dir());

    std::fs::remove_dir_all(&sb).ok();
}

#[test]
fn zip_rejects_overlong_and_overdeep_paths() {
    let sb = std::env::temp_dir().join(format!("rune-zip-bounds-{}", std::process::id()));
    std::fs::remove_dir_all(&sb).ok();

    let over_depth = vec!["a"; 65].join("/");
    let deep_zip = build_test_zip(&[(&over_depth, b"x")]);
    let err = extract_zip_bytes(&deep_zip, &sb.join("deep")).expect_err("over-deep zip path");
    assert!(err.contains("max depth"), "unexpected error: {err}");

    let over_len = "a".repeat(4_097);
    let long_zip = build_test_zip(&[(&over_len, b"x")]);
    let err = extract_zip_bytes(&long_zip, &sb.join("long")).expect_err("over-long zip path");
    assert!(err.contains("4096 bytes"), "unexpected error: {err}");

    std::fs::remove_dir_all(&sb).ok();
}
