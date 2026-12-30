#![forbid(unsafe_code)]

use super::*;

fn fake_image(page: usize, pages: u32) -> Image {
    Image::for_test(page, pages)
}

#[test]
fn rlp2_codec_roundtrips_and_rejects_malformed_inputs() {
    let img = fake_image(4096, 10_000);
    let runs = vec![(0, 12), (40, 8), (500, 128)];
    let encoded = encode(&runs, &img);
    assert_eq!(decode(&encoded, &img), Some(runs.clone()));

    // Bad magic.
    let mut bad_magic = encoded.clone();
    bad_magic[0] ^= 0xff;
    assert_eq!(decode(&bad_magic, &img), None);

    // Mismatched build stamp.
    let mut bad_stamp = encoded.clone();
    bad_stamp[4] ^= 0x01;
    assert_eq!(decode(&bad_stamp, &img), None);

    // Mismatched image size.
    let mut bad_size = encoded.clone();
    bad_size[8] ^= 0x01;
    assert_eq!(decode(&bad_size, &img), None);

    // Zero run count.
    let zero_count = encode(&[], &img);
    assert_eq!(decode(&zero_count, &img), None);

    // Truncated payload and trailing garbage.
    assert_eq!(decode(&encoded[..encoded.len() - 1], &img), None);
    let mut extra = encoded.clone();
    extra.push(0);
    assert_eq!(decode(&extra, &img), None);

    // Overflowing run (first + len wraps u32).
    let overflow = encode(&[(u32::MAX - 2, 10)], &img);
    assert_eq!(decode(&overflow, &img), None);

    // Out-of-bounds run past image.pages.
    let oob = encode(&[(9_995, 10)], &img);
    assert_eq!(decode(&oob, &img), None);

    // Zero-length run rejected.
    let zero_len = encode(&[(10, 0)], &img);
    assert_eq!(decode(&zero_len, &img), None);

    // Declared count exceeding max_list_pages rejected even if length header lied.
    let mut huge_count = Vec::from([0u8; 16]);
    huge_count[0..4].copy_from_slice(&MAGIC.to_le_bytes());
    huge_count[4..8].copy_from_slice(&img.stamp().to_le_bytes());
    huge_count[8..12].copy_from_slice(&img.size().to_le_bytes());
    huge_count[12..16].copy_from_slice(&(img.max_list_pages() + 1).to_le_bytes());
    assert_eq!(decode(&huge_count, &img), None);

    // Oversized total pages inside valid count gets capped to max_list_pages (24 MiB).
    let max_p = img.max_list_pages();
    let big = fake_image(4096, max_p * 2);
    let oversized = encode(&[(0, max_p), (max_p + 10, 500)], &big);
    let decoded = decode(&oversized, &big).expect("capped decode succeeds");
    let total: u64 = decoded.iter().map(|&(_, l)| u64::from(l)).sum();
    assert_eq!(total, u64::from(max_p));
}

#[test]
fn run_list_algebra_join_cap_strip_and_diff() {
    assert_eq!(
        join(vec![(10, 2), (0, 3), (3, 4), (11, 5)], 0),
        vec![(0, 7), (10, 6)]
    );
    assert_eq!(
        join(vec![(0, 2), (4, 3), (10, 1)], 2),
        vec![(0, 7), (10, 1)]
    );

    // `cap_runs` keeps longest dense runs first and re-sorts by address.
    let capped = cap_runs(vec![(0, 2), (10, 20), (50, 1), (100, 10)], 25);
    assert_eq!(capped, vec![(10, 20), (100, 5)]);

    // `strip_isolated_samples` drops 1-page sampled probe hits while keeping multi-page clusters.
    let mut runs = vec![(5, 1), (10, 3), (20, 1), (30, 1)];
    let mut sampled = vec![5, 10, 30, 5];
    strip_isolated_samples(&mut runs, &mut sampled);
    assert_eq!(runs, vec![(10, 3), (20, 1)]);

    // Symmetric difference counts pages present in exactly one run list.
    assert_eq!(diff_pages(&[(0, 10)], &[(0, 10)]), 0);
    assert_eq!(diff_pages(&[(0, 10)], &[(5, 10)]), 10);
    assert_eq!(diff_pages(&[(0, 4), (10, 4)], &[(2, 2), (10, 2)]), 4);

    let mut pushed = Runs::new();
    for p in [4, 5, 6, 10, 11] {
        push_page(&mut pushed, p);
    }
    assert_eq!(pushed, vec![(4, 3), (10, 2)]);
}

#[test]
fn warmed_capture_only_skips_probe_and_prefetch_but_still_snapshots_frame_one() {
    let img = fake_image(4096, 8192);
    let mut state = State::Init {
        mode: Mode::WarmedCaptureOnly,
        listed: None,
    };
    let effects = step(
        &mut state,
        Event::Started,
        &img,
        |_| vec![(0, 512)],
        |_| (16, 2),
        true,
        true,
    );
    assert_eq!(
        effects,
        vec![
            Effect::Mark("image.pages.update_warmed"),
            Effect::LowerPriority,
            Effect::WaitFirstFrame,
        ],
        "WarmedCaptureOnly must emit zero Probe and zero Prefetch effects"
    );
    assert!(matches!(state, State::WaitingFirstFrame { .. }));

    let effects = step(
        &mut state,
        Event::FirstFrame { presented: true },
        &img,
        |_| Vec::new(),
        |_| (16, 2),
        true,
        true,
    );
    assert_eq!(effects, vec![Effect::Capture]);

    let effects = step(
        &mut state,
        Event::Captured {
            used: Some(vec![(0, 64), (128, 32)]),
        },
        &img,
        |_| Vec::new(),
        |_| (16, 2),
        true,
        true,
    );
    assert_eq!(
        effects,
        vec![
            Effect::Write {
                runs: vec![(0, 64), (128, 32)],
            },
            Effect::Mark("image.pages.listed"),
        ]
    );
    assert_eq!(state, State::Done);
}

#[test]
fn generalized_macos_bundle_local_dylib_matching() {
    let exe = Path::new("/Applications/MyApp.app/Contents/MacOS/my-app");
    let contents = enclosing_app_contents(exe).expect("finds .app/Contents");
    assert_eq!(contents, Path::new("/Applications/MyApp.app/Contents"));
    assert_eq!(
        enclosing_app_contents(Path::new("/usr/local/bin/my-app")),
        None
    );

    let roots = vec![
        PathBuf::from("/Applications/MyApp.app/Contents/MacOS"),
        contents,
    ];
    assert!(is_bundle_local_dylib(
        "/Applications/MyApp.app/Contents/Frameworks/libcustom_engine.dylib",
        &roots
    ));
    assert!(is_bundle_local_dylib(
        "/Applications/MyApp.app/Contents/MacOS/liblayer_base.dylib",
        &roots
    ));
    assert!(!is_bundle_local_dylib("/usr/lib/libSystem.B.dylib", &roots));
    assert!(!is_bundle_local_dylib(
        "/Applications/MyApp.app/Contents/Resources/data.bin",
        &roots
    ));
    assert!(!is_bundle_local_dylib(
        "/Applications/MyApp.appExtra/Contents/Frameworks/libevil.dylib",
        &roots
    ));

    // Non-ASCII UTF-8 paths crossing multi-byte codepoint boundaries must never panic.
    let utf8_exe = Path::new("/Applications/日本語アプリ.app/Contents/MacOS/café");
    let utf8_contents = enclosing_app_contents(utf8_exe).expect("finds non-ASCII .app/Contents");
    assert_eq!(
        utf8_contents,
        Path::new("/Applications/日本語アプリ.app/Contents")
    );
    assert_eq!(
        enclosing_app_contents(Path::new("/Applications/aé.x/Contents/MacOS/bin")),
        None
    );
    let utf8_roots = vec![utf8_contents];
    assert!(is_bundle_local_dylib(
        "/Applications/日本語アプリ.app/Contents/Frameworks/libé.DYLIB",
        &utf8_roots
    ));
    assert!(!is_bundle_local_dylib(
        "/Applications/日本語アプリ.app/Contents/Frameworks/éééé",
        &utf8_roots
    ));
    assert!(!is_bundle_local_dylib("/tmp/aé.x", &utf8_roots));
}

#[test]
fn zero_page_and_synthetic_images_fail_closed_safely() {
    let zero_page = fake_image(0, 16);
    assert_eq!(zero_page.max_list_pages(), 0);
    let encoded = encode(&[(0, 4)], &zero_page);
    assert_eq!(decode(&encoded, &zero_page), None);

    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    {
        assert_eq!(held_pages(&zero_page), None);
        let synthetic = fake_image(4096, 16);
        assert_eq!(
            held_pages(&synthetic),
            None,
            "synthetic test Image has no live OS base and must never dereference memory"
        );
    }
}

#[test]
fn pe_header_parser_validates_mz_pe_optional_header_and_checked_offsets() {
    const PAGE: usize = 4096;
    const RO: u32 = 0x4000_0000;
    const RW: u32 = 0x4000_0000 | 0x8000_0000;
    const DISCARDABLE: u32 = 0x4000_0000 | 0x0200_0000;

    let build = |pe_off: usize,
                 stamp: u32,
                 optional_size: u16,
                 image_size: u32,
                 sections: &[(&[u8; 8], u32, u32, u32)]| {
        let mut buf = vec![0u8; PAGE];
        buf[0..2].copy_from_slice(b"MZ");
        buf[0x3c..0x40].copy_from_slice(&(pe_off as u32).to_le_bytes());
        buf[pe_off..pe_off + 4].copy_from_slice(b"PE\0\0");
        buf[pe_off + 6..pe_off + 8].copy_from_slice(&(sections.len() as u16).to_le_bytes());
        buf[pe_off + 8..pe_off + 12].copy_from_slice(&stamp.to_le_bytes());
        buf[pe_off + 20..pe_off + 22].copy_from_slice(&optional_size.to_le_bytes());
        let opt = pe_off + 24;
        if usize::from(optional_size) >= 60 {
            buf[opt + 56..opt + 60].copy_from_slice(&image_size.to_le_bytes());
        }
        let table = opt + usize::from(optional_size);
        for (i, &(name, vsize, rva, flags)) in sections.iter().enumerate() {
            let at = table + i * 40;
            buf[at..at + 8].copy_from_slice(name);
            buf[at + 8..at + 12].copy_from_slice(&vsize.to_le_bytes());
            buf[at + 12..at + 16].copy_from_slice(&rva.to_le_bytes());
            buf[at + 36..at + 40].copy_from_slice(&flags.to_le_bytes());
        }
        buf
    };

    let valid = build(
        0x80,
        0xdead_beef,
        240,
        64 * PAGE as u32,
        &[
            (b".text\0\0\0", 10 * PAGE as u32, PAGE as u32, RO),
            (b".rdata\0\0", 5 * PAGE as u32 + 12, 16 * PAGE as u32, RO),
            (b".rdata\0\0", PAGE as u32, 24 * PAGE as u32, RW),
            (b".text\0\0\0", PAGE as u32, 26 * PAGE as u32, DISCARDABLE),
            (b".data\0\0\0", PAGE as u32, 28 * PAGE as u32, RO),
            (b".text\0\0\0", 10 * PAGE as u32, 60 * PAGE as u32, RO),
        ],
    );
    assert_eq!(
        parse_pe_header_for_test(&valid),
        Some((0xdead_beef, 64 * PAGE as u32, 64, vec![(1, 10), (16, 6)]))
    );

    // Missing DOS "MZ" magic.
    let mut no_mz = valid.clone();
    no_mz[0] = b'X';
    assert_eq!(parse_pe_header_for_test(&no_mz), None);

    // Missing "PE\0\0" signature.
    let mut no_pe = valid.clone();
    no_pe[0x80] = b'X';
    assert_eq!(parse_pe_header_for_test(&no_pe), None);

    // Truncated optional header (< 60 bytes, cannot contain SizeOfImage at +56..+60).
    let short_opt = build(0x80, 1, 56, 16 * PAGE as u32, &[]);
    assert_eq!(parse_pe_header_for_test(&short_opt), None);

    // Wrapping e_lfanew (`pe + 24 + 60` wraps on 32-bit usize without checked math).
    let mut wrap_pe = vec![0u8; PAGE];
    wrap_pe[0..2].copy_from_slice(b"MZ");
    wrap_pe[0x3c..0x40].copy_from_slice(&(u32::MAX - 40).to_le_bytes());
    assert_eq!(parse_pe_header_for_test(&wrap_pe), None);

    // Overflowing section table (`table + count * 40`).
    let mut wrap_table = valid;
    wrap_table[0x86..0x88].copy_from_slice(&u16::MAX.to_le_bytes());
    wrap_table[0x94..0x96].copy_from_slice(&u16::MAX.to_le_bytes());
    assert_eq!(parse_pe_header_for_test(&wrap_table), None);

    // Wrapping section virtual size (`rva % PAGE + vsize` overflows u32).
    let wrap_sec = build(
        0x80,
        1,
        240,
        16 * PAGE as u32,
        &[(b".text\0\0\0", u32::MAX, PAGE as u32 + 16, RO)],
    );
    assert_eq!(
        parse_pe_header_for_test(&wrap_sec),
        Some((1, 16 * PAGE as u32, 16, Vec::new()))
    );
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
#[test]
fn live_os_image_and_held_pages_on_current_test_binary() {
    let img = current_image().expect("current_image() should inspect the running test binary");
    assert!(img.page().is_power_of_two() && img.page() >= 4096);
    assert!(img.pages() > 0);
    assert!(!img.sections().is_empty());
    assert!(img.size() > 0);

    // Every reported section must lie inside [0, img.pages()).
    for &(first, len) in img.sections() {
        assert!(len > 0);
        assert!(first.checked_add(len).is_some_and(|end| end <= img.pages()));
    }

    if let Some(runs) = held_pages(&img) {
        assert!(
            !runs.is_empty(),
            "running binary should have resident pages"
        );
        for &(first, len) in &runs {
            assert!(len > 0);
            assert!(first.checked_add(len).is_some_and(|end| end <= img.pages()));
        }
    }
}

#[test]
fn linux_adapter_uses_sys_gettid_syscall_not_glibc_2_30_wrapper() {
    let src = include_str!("../../../../rune-host/src/platform/image_pages/linux.rs");
    assert!(
        !src.contains("libc::gettid"),
        "linux image_pages adapter must not call libc::gettid (requires glibc 2.30+)"
    );
    assert!(
        src.contains("libc::syscall(libc::SYS_gettid)"),
        "linux image_pages adapter should query the calling thread's TID via SYS_gettid"
    );
}
