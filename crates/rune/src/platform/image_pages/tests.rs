#![forbid(unsafe_code)]

use super::*;

fn fake_image(page: usize, pages: u32) -> Image {
    Image {
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        base: os::ImageBase::from_ptr(std::ptr::null()),
        page,
        stamp: 0x1234_5678,
        size: pages.saturating_mul(page as u32),
        pages,
        #[cfg(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        exec: vec![(0, pages)],
        #[cfg(target_os = "macos")]
        text: vec![(0, pages)],
        sections: vec![(0, pages)],
        #[cfg(target_os = "macos")]
        extra_layers: Vec::new(),
    }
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
    huge_count[4..8].copy_from_slice(&img.stamp.to_le_bytes());
    huge_count[8..12].copy_from_slice(&img.size.to_le_bytes());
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

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
#[test]
fn live_os_image_and_held_pages_on_current_test_binary() {
    let img = os::image().expect("os::image() should inspect the running test binary");
    assert!(img.page.is_power_of_two() && img.page >= 4096);
    assert!(img.pages > 0);
    assert!(!img.sections.is_empty());
    assert!(img.size > 0);

    // Every reported section must lie inside [0, img.pages).
    for &(first, len) in &img.sections {
        assert!(len > 0);
        assert!(first.checked_add(len).is_some_and(|end| end <= img.pages));
    }

    if let Some(runs) = os::held(&img) {
        assert!(
            !runs.is_empty(),
            "running binary should have resident pages"
        );
        for &(first, len) in &runs {
            assert!(len > 0);
            assert!(first.checked_add(len).is_some_and(|end| end <= img.pages));
        }
    }
}
