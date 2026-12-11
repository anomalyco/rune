use std::cell::RefCell;
use std::rc::Rc;

use super::guard::ScopedHandle;
use super::{
    HeifError, MAX_COMPATIBLE_BRANDS, checked_handle_dims, checked_plane_len,
    checked_rgba_bytes_with, copy_strided_rgb_to_rgba, copy_strided_rgba, is_heif,
    rgba_with_limits,
};
use crate::{ImageError, ImageLimits, MAX_SIDE};

fn ftyp_box(major: &[u8; 4], compatible: &[[u8; 4]]) -> Vec<u8> {
    let size = (16 + compatible.len() * 4) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(b"ftyp");
    out.extend_from_slice(major);
    out.extend_from_slice(&0u32.to_be_bytes());
    for brand in compatible {
        out.extend_from_slice(brand);
    }
    out
}

fn wide_ftyp_box(major: &[u8; 4], compatible: &[[u8; 4]]) -> Vec<u8> {
    let size = (24 + compatible.len() * 4) as u64;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(b"ftyp");
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(major);
    out.extend_from_slice(&0u32.to_be_bytes());
    for brand in compatible {
        out.extend_from_slice(brand);
    }
    out
}

#[test]
fn ftyp_sniffing_recognizes_heif_brands_and_excludes_avif_and_mp4() {
    for major in [
        b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs", b"mif1", b"msf1",
    ] {
        let bytes = ftyp_box(major, &[*b"mif1", *major]);
        assert!(is_heif(&bytes), "expected major brand {:?} to match HEIF", major);
        assert!(
            !crate::avif::is_avif(&bytes),
            "HEIF brand {:?} must not collide with AVIF sniffer",
            major
        );
    }

    // Compatible brand match when major brand is generic ISO-BMFF.
    let compat_heic = ftyp_box(b"iso8", &[*b"mif1", *b"heic"]);
    assert!(is_heif(&compat_heic));
    assert!(!crate::avif::is_avif(&compat_heic));

    // Wide 64-bit ftyp box (size == 1) and EOF-sized ftyp box (size == 0).
    let wide = wide_ftyp_box(b"heic", &[*b"mif1"]);
    assert!(is_heif(&wide));
    let mut eof_box = Vec::new();
    eof_box.extend_from_slice(&0u32.to_be_bytes());
    eof_box.extend_from_slice(b"ftyp");
    eof_box.extend_from_slice(b"heic");
    eof_box.extend_from_slice(&0u32.to_be_bytes());
    eof_box.extend_from_slice(b"mif1");
    assert!(is_heif(&eof_box));

    // AVIF containers (including those with mif1/msf1) MUST NOT match HEIF.
    for avif_bytes in [
        ftyp_box(b"avif", &[*b"avif", *b"mif1", *b"miaf"]),
        ftyp_box(b"avis", &[*b"avis", *b"msf1", *b"avif"]),
        ftyp_box(b"mif1", &[*b"mif1", *b"avif", *b"miaf"]),
        ftyp_box(b"msf1", &[*b"msf1", *b"avis"]),
        ftyp_box(b"heic", &[*b"avif"]),
    ] {
        assert!(!is_heif(&avif_bytes), "AVIF container must be excluded from HEIF");
        assert!(crate::avif::is_avif(&avif_bytes));
    }

    // Non-HEIF ISO-BMFF and other raster formats MUST be excluded.
    for other in [
        ftyp_box(b"mp42", &[*b"isom", *b"mp42"]),
        ftyp_box(b"isom", &[*b"isom", *b"iso2", *b"avc1"]),
        ftyp_box(b"M4A ", &[*b"M4A ", *b"isom"]),
        ftyp_box(b"qt  ", &[*b"qt  "]),
        ftyp_box(b"jxl ", &[*b"jxl "]),
        b"\x89PNG\r\n\x1a\n".to_vec(),
        vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10],
        Vec::new(),
    ] {
        assert!(!is_heif(&other), "non-HEIF input must be excluded");
    }
}

#[test]
fn ftyp_sniffing_rejects_truncated_malformed_and_out_of_bounds_boxes() {
    // Shorter than minimum 16-byte ftyp box.
    assert!(!is_heif(b"\x00\x00\x00\x0cftypheic"));
    assert!(!is_heif(b"\x00\x00\x00\x10ftyphei"));

    // Declared 32-bit box size exceeds available bytes (truncated ftyp).
    let mut trunc32 = ftyp_box(b"heic", &[*b"mif1", *b"heic"]);
    trunc32.truncate(20);
    assert!(!is_heif(&trunc32), "truncated 32-bit ftyp box must be rejected");

    // Malformed 32-bit size smaller than 16.
    let mut small_size = ftyp_box(b"heic", &[]);
    small_size[3] = 12;
    assert!(!is_heif(&small_size));

    // Truncated 64-bit wide ftyp box and invalid wide size (< 24).
    let mut trunc64 = wide_ftyp_box(b"heic", &[*b"mif1"]);
    trunc64.truncate(24);
    assert!(!is_heif(&trunc64), "truncated wide ftyp box must be rejected");
    let mut bad_wide = wide_ftyp_box(b"heic", &[]);
    bad_wide[15] = 20;
    assert!(!is_heif(&bad_wide), "wide ftyp size < 24 must be rejected");
    let trunc_wide_hdr = b"\x00\x00\x00\x01ftyp\x00\x00\x00\x00\x00\x00\x00\x18";
    assert!(!is_heif(trunc_wide_hdr));

    // Trailing partial compatible brand (not a multiple of 4 bytes).
    let mut partial_compat = Vec::new();
    partial_compat.extend_from_slice(&18u32.to_be_bytes());
    partial_compat.extend_from_slice(b"ftyp");
    partial_compat.extend_from_slice(b"heic");
    partial_compat.extend_from_slice(&0u32.to_be_bytes());
    partial_compat.extend_from_slice(b"mi");
    assert!(!is_heif(&partial_compat), "non-4-byte-aligned compatible brands must be rejected");

    // Brand sitting past the ftyp box boundary (inside a trailing box) must not be sniffed.
    let mut past_ftyp = ftyp_box(b"mp42", &[*b"isom"]);
    past_ftyp.extend_from_slice(b"heic");
    assert!(!is_heif(&past_ftyp), "bytes after ftyp end must not be sniffed");

    // Oversized ftyp boxes beyond the compatible-brand ceiling must be rejected even with a HEIF
    // major brand so scanning stays O(1) bounded and trailing AVIF brands cannot be hidden.
    let mut too_many = vec![*b"isom"; MAX_COMPATIBLE_BRANDS];
    too_many.push(*b"heic");
    assert!(
        !is_heif(&ftyp_box(b"mp42", &too_many)),
        "oversized ftyp box past MAX_COMPATIBLE_BRANDS must be rejected"
    );
    let mut too_many_avif = vec![*b"isom"; MAX_COMPATIBLE_BRANDS];
    too_many_avif.push(*b"avif");
    assert!(
        !is_heif(&ftyp_box(b"mif1", &too_many_avif)),
        "oversized ftyp box with HEIF major brand must be rejected"
    );
}

#[test]
fn ftyp_sniffing_excludes_avif_brands_past_entry_32_across_full_box() {
    for avif_brand in [*b"avif", *b"avis"] {
        // AVIF brand at index 32 (past the old 32-entry cap) with HEIF major brand.
        let mut compat_at_32 = vec![*b"isom"; 32];
        compat_at_32.push(avif_brand);
        assert!(
            !is_heif(&ftyp_box(b"mif1", &compat_at_32)),
            "AVIF brand {avif_brand:?} at index 32 must exclude mif1 container from HEIF"
        );
        assert!(
            !is_heif(&ftyp_box(b"heic", &compat_at_32)),
            "AVIF brand {avif_brand:?} at index 32 must exclude heic container from HEIF"
        );

        // AVIF brand at the last allowed compatible-brand slot (MAX_COMPATIBLE_BRANDS - 1).
        let mut compat_at_end = vec![*b"isom"; MAX_COMPATIBLE_BRANDS - 1];
        compat_at_end[0] = *b"heic";
        compat_at_end.push(avif_brand);
        assert!(
            !is_heif(&ftyp_box(b"iso8", &compat_at_end)),
            "AVIF brand {avif_brand:?} at final compatible slot must exclude container from HEIF"
        );
    }

    // Pure HEIF compatible brand past entry 32 (within MAX_COMPATIBLE_BRANDS) still matches.
    let mut heic_at_40 = vec![*b"isom"; 40];
    heic_at_40.push(*b"heic");
    assert!(
        is_heif(&ftyp_box(b"iso8", &heic_at_40)),
        "HEIF compatible brand within ftyp box ceiling should match"
    );

    let mut heic_at_end = vec![*b"isom"; MAX_COMPATIBLE_BRANDS - 1];
    heic_at_end.push(*b"heic");
    assert!(
        is_heif(&ftyp_box(b"iso8", &heic_at_end)),
        "HEIF compatible brand at final allowed slot should match"
    );
}

#[test]
fn dimension_and_byte_budget_checks_enforce_limits_before_allocation() {
    let default_limits = ImageLimits::new();

    // Standard 4032x3024 phone photo fits default 8192 / 64 MP / 256 MiB ceiling.
    assert_eq!(
        checked_rgba_bytes_with(4032, 3024, default_limits),
        Ok((4032, 3024, 4032 * 3024 * 4))
    );
    assert_eq!(
        checked_rgba_bytes_with(MAX_SIDE, MAX_SIDE, default_limits),
        Ok((MAX_SIDE, MAX_SIDE, (MAX_SIDE as usize) * (MAX_SIDE as usize) * 4))
    );

    // Zero or signed negative dimensions fail as InvalidInput.
    assert!(matches!(
        checked_rgba_bytes_with(0, 16, default_limits),
        Err(HeifError::InvalidInput(_))
    ));
    assert!(matches!(
        checked_rgba_bytes_with(16, 0, default_limits),
        Err(HeifError::InvalidInput(_))
    ));
    assert!(matches!(
        checked_handle_dims(-1, 16, default_limits),
        Err(HeifError::InvalidInput(_))
    ));
    assert!(matches!(
        checked_handle_dims(16, i32::MIN, default_limits),
        Err(HeifError::InvalidInput(_))
    ));

    // Over max_side, over max_pixels, over max_alloc, and u32::MAX overflow all fail OverBudget.
    assert_eq!(
        checked_rgba_bytes_with(MAX_SIDE + 1, 1, default_limits),
        Err(HeifError::OverBudget { width: MAX_SIDE + 1, height: 1 })
    );
    assert_eq!(
        checked_rgba_bytes_with(u32::MAX, u32::MAX, default_limits),
        Err(HeifError::OverBudget { width: u32::MAX, height: u32::MAX })
    );

    let tight_side = ImageLimits::new().with_max_side(1024);
    assert_eq!(
        checked_handle_dims(4032, 3024, tight_side),
        Err(HeifError::OverBudget { width: 4032, height: 3024 })
    );

    let tight_pixels = ImageLimits::new().with_max_pixels(100);
    assert_eq!(
        checked_rgba_bytes_with(10, 10, tight_pixels),
        Ok((10, 10, 400))
    );
    assert_eq!(
        checked_rgba_bytes_with(11, 10, tight_pixels),
        Err(HeifError::OverBudget { width: 11, height: 10 })
    );

    let tight_alloc = ImageLimits::new().with_max_alloc(399);
    assert_eq!(
        checked_rgba_bytes_with(10, 10, tight_alloc),
        Err(HeifError::OverBudget { width: 10, height: 10 })
    );

    // Scaled source budget promotion allows a 12000x3000 panorama when caller opts in.
    let scaled = ImageLimits::new()
        .with_max_side(1024)
        .with_max_source_side(12_000)
        .with_max_source_pixels(40_000_000)
        .with_max_source_alloc(200 * 1024 * 1024);
    assert_eq!(
        checked_rgba_bytes_with(12_000, 3_000, scaled),
        Err(HeifError::OverBudget { width: 12_000, height: 3_000 })
    );
    assert_eq!(
        checked_rgba_bytes_with(12_000, 3_000, scaled.for_source_decode()),
        Ok((12_000, 3_000, 12_000 * 3_000 * 4))
    );
}

#[test]
fn strided_plane_copies_strip_padding_expand_rgb_and_unpremultiply_alpha() {
    let limits = ImageLimits::new();

    // 2x2 RGBA with 12-byte stride (4 bytes padding per row); last row has no trailing padding.
    let strided_rgba = [
        10, 20, 30, 255, 40, 50, 60, 128, 0xaa, 0xbb, 0xcc, 0xdd, // row 0 + pad
        70, 80, 90, 64, 100, 110, 120, 0, // row 1 (exact 8 bytes)
    ];
    let copied = copy_strided_rgba(&strided_rgba, 2, 2, 12, false, limits).unwrap();
    assert_eq!(
        copied,
        vec![
            10, 20, 30, 255, 40, 50, 60, 128,
            70, 80, 90, 64, 100, 110, 120, 0,
        ]
    );

    // Premultiplied alpha unpremultiplies cleanly and zeros RGB when alpha == 0.
    let premul = [
        64, 32, 0, 128, // ~128, 64, 0 straight
        99, 88, 77, 0, // zero alpha -> zero RGB
        200, 150, 100, 255, // opaque -> unchanged
        255, 255, 255, 128, // out-of-range premul clamps to 255
    ];
    let straight = copy_strided_rgba(&premul, 2, 2, 8, true, limits).unwrap();
    assert_eq!(&straight[0..4], &[128, 64, 0, 128]);
    assert_eq!(&straight[4..8], &[0, 0, 0, 0]);
    assert_eq!(&straight[8..12], &[200, 150, 100, 255]);
    assert_eq!(&straight[12..16], &[255, 255, 255, 128]);

    // 2x2 RGB with 8-byte stride (2 bytes padding per row) expands to opaque RGBA8.
    let strided_rgb = [
        1, 2, 3, 4, 5, 6, 0xee, 0xff, // row 0 + pad
        7, 8, 9, 10, 11, 12, // row 1 (exact 6 bytes)
    ];
    let expanded = copy_strided_rgb_to_rgba(&strided_rgb, 2, 2, 8, limits).unwrap();
    assert_eq!(
        expanded,
        vec![
            1, 2, 3, 255, 4, 5, 6, 255,
            7, 8, 9, 255, 10, 11, 12, 255,
        ]
    );

    // Stride smaller than row width, truncated plane, and over-budget copy all fail cleanly.
    assert!(matches!(
        checked_plane_len(4, 2, 15, 4),
        Err(HeifError::InvalidInput(_))
    ));
    assert!(matches!(
        copy_strided_rgba(&[0u8; 10], 2, 2, 8, false, limits),
        Err(HeifError::InvalidInput(_))
    ));
    assert!(matches!(
        copy_strided_rgb_to_rgba(&[0u8; 10], 2, 2, 6, limits),
        Err(HeifError::InvalidInput(_))
    ));
    let tiny = ImageLimits::new().with_max_side(1);
    assert_eq!(
        copy_strided_rgba(&strided_rgba, 2, 2, 12, false, tiny),
        Err(HeifError::OverBudget { width: 2, height: 2 })
    );
}

#[test]
fn raii_scoped_handle_releases_in_lifo_order_on_exit_error_and_panic() {
    let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));

    // Normal scope exit releases in reverse acquisition order: image -> handle -> context.
    {
        let l1 = Rc::clone(&log);
        let ctx = ScopedHandle::new("ctx", move |h| l1.borrow_mut().push(h));
        let l2 = Rc::clone(&log);
        let handle = ScopedHandle::new("handle", move |h| l2.borrow_mut().push(h));
        let l3 = Rc::clone(&log);
        let image = ScopedHandle::new("image", move |h| l3.borrow_mut().push(h));
        assert_eq!(*ctx.get(), "ctx");
        assert_eq!(*handle.get(), "handle");
        assert_eq!(*image.get(), "image");
    }
    assert_eq!(*log.borrow(), vec!["image", "handle", "ctx"]);

    // Early error return releases every acquired guard in LIFO order.
    log.borrow_mut().clear();
    let early_err = || -> Result<(), &'static str> {
        let l1 = Rc::clone(&log);
        let _ctx = ScopedHandle::new("ctx", move |h| l1.borrow_mut().push(h));
        let l2 = Rc::clone(&log);
        let _handle = ScopedHandle::new("handle", move |h| l2.borrow_mut().push(h));
        Err("over budget before decode")
    };
    assert_eq!(early_err(), Err("over budget before decode"));
    assert_eq!(*log.borrow(), vec!["handle", "ctx"]);

    // Panic unwind still releases every live guard exactly once in LIFO order.
    let panic_log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));
    let pl = std::sync::Arc::clone(&panic_log);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let l1 = std::sync::Arc::clone(&pl);
        let _ctx = ScopedHandle::new("ctx", move |h| l1.lock().unwrap().push(h));
        let l2 = std::sync::Arc::clone(&pl);
        let _handle = ScopedHandle::new("handle", move |h| l2.lock().unwrap().push(h));
        let l3 = std::sync::Arc::clone(&pl);
        let _image = ScopedHandle::new("image", move |h| l3.lock().unwrap().push(h));
        panic!("simulated decode panic");
    }));
    assert!(caught.is_err());
    assert_eq!(*panic_log.lock().unwrap(), vec!["image", "handle", "ctx"]);
}

#[test]
fn heif_error_display_and_conversion_to_image_error() {
    let disabled: ImageError = HeifError::FeatureDisabled.into();
    assert!(disabled.0.contains("`heif`"), "unexpected error: {disabled}");

    let unavail: ImageError = HeifError::CodecUnavailable("libheif.so.1 missing".into()).into();
    assert!(unavail.0.contains("unavailable"), "unexpected error: {unavail}");

    let budget: ImageError = HeifError::OverBudget { width: 9000, height: 6000 }.into();
    assert!(budget.0.contains("9000×6000"), "unexpected error: {budget}");
}

#[cfg(not(feature = "heif"))]
#[test]
fn heif_feature_disabled_returns_structured_error_and_routes_through_decode() {
    let heic = ftyp_box(b"heic", &[*b"mif1", *b"heic"]);
    assert_eq!(rgba_with_limits(&heic, ImageLimits::new()), Err(HeifError::FeatureDisabled));

    let err = crate::decode(&heic).err().expect("HEIC must fail when heif feature is off");
    assert!(err.0.contains("`heif`"), "unexpected decode error: {err}");
}

#[cfg(all(feature = "heif", any(unix, windows)))]
#[test]
fn missing_runtime_library_returns_codec_unavailable_and_prechecks_run_first() {
    #[cfg(unix)]
    let missing = super::abi::try_load_from_names(&[c"lib__rune_nonexistent_heif_6277__.so.99"]);
    #[cfg(windows)]
    let missing = super::abi::try_load_from_names(&["__rune_nonexistent_heif_6277__.dll"]);
    assert!(
        matches!(missing, Err(HeifError::CodecUnavailable(_))),
        "missing system library must yield CodecUnavailable"
    );

    // Pre-checks fail cleanly even without libheif installed.
    assert!(matches!(
        rgba_with_limits(&[], ImageLimits::new()),
        Err(HeifError::InvalidInput(_))
    ));
    let zero_budget = ImageLimits::new().with_max_pixels(0);
    let heic = ftyp_box(b"heic", &[*b"mif1"]);
    assert_eq!(
        rgba_with_limits(&heic, zero_budget),
        Err(HeifError::OverBudget { width: 0, height: 0 })
    );
}

#[cfg(all(feature = "heif", not(any(unix, windows))))]
#[test]
fn unsupported_target_returns_codec_unavailable() {
    let heic = ftyp_box(b"heic", &[*b"mif1"]);
    assert!(matches!(
        rgba_with_limits(&heic, ImageLimits::new()),
        Err(HeifError::CodecUnavailable(_))
    ));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn manifest_declares_opt_in_heif_feature_outside_default() {
    let image_manifest =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
            .expect("read crates/rune-image/Cargo.toml");
    let rune_manifest =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../rune/Cargo.toml"))
            .expect("read crates/rune/Cargo.toml");

    let parse = |manifest: &str, name: &str| -> Option<Vec<String>> {
        manifest.lines().find_map(|line| {
            let entries = line
                .trim_end()
                .strip_prefix(name)?
                .strip_prefix(" = [")?
                .strip_suffix(']')?;
            Some(
                entries
                    .split(',')
                    .map(|e| e.trim().trim_matches('"').to_owned())
                    .filter(|e| !e.is_empty())
                    .collect(),
            )
        })
    };

    let image_default = parse(&image_manifest, "default").expect("rune-image default features");
    assert!(!image_default.iter().any(|f| f == "heif"), "heif must be opt-in");
    assert_eq!(
        parse(&image_manifest, "heif").expect("rune-image heif feature"),
        vec!["dep:libc"]
    );

    let rune_default = parse(&rune_manifest, "default").expect("rune default features");
    assert!(!rune_default.iter().any(|f| f == "heif"), "heif must be opt-in in rune");
    assert_eq!(
        parse(&rune_manifest, "heif").expect("rune heif feature"),
        vec!["rune-image/heif"]
    );
}