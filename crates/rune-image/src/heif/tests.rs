use std::cell::RefCell;
use std::rc::Rc;

use super::guard::ScopedHandle;
use crate::header::bmff::{
    MAX_ASSOCIATIONS, MAX_BOX_DEPTH, MAX_BOXES, MAX_PROPERTIES,
    heif_parse_at_depth_for_test as parse_at_depth_for_test,
    heif_parse_with_limits as parse_with_limits,
};
use super::{
    HeifError, MAX_COMPATIBLE_BRANDS, checked_handle_dims, checked_plane_len,
    checked_rgba_bytes_with, copy_rgb_rows_to_rgba, copy_rgba_rows, heif_available, heif_release,
    is_heif, rgba_with_limits,
};
use crate::{
    ImageError, ImageLimits, MAX_SIDE, RasterFormat, RasterInfo, probe_raster,
    probe_raster_with_format,
};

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
            !crate::header::bmff::is_avif(&bytes),
            "HEIF brand {:?} must not collide with AVIF sniffer",
            major
        );
    }

    // Compatible brand match when major brand is generic ISO-BMFF.
    let compat_heic = ftyp_box(b"iso8", &[*b"mif1", *b"heic"]);
    assert!(is_heif(&compat_heic));
    assert!(!crate::header::bmff::is_avif(&compat_heic));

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
        assert!(crate::header::bmff::is_avif(&avif_bytes));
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

    // 2x2 RGBA with 12-byte stride (4 bytes padding per row); each row is sliced individually.
    let strided_rgba = [
        10, 20, 30, 255, 40, 50, 60, 128, 0xaa, 0xbb, 0xcc, 0xdd, // row 0 + pad
        70, 80, 90, 64, 100, 110, 120, 0, // row 1 (exact 8 bytes)
    ];
    let copied =
        copy_rgba_rows(2, 2, false, limits, |row| &strided_rgba[row * 12..row * 12 + 8]).unwrap();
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
    let straight = copy_rgba_rows(2, 2, true, limits, |row| &premul[row * 8..row * 8 + 8]).unwrap();
    assert_eq!(&straight[0..4], &[128, 64, 0, 128]);
    assert_eq!(&straight[4..8], &[0, 0, 0, 0]);
    assert_eq!(&straight[8..12], &[200, 150, 100, 255]);
    assert_eq!(&straight[12..16], &[255, 255, 255, 128]);

    // 2x2 RGB with 8-byte stride (2 bytes padding per row) expands to opaque RGBA8.
    let strided_rgb = [
        1, 2, 3, 4, 5, 6, 0xee, 0xff, // row 0 + pad
        7, 8, 9, 10, 11, 12, // row 1 (exact 6 bytes)
    ];
    let expanded =
        copy_rgb_rows_to_rgba(2, 2, limits, |row| &strided_rgb[row * 8..row * 8 + 6]).unwrap();
    assert_eq!(
        expanded,
        vec![
            1, 2, 3, 255, 4, 5, 6, 255,
            7, 8, 9, 255, 10, 11, 12, 255,
        ]
    );

    // Invalid stride, isize::MAX span overflow, truncated rows, and over-budget copy fail cleanly.
    assert!(matches!(checked_plane_len(4, 2, 15, 4), Err(HeifError::InvalidInput(_))));
    assert!(matches!(
        checked_plane_len(1, 2, isize::MAX as usize, 4),
        Err(HeifError::InvalidInput(_))
    ));
    assert!(matches!(
        checked_plane_len(1, 1, (isize::MAX as usize) + 1, 4),
        Err(HeifError::InvalidInput(_))
    ));
    assert!(matches!(
        copy_rgba_rows(2, 2, false, limits, |_| &[0u8; 7]),
        Err(HeifError::InvalidInput(_))
    ));
    assert!(matches!(
        copy_rgb_rows_to_rgba(2, 2, limits, |_| &[0u8; 5]),
        Err(HeifError::InvalidInput(_))
    ));
    let tiny = ImageLimits::new().with_max_side(1);
    assert_eq!(
        copy_rgba_rows(2, 2, false, tiny, |_| &[]),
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
        vec!["runtime", "dep:libc"]
    );

    let rune_default = parse(&rune_manifest, "default").expect("rune default features");
    assert!(!rune_default.iter().any(|f| f == "heif"), "heif must be opt-in in rune");
    assert_eq!(
        parse(&rune_manifest, "heif").expect("rune heif feature"),
        vec!["rune-image?/heif"]
    );
}

fn bmff_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

fn bmff_wide_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + body.len());
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(&((16 + body.len()) as u64).to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn full_box(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut full = Vec::with_capacity(4 + body.len());
    full.push(version);
    full.push((flags >> 16) as u8);
    full.push((flags >> 8) as u8);
    full.push(flags as u8);
    full.extend_from_slice(body);
    bmff_box(kind, &full)
}

fn ispe_box(w: u32, h: u32) -> Vec<u8> {
    let mut body = Vec::with_capacity(8);
    body.extend_from_slice(&w.to_be_bytes());
    body.extend_from_slice(&h.to_be_bytes());
    full_box(b"ispe", 0, 0, &body)
}

/// Builds a minimal valid HEIC container with `pitm = 1`, primary `ispe(w, h)`, and optional
/// extra properties (`irot`, `imir`, `clap`, etc.) associated with the primary item in order.
fn build_heic(w: u32, h: u32, extra_props: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let ftyp = ftyp_box(b"heic", &[*b"mif1", *b"heic"]);
    let pitm = full_box(b"pitm", 0, 0, &1u16.to_be_bytes());
    let mut ipco_body = ispe_box(w, h);
    let mut assoc = vec![1u8]; // prop 1 = ispe
    for (i, &(kind, payload)) in extra_props.iter().enumerate() {
        ipco_body.extend_from_slice(&bmff_box(kind, payload));
        assoc.push(0x80 | ((i + 2) as u8));
    }
    let ipco = bmff_box(b"ipco", &ipco_body);
    let mut ipma_body = Vec::new();
    ipma_body.extend_from_slice(&1u32.to_be_bytes());
    ipma_body.extend_from_slice(&1u16.to_be_bytes());
    ipma_body.push(assoc.len() as u8);
    ipma_body.extend_from_slice(&assoc);
    let ipma = full_box(b"ipma", 0, 0, &ipma_body);
    let iprp = bmff_box(b"iprp", &[ipco, ipma].concat());
    let meta = full_box(b"meta", 0, 0, &[pitm, iprp].concat());
    let mdat = bmff_box(b"mdat", &[0u8; 16]);
    [ftyp, meta, mdat].concat()
}

#[test]
fn probe_raster_recognizes_heif_meta_ispe_grid_v1_and_meta_after_mdat() {
    let heic = build_heic(4032, 3024, &[]);
    let expected = RasterInfo { encoded_size: [4032, 3024], upright_size: Some([4032, 3024]) };
    assert_eq!(probe_raster(&heic, ImageLimits::new()), Ok(expected));
    assert_eq!(
        probe_raster_with_format(&heic, ImageLimits::new()),
        Ok((expected, RasterFormat::Heif))
    );

    // iPhone-style `grid` container: primary item 49 (4032x3024 + irot 3), 48 tiles (512x512),
    // thumbnail item 50 (320x240 + clap), and gain-map item 51 (2016x1512).
    let ftyp = ftyp_box(b"heic", &[*b"mif1", *b"heic"]);
    let pitm = full_box(b"pitm", 0, 0, &49u16.to_be_bytes());
    let mut ipco_body = Vec::new();
    ipco_body.extend_from_slice(&ispe_box(512, 512)); // prop 1: tile ispe
    ipco_body.extend_from_slice(&ispe_box(4032, 3024)); // prop 2: grid primary ispe
    ipco_body.extend_from_slice(&bmff_box(b"irot", &[3])); // prop 3: 270 CCW (90 CW)
    ipco_body.extend_from_slice(&ispe_box(320, 240)); // prop 4: thumbnail ispe
    let valid_clap = clap_payload([300, 1, 220, 1, 0, 1, 0, 1]);
    ipco_body.extend_from_slice(&bmff_box(b"clap", &valid_clap)); // prop 5: thumbnail clap only
    ipco_body.extend_from_slice(&ispe_box(2016, 1512)); // prop 6: gainmap ispe
    let ipco = bmff_box(b"ipco", &ipco_body);

    let mut ipma_body = Vec::new();
    ipma_body.extend_from_slice(&51u32.to_be_bytes());
    for tile_id in 1u16..=48 {
        ipma_body.extend_from_slice(&tile_id.to_be_bytes());
        ipma_body.push(1);
        ipma_body.push(1); // prop 1 (512x512)
    }
    // Primary grid item 49 gets prop 2 (4032x3024) + prop 3 (irot 3).
    ipma_body.extend_from_slice(&49u16.to_be_bytes());
    ipma_body.push(2);
    ipma_body.push(2);
    ipma_body.push(0x80 | 3);
    // Thumbnail item 50 gets prop 4 (320x240) + prop 5 (clap) — must not clear primary upright_size.
    ipma_body.extend_from_slice(&50u16.to_be_bytes());
    ipma_body.push(2);
    ipma_body.push(4);
    ipma_body.push(0x80 | 5);
    // Gainmap item 51 gets prop 6 (2016x1512).
    ipma_body.extend_from_slice(&51u16.to_be_bytes());
    ipma_body.push(1);
    ipma_body.push(6);
    let ipma = full_box(b"ipma", 0, 0, &ipma_body);
    let iprp = bmff_box(b"iprp", &[ipco, ipma].concat());
    let meta = full_box(b"meta", 0, 0, &[pitm, iprp].concat());
    // Place mdat before meta to confirm top-level box order independence.
    let grid_heic = [ftyp.clone(), bmff_box(b"mdat", &[0u8; 32]), meta].concat();
    assert_eq!(
        probe_raster_with_format(&grid_heic, ImageLimits::new()),
        Ok((
            RasterInfo { encoded_size: [4032, 3024], upright_size: Some([3024, 4032]) },
            RasterFormat::Heif,
        ))
    );

    // pitm v1 (32-bit ID) + ipma v1 flags=1 (15-bit property index) + multiple ipma + wide iprp.
    let primary_id = 0x0001_0042u32;
    let pitm_v1 = full_box(b"pitm", 1, 0, &primary_id.to_be_bytes());
    let ipco_v1 = bmff_box(b"ipco", &[ispe_box(12_000, 3_000), bmff_box(b"irot", &[1])].concat());
    let mut ipma1 = Vec::new();
    ipma1.extend_from_slice(&1u32.to_be_bytes());
    ipma1.extend_from_slice(&primary_id.to_be_bytes());
    ipma1.push(1);
    ipma1.extend_from_slice(&1u16.to_be_bytes()); // prop 1 = ispe
    let mut ipma2 = Vec::new();
    ipma2.extend_from_slice(&1u32.to_be_bytes());
    ipma2.extend_from_slice(&primary_id.to_be_bytes());
    ipma2.push(1);
    ipma2.extend_from_slice(&(0x8000u16 | 2).to_be_bytes()); // prop 2 = irot 1
    let iprp_wide = bmff_wide_box(
        b"iprp",
        &[ipco_v1, full_box(b"ipma", 1, 1, &ipma1), full_box(b"ipma", 1, 1, &ipma2)].concat(),
    );
    let pano = [ftyp, full_box(b"meta", 0, 0, &[pitm_v1, iprp_wide].concat())].concat();

    // Default 8192 ceiling rejects 12000x3000; raised source limits accept and compute upright_size.
    assert!(probe_raster(&pano, ImageLimits::new()).is_err());
    let pano_limits = ImageLimits::new()
        .with_max_side(1024)
        .with_max_source_side(12_000)
        .with_max_source_pixels(40_000_000);
    assert_eq!(
        probe_raster_with_format(&pano, pano_limits),
        Ok((
            RasterInfo { encoded_size: [12_000, 3_000], upright_size: Some([3_000, 12_000]) },
            RasterFormat::Heif,
        ))
    );
}

#[test]
fn heif_orientation_irot_imir_and_clap_compute_upright_size() {
    // irot angles 0..=3 (with reserved upper bits set): 1 and 3 swap axes; 0 and 2 preserve.
    for (angle, expected) in [
        (0u8, [640, 480]),
        (1u8, [480, 640]),
        (2u8, [640, 480]),
        (3u8, [480, 640]),
    ] {
        let heic = build_heic(640, 480, &[(b"irot", &[0xfc | angle])]);
        assert_eq!(
            probe_raster(&heic, ImageLimits::new()),
            Ok(RasterInfo { encoded_size: [640, 480], upright_size: Some(expected) }),
            "irot angle={angle}"
        );
    }

    // imir axes 0 and 1 never swap width and height.
    for axis in [0u8, 1u8] {
        let heic = build_heic(640, 480, &[(b"imir", &[0xfe | axis])]);
        assert_eq!(
            probe_raster(&heic, ImageLimits::new()),
            Ok(RasterInfo { encoded_size: [640, 480], upright_size: Some([640, 480]) }),
            "imir axis={axis}"
        );
    }

    // Composed irot(1) + imir(1) swaps axes; irot(1) + irot(1) (= 180 deg) preserves axes.
    let rot_mirror = build_heic(640, 480, &[(b"irot", &[1]), (b"imir", &[1])]);
    assert_eq!(
        probe_raster(&rot_mirror, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [640, 480], upright_size: Some([480, 640]) })
    );
    let rot_180 = build_heic(640, 480, &[(b"irot", &[1]), (b"irot", &[1])]);
    assert_eq!(
        probe_raster(&rot_180, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [640, 480], upright_size: Some([640, 480]) })
    );

    // Primary item with `clap` clean-aperture crop reports upright_size: None while preserving encoded_size.
    let valid_clap = clap_payload([600, 1, 440, 1, 0, 1, 0, 1]);
    let cropped = build_heic(640, 480, &[(b"clap", &valid_clap), (b"irot", &[1])]);
    assert_eq!(
        probe_raster_with_format(&cropped, ImageLimits::new()),
        Ok((
            RasterInfo { encoded_size: [640, 480], upright_size: None },
            RasterFormat::Heif,
        ))
    );
}

#[test]
fn heif_header_enforces_limits_on_primary_and_larger_associated_ispe() {
    let default_limits = ImageLimits::new();

    // Primary over default max_side.
    let oversized = build_heic(MAX_SIDE + 1, 64, &[]);
    assert_eq!(
        parse_with_limits(&oversized, default_limits),
        Err(HeifError::OverBudget { width: MAX_SIDE + 1, height: 64 })
    );
    assert!(probe_raster(&oversized, default_limits).is_err());

    // Tight caller pixel/side/alloc limits reject cleanly with OverBudget.
    let photo = build_heic(4032, 3024, &[]);
    assert_eq!(
        parse_with_limits(&photo, ImageLimits::new().with_max_side(1024)),
        Err(HeifError::OverBudget { width: 4032, height: 3024 })
    );
    assert_eq!(
        parse_with_limits(&photo, ImageLimits::new().with_max_pixels(1_000_000)),
        Err(HeifError::OverBudget { width: 4032, height: 3024 })
    );
    assert_eq!(
        parse_with_limits(&photo, ImageLimits::new().with_max_alloc(1_000_000)),
        Err(HeifError::OverBudget { width: 4032, height: 3024 })
    );

    // Hostile container: tiny primary ispe(64, 64) + oversized secondary/tile ispe(16384, 16384).
    let ftyp = ftyp_box(b"heic", &[*b"mif1", *b"heic"]);
    let pitm = full_box(b"pitm", 0, 0, &1u16.to_be_bytes());
    let ipco = bmff_box(b"ipco", &[ispe_box(64, 64), ispe_box(16_384, 16_384)].concat());
    let mut ipma_body = Vec::new();
    ipma_body.extend_from_slice(&2u32.to_be_bytes());
    ipma_body.extend_from_slice(&1u16.to_be_bytes());
    ipma_body.push(1);
    ipma_body.push(1); // primary item 1 -> 64x64
    ipma_body.extend_from_slice(&2u16.to_be_bytes());
    ipma_body.push(1);
    ipma_body.push(2); // item 2 -> 16384x16384
    let iprp = bmff_box(b"iprp", &[ipco, full_box(b"ipma", 0, 0, &ipma_body)].concat());
    let hostile_tile = [ftyp, full_box(b"meta", 0, 0, &[pitm, iprp].concat())].concat();
    assert_eq!(
        parse_with_limits(&hostile_tile, default_limits),
        Err(HeifError::OverBudget { width: 16_384, height: 16_384 })
    );
    assert!(probe_raster(&hostile_tile, default_limits).is_err());
}

#[test]
fn heif_header_rejects_malformed_truncated_and_hostile_budget_inputs() {
    let limits = ImageLimits::new();
    let ftyp = ftyp_box(b"heic", &[*b"mif1", *b"heic"]);
    let pitm = full_box(b"pitm", 0, 0, &1u16.to_be_bytes());

    // Zero dimensions, missing meta/pitm/ispe, duplicate meta, malformed irot/imir.
    for bad in [
        ftyp.clone(),
        build_heic(0, 100, &[]),
        build_heic(100, 0, &[]),
        [ftyp.clone(), full_box(b"meta", 0, 0, &[])].concat(),
        [ftyp.clone(), full_box(b"meta", 1, 0, &pitm)].concat(),
        [ftyp.clone(), full_box(b"meta", 0, 0, &pitm)].concat(),
        [ftyp.clone(), full_box(b"meta", 0, 0, &pitm), full_box(b"meta", 0, 0, &pitm)].concat(),
        build_heic(64, 64, &[(b"irot", &[])]),
        build_heic(64, 64, &[(b"irot", &[0, 1])]),
        build_heic(64, 64, &[(b"imir", &[])]),
    ] {
        assert!(
            matches!(parse_with_limits(&bad, limits), Err(HeifError::InvalidInput(_))),
            "malformed HEIF container must fail with InvalidInput"
        );
    }

    // Every strict prefix of a valid HEIC must never panic.
    let valid = build_heic(320, 240, &[(b"irot", &[1])]);
    assert_eq!(parse_with_limits(&valid, limits), Ok((320, 240)));
    for cut in 0..valid.len() {
        let res = parse_with_limits(&valid[..cut], limits);
        if cut < 32 {
            assert!(res.is_err(), "prefix of length {cut} cannot contain valid HEIF header");
        }
    }

    // Hostile box sizes (2..=7 and wide < 16) and depth cap.
    for bad_size in 2u32..=7 {
        let mut bad = ftyp.clone();
        bad.extend_from_slice(&bad_size.to_be_bytes());
        bad.extend_from_slice(b"meta");
        bad.extend_from_slice(&[0u8; 16]);
        assert!(matches!(parse_with_limits(&bad, limits), Err(HeifError::InvalidInput(_))));
    }
    let mut bad_wide = ftyp.clone();
    bad_wide.extend_from_slice(&1u32.to_be_bytes());
    bad_wide.extend_from_slice(b"meta");
    bad_wide.extend_from_slice(&12u64.to_be_bytes());
    bad_wide.extend_from_slice(&[0u8; 16]);
    assert!(matches!(parse_with_limits(&bad_wide, limits), Err(HeifError::InvalidInput(_))));

    assert!(matches!(
        parse_at_depth_for_test(&valid, MAX_BOX_DEPTH),
        Err(HeifError::InvalidInput(_))
    ));
    let mut nested_iprp = bmff_box(b"iprp", &[]);
    for _ in 0..64 {
        nested_iprp = bmff_box(b"iprp", &nested_iprp);
    }
    let deep = [ftyp.clone(), full_box(b"meta", 0, 0, &[pitm.clone(), nested_iprp].concat())].concat();
    assert!(matches!(parse_with_limits(&deep, limits), Err(HeifError::InvalidInput(_))));

    // Exceeding MAX_BOXES, MAX_PROPERTIES, MAX_ASSOCIATIONS, and inflated u32::MAX entry_count.
    let mut many_boxes = ftyp.clone();
    for _ in 0..=MAX_BOXES {
        many_boxes.extend_from_slice(&bmff_box(b"free", &[]));
    }
    many_boxes.extend_from_slice(&full_box(b"meta", 0, 0, &pitm));
    assert!(matches!(parse_with_limits(&many_boxes, limits), Err(HeifError::InvalidInput(_))));

    let mut many_props = Vec::with_capacity((MAX_PROPERTIES + 1) * 8);
    for _ in 0..=MAX_PROPERTIES {
        many_props.extend_from_slice(&bmff_box(b"free", &[]));
    }
    let over_props = [
        ftyp.clone(),
        full_box(b"meta", 0, 0, &[pitm.clone(), bmff_box(b"iprp", &bmff_box(b"ipco", &many_props))].concat()),
    ]
    .concat();
    assert!(matches!(parse_with_limits(&over_props, limits), Err(HeifError::InvalidInput(_))));

    let mut many_assocs = Vec::new();
    many_assocs.extend_from_slice(&((MAX_ASSOCIATIONS + 1) as u32).to_be_bytes());
    for i in 0..=MAX_ASSOCIATIONS {
        many_assocs.extend_from_slice(&(i as u16).to_be_bytes());
        many_assocs.push(0);
    }
    let over_assocs = [
        ftyp.clone(),
        full_box(
            b"meta",
            0,
            0,
            &[pitm.clone(), bmff_box(b"iprp", &full_box(b"ipma", 0, 0, &many_assocs))].concat(),
        ),
    ]
    .concat();
    assert!(matches!(parse_with_limits(&over_assocs, limits), Err(HeifError::InvalidInput(_))));

    let inflated = [
        ftyp,
        full_box(
            b"meta",
            0,
            0,
            &[pitm, bmff_box(b"iprp", &full_box(b"ipma", 0, 0, &u32::MAX.to_be_bytes()))].concat(),
        ),
    ]
    .concat();
    assert!(matches!(parse_with_limits(&inflated, limits), Err(HeifError::InvalidInput(_))));
}

#[test]
fn web_header_check_continues_rejecting_valid_heif_for_chrome_parity() {
    let valid_heic = build_heic(320, 240, &[(b"irot", &[1])]);
    assert!(probe_raster_with_format(&valid_heic, ImageLimits::new()).is_ok());

    let err = crate::header::check(&valid_heic)
        .expect_err("web header::check must reject HEIF/HEIC for Chrome parity");
    assert!(err.0.contains("Chrome"), "expected Chrome parity error, got: {err}");

    let err_limits = crate::header::check_with_limits(&valid_heic, ImageLimits::new())
        .expect_err("web header::check_with_limits must reject HEIF/HEIC");
    assert!(err_limits.0.contains("Chrome"), "expected Chrome parity error, got: {err_limits}");
}

#[cfg(not(all(feature = "heif", any(unix, windows))))]
#[test]
fn heif_available_and_release_return_false_without_heif_runtime() {
    assert!(!heif_available());
    assert!(!heif_release());
}

#[cfg(all(feature = "heif", any(unix, windows)))]
#[test]
fn pre_dlopen_budget_and_header_validation_reject_before_loading_libheif() {
    // Oversized HEIC fails OverBudget in pure Rust before dlopen even if libheif is absent.
    let huge = build_heic(MAX_SIDE + 1, 64, &[]);
    assert_eq!(
        rgba_with_limits(&huge, ImageLimits::new()),
        Err(HeifError::OverBudget { width: MAX_SIDE + 1, height: 64 })
    );
    let tight = build_heic(4032, 3024, &[]);
    assert_eq!(
        rgba_with_limits(&tight, ImageLimits::new().with_max_side(1024)),
        Err(HeifError::OverBudget { width: 4032, height: 3024 })
    );

    // Malformed HEIC (missing meta / zero ispe) fails InvalidInput before dlopen.
    let no_meta = ftyp_box(b"heic", &[*b"mif1"]);
    assert!(matches!(
        rgba_with_limits(&no_meta, ImageLimits::new()),
        Err(HeifError::InvalidInput(_))
    ));
    let zero_dim = build_heic(0, 64, &[]);
    assert!(matches!(
        rgba_with_limits(&zero_dim, ImageLimits::new()),
        Err(HeifError::InvalidInput(_))
    ));
}

#[cfg(all(feature = "heif", any(unix, windows)))]
#[test]
fn heif_available_and_release_lifecycle() {
    let _lifecycle_guard = super::abi::test_lifecycle_lock();
    let first = heif_available();
    if let Ok(guard) = super::abi::load() {
        // Non-blocking release must return false while a decode/probe holds a read lock.
        assert!(!heif_release(), "heif_release must return false while a read lock is held");
        drop(guard);
        assert!(heif_release(), "heif_release must unload once no read guard is held");
        assert!(!heif_release(), "second heif_release must return false when already unloaded");
        // Cached capability result stays stable and must not re-dlopen libheif.
        assert_eq!(heif_available(), first);
        assert!(!heif_release(), "cached heif_available must not reload libheif");
        // Subsequent decode/load reloads cleanly after release.
        assert!(super::abi::load().is_ok(), "abi::load must reload cleanly after heif_release");
        assert!(heif_release());
    } else {
        assert!(!first);
        assert!(!heif_release());
        assert!(!heif_available());
        assert!(!heif_release());
    }
}

fn clap_payload(fields: [u32; 8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, v) in fields.into_iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

#[test]
fn heif_header_rejects_out_of_range_ipma_indices_bad_clap_and_unsupported_ipma_flags() {
    let limits = ImageLimits::new();
    let ftyp = ftyp_box(b"heic", &[*b"mif1", *b"heic"]);
    let pitm = full_box(b"pitm", 0, 0, &1u16.to_be_bytes());
    let ipco = bmff_box(b"ipco", &ispe_box(320, 240));

    // 1. Out-of-range ipma property indices: index 0 and index > properties.len() (both 7-bit & 15-bit).
    let make_ipma_case = |flags: u32, assocs: &[u16]| -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&1u32.to_be_bytes());
        body.extend_from_slice(&1u16.to_be_bytes());
        body.push(assocs.len() as u8);
        for &idx in assocs {
            if (flags & 1) != 0 {
                body.extend_from_slice(&idx.to_be_bytes());
            } else {
                body.push(idx as u8);
            }
        }
        let iprp = bmff_box(b"iprp", &[ipco.clone(), full_box(b"ipma", 0, flags, &body)].concat());
        [ftyp.clone(), full_box(b"meta", 0, 0, &[pitm.clone(), iprp].concat())].concat()
    };
    for bad in [
        make_ipma_case(0, &[1, 0]),      // 7-bit prop_index == 0
        make_ipma_case(0, &[1, 2]),      // 7-bit prop_index > properties.len()
        make_ipma_case(1, &[1, 0]),      // 15-bit prop_index == 0
        make_ipma_case(1, &[1, 99]),     // 15-bit prop_index > properties.len()
        make_ipma_case(2, &[1]),         // unsupported ipma flags = 2
        make_ipma_case(3, &[1]),         // unsupported ipma flags = 3
        make_ipma_case(0x00ff_fffe, &[1]),
    ] {
        assert!(
            matches!(parse_with_limits(&bad, limits), Err(HeifError::InvalidInput(_))),
            "malformed ipma index or flags must fail with InvalidInput"
        );
        assert!(probe_raster(&bad, limits).is_err());
    }

    // 2. Malformed clap payloads: wrong lengths (!= 32) and zero denominators in any of 4 slots.
    let bad_claps: Vec<Vec<u8>> = vec![
        Vec::new(),
        vec![0u8; 31],
        vec![0u8; 33],
        clap_payload([300, 0, 200, 1, 0, 1, 0, 1]).to_vec(),
        clap_payload([300, 1, 200, 0, 0, 1, 0, 1]).to_vec(),
        clap_payload([300, 1, 200, 1, 0, 0, 0, 1]).to_vec(),
        clap_payload([300, 1, 200, 1, 0, 1, 0, 0]).to_vec(),
    ];
    for payload in &bad_claps {
        let heic = build_heic(320, 240, &[(b"clap", payload)]);
        assert!(
            matches!(parse_with_limits(&heic, limits), Err(HeifError::InvalidInput(_))),
            "malformed clap payload (len={}) must fail with InvalidInput",
            payload.len()
        );
        assert!(probe_raster(&heic, limits).is_err());
    }
}
