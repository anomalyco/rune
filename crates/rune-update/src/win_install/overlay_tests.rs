//! Cross-OS unit tests for Authenticode-safe `RNWINSETUP_V1` PE overlays, PE32/PE32+ security
//! directory parsing, SHA-256 tamper rejection, and strict ZIP path-traversal refusal.

#![forbid(unsafe_code)]

use std::io::Cursor;
use std::path::PathBuf;

use super::{
    OVERLAY_FOOTER_SIZE, OVERLAY_MAGIC, SetupMeta, append_overlay, build_test_zip,
    extract_overlay_payload, extract_zip_bytes, parse_pe_layout_reader, read_overlay_from_bytes,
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
}