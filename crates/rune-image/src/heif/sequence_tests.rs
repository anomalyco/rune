//! Tests for animated HEIF/HEIC sequence preflight, capability reporting, and decoding.

use crate::header::heif_seq::{
    MAX_HEIF_SEQ_DURATION_SECS, MAX_HEIF_SEQ_FRAMES, is_heif_sequence, parse_with_delays,
    parse_with_limits,
};
use crate::{HeifError, ImageLimits, MAX_SIDE, RasterFormat, probe_raster_with_format};

fn bmff_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

fn full_box(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + body.len());
    out.push(version);
    out.push(((flags >> 16) & 0xff) as u8);
    out.push(((flags >> 8) & 0xff) as u8);
    out.push((flags & 0xff) as u8);
    out.extend_from_slice(body);
    bmff_box(kind, &out)
}

fn ftyp_box(major: &[u8; 4], compat: &[[u8; 4]]) -> Vec<u8> {
    let mut body = Vec::with_capacity(8 + compat.len() * 4);
    body.extend_from_slice(major);
    body.extend_from_slice(&0u32.to_be_bytes());
    for b in compat {
        body.extend_from_slice(b);
    }
    bmff_box(b"ftyp", &body)
}

fn meta_with_ispe(w: u32, h: u32) -> Vec<u8> {
    let mut ispe_body = Vec::with_capacity(8);
    ispe_body.extend_from_slice(&w.to_be_bytes());
    ispe_body.extend_from_slice(&h.to_be_bytes());
    let ispe = full_box(b"ispe", 0, 0, &ispe_body);
    let ipco = bmff_box(b"ipco", &ispe);
    let iprp = bmff_box(b"iprp", &ipco);
    full_box(b"meta", 0, 0, &iprp)
}

struct TrackSpec {
    handler: [u8; 4],
    stsd: (u16, u16),
    tkhd: (u32, u32),
    timescale: u32,
    mdhd_dur: u32,
    stsz_count: u32,
    stts: Vec<(u32, u32)>,
    elst_repeat: bool,
}

impl TrackSpec {
    fn pict(w: u16, h: u16, stts: &[(u32, u32)]) -> Self {
        let count: u32 = stts.iter().map(|&(c, _)| c).sum();
        let dur: u32 = stts.iter().map(|&(c, d)| c.saturating_mul(d)).sum();
        Self {
            handler: *b"pict",
            stsd: (w, h),
            tkhd: (u32::from(w), u32::from(h)),
            timescale: 1000,
            mdhd_dur: dur,
            stsz_count: count,
            stts: stts.to_vec(),
            elst_repeat: false,
        }
    }

    fn build(&self) -> Vec<u8> {
        let mut tkhd_body = vec![0u8; 80];
        tkhd_body[72..76].copy_from_slice(&(self.tkhd.0 << 16).to_be_bytes());
        tkhd_body[76..80].copy_from_slice(&(self.tkhd.1 << 16).to_be_bytes());
        let tkhd = full_box(b"tkhd", 0, 1, &tkhd_body);

        let mut mdhd_body = vec![0u8; 20];
        mdhd_body[8..12].copy_from_slice(&self.timescale.to_be_bytes());
        mdhd_body[12..16].copy_from_slice(&self.mdhd_dur.to_be_bytes());
        let mdhd = full_box(b"mdhd", 0, 0, &mdhd_body);

        let mut hdlr_body = vec![0u8; 20];
        hdlr_body[4..8].copy_from_slice(&self.handler);
        let hdlr = full_box(b"hdlr", 0, 0, &hdlr_body);

        let mut entry_body = vec![0u8; 78];
        entry_body[24..26].copy_from_slice(&self.stsd.0.to_be_bytes());
        entry_body[26..28].copy_from_slice(&self.stsd.1.to_be_bytes());
        let mut stsd_body = 1u32.to_be_bytes().to_vec();
        stsd_body.extend_from_slice(&bmff_box(b"hvc1", &entry_body));
        let stsd = full_box(b"stsd", 0, 0, &stsd_body);

        // Constant non-zero sample_size = 16 so large synthetic counts need no huge table.
        let mut stsz_body = Vec::with_capacity(8);
        stsz_body.extend_from_slice(&16u32.to_be_bytes());
        stsz_body.extend_from_slice(&self.stsz_count.to_be_bytes());
        let stsz = full_box(b"stsz", 0, 0, &stsz_body);

        let mut stts_body = Vec::with_capacity(4 + self.stts.len() * 8);
        stts_body.extend_from_slice(&(self.stts.len() as u32).to_be_bytes());
        for &(count, delta) in &self.stts {
            stts_body.extend_from_slice(&count.to_be_bytes());
            stts_body.extend_from_slice(&delta.to_be_bytes());
        }
        let stts = full_box(b"stts", 0, 0, &stts_body);

        let stbl = bmff_box(b"stbl", &[stsd, stsz, stts].concat());
        let minf = bmff_box(b"minf", &stbl);
        let mdia = bmff_box(b"mdia", &[mdhd, hdlr, minf].concat());

        let mut children = tkhd;
        if self.elst_repeat {
            let elst = full_box(b"elst", 0, 1, &0u32.to_be_bytes());
            children.extend_from_slice(&bmff_box(b"edts", &elst));
        }
        children.extend_from_slice(&mdia);
        bmff_box(b"trak", &children)
    }
}

fn build_moov(mvhd_ts: u32, mvhd_dur: u32, tracks: &[Vec<u8>]) -> Vec<u8> {
    let mut mvhd_body = vec![0u8; 96];
    mvhd_body[8..12].copy_from_slice(&mvhd_ts.to_be_bytes());
    mvhd_body[12..16].copy_from_slice(&mvhd_dur.to_be_bytes());
    let mut body = full_box(b"mvhd", 0, 0, &mvhd_body);
    for t in tracks {
        body.extend_from_slice(t);
    }
    bmff_box(b"moov", &body)
}

fn build_seq(major: &[u8; 4], compat: &[[u8; 4]], moov: &[u8]) -> Vec<u8> {
    let mut out = ftyp_box(major, compat);
    out.extend_from_slice(moov);
    out
}

#[test]
fn sniff_distinguishes_heif_sequences_from_stills_and_avif() {
    let moov = build_moov(1000, 200, &[TrackSpec::pict(32, 24, &[(2, 100)]).build()]);
    for brand in [b"msf1", b"hevc", b"hevx", b"hevm", b"hevs"] {
        assert!(is_heif_sequence(&build_seq(brand, &[*b"mif1"], &moov)));
        // Sequence brand with neither meta nor moov routes to sequence preflight for rejection.
        assert!(is_heif_sequence(&ftyp_box(brand, &[])));
    }
    // `heic` major with a `moov` box (including after `mdat`) is treated as a sequence.
    let mut after_mdat = ftyp_box(b"heic", &[*b"mif1", *b"heic"]);
    after_mdat.extend_from_slice(&meta_with_ispe(32, 24));
    after_mdat.extend_from_slice(&bmff_box(b"mdat", &[0u8; 64]));
    after_mdat.extend_from_slice(&moov);
    assert!(is_heif_sequence(&after_mdat));

    // Truncated `moov` header still routes to sequence preflight so it fails cleanly.
    let mut trunc_moov = ftyp_box(b"heic", &[*b"mif1"]);
    trunc_moov.extend_from_slice(&100u32.to_be_bytes());
    trunc_moov.extend_from_slice(b"moov");
    assert!(is_heif_sequence(&trunc_moov));
    assert!(matches!(
        parse_with_limits(&trunc_moov, ImageLimits::new()),
        Err(HeifError::InvalidInput(_))
    ));

    // Still HEIC (and `msf1` with `meta` only, no `moov`) stays on the still path.
    let mut still = ftyp_box(b"heic", &[*b"mif1"]);
    still.extend_from_slice(&meta_with_ispe(32, 24));
    assert!(!is_heif_sequence(&still));
    let mut msf1_still = ftyp_box(b"msf1", &[*b"mif1"]);
    msf1_still.extend_from_slice(&meta_with_ispe(32, 24));
    assert!(!is_heif_sequence(&msf1_still));

    // AVIF / `avis` are always excluded.
    assert!(!is_heif_sequence(&build_seq(b"avis", &[*b"msf1"], &moov)));
    assert!(!is_heif_sequence(&build_seq(b"msf1", &[*b"avis"], &moov)));
    assert!(!is_heif_sequence(&build_seq(b"avif", &[*b"mif1"], &moov)));
}

#[test]
fn preflight_parses_delays_tracks_loops_and_moov_after_large_mdat() {
    let mut vide = TrackSpec::pict(16, 16, &[(1, 500)]);
    vide.handler = *b"vide";
    let mut pict = TrackSpec::pict(64, 48, &[(1, 50), (2, 125)]);
    pict.elst_repeat = true;
    // Auxiliary alpha track with fewer samples must not override the primary `pict` track.
    let mut auxv = TrackSpec::pict(64, 48, &[(1, 50)]);
    auxv.handler = *b"auxv";

    let moov = build_moov(1000, 900, &[vide.build(), pict.build(), auxv.build()]);
    let mut bytes = ftyp_box(b"msf1", &[*b"hevc", *b"heic"]);
    bytes.extend_from_slice(&meta_with_ispe(64, 48));
    // Place `moov` past 300 KiB of `mdat` (beyond the web `avis` 256 KiB prefix cap).
    bytes.extend_from_slice(&bmff_box(b"mdat", &vec![0u8; 300 * 1024]));
    bytes.extend_from_slice(&moov);

    let info = parse_with_delays(&bytes, ImageLimits::new()).expect("valid HEIF sequence");
    assert_eq!((info.width, info.height), (64, 48));
    assert_eq!(info.frame_count, 3);
    assert!(info.has_meta);
    assert_eq!(info.plays, Some(3));
    assert_eq!(info.delays_ms, vec![50.0, 125.0, 125.0]);

    // Indefinite `mvhd` duration maps to infinite looping (`None`).
    let inf_moov = build_moov(1000, u32::MAX, &[pict.build()]);
    let inf = parse_with_limits(&build_seq(b"msf1", &[], &inf_moov), ImageLimits::new()).unwrap();
    assert_eq!(inf.plays, None);
    assert!(inf.delays_ms.is_empty(), "parse_with_limits must not allocate delays");

    // `moov`-only sequence probes as `RasterFormat::Heif` and stays rejected on web.
    let moov_only = build_seq(b"msf1", &[*b"hevc"], &inf_moov);
    let (probed, fmt) = probe_raster_with_format(&moov_only, ImageLimits::new()).unwrap();
    assert_eq!(fmt, RasterFormat::Heif);
    assert_eq!(probed.encoded_size, [64, 48]);
    let web_err = crate::header::check_with_limits(&moov_only, ImageLimits::new()).unwrap_err();
    assert!(web_err.0.contains("Chrome"), "unexpected web error: {web_err}");
}

#[test]
fn preflight_rejects_oversized_and_malformed_sequences() {
    let limits = ImageLimits::new();
    let ok_track = TrackSpec::pict(32, 32, &[(2, 100)]).build();
    let ok_moov = build_moov(1000, 200, std::slice::from_ref(&ok_track));

    // Missing and duplicate `moov`, duplicate `meta`.
    assert!(matches!(
        parse_with_limits(&ftyp_box(b"msf1", &[]), limits),
        Err(HeifError::InvalidInput(_))
    ));
    let mut dup_moov = build_seq(b"msf1", &[], &ok_moov);
    dup_moov.extend_from_slice(&ok_moov);
    assert!(matches!(parse_with_limits(&dup_moov, limits), Err(HeifError::InvalidInput(_))));

    let mut dup_meta = ftyp_box(b"msf1", &[]);
    dup_meta.extend_from_slice(&meta_with_ispe(16, 16));
    dup_meta.extend_from_slice(&meta_with_ispe(16, 16));
    dup_meta.extend_from_slice(&ok_moov);
    assert!(matches!(parse_with_limits(&dup_meta, limits), Err(HeifError::InvalidInput(_))));

    // Oversized `stsd`, `tkhd`, `auxv` alpha track, and companion `meta` `ispe`.
    let huge_side = (MAX_SIDE + 1) as u16;
    let huge_stsd = build_moov(1000, 100, &[TrackSpec::pict(huge_side, 16, &[(1, 100)]).build()]);
    assert!(matches!(
        parse_with_limits(&build_seq(b"msf1", &[], &huge_stsd), limits),
        Err(HeifError::OverBudget { .. })
    ));

    let mut huge_tkhd_spec = TrackSpec::pict(16, 16, &[(1, 100)]);
    huge_tkhd_spec.tkhd = (MAX_SIDE + 1, 16);
    let huge_tkhd = build_moov(1000, 100, &[huge_tkhd_spec.build()]);
    assert!(matches!(
        parse_with_limits(&build_seq(b"msf1", &[], &huge_tkhd), limits),
        Err(HeifError::OverBudget { .. })
    ));

    let mut huge_aux = TrackSpec::pict(huge_side, 16, &[(1, 100)]);
    huge_aux.handler = *b"auxv";
    let aux_moov = build_moov(1000, 100, &[ok_track, huge_aux.build()]);
    assert!(matches!(
        parse_with_limits(&build_seq(b"msf1", &[], &aux_moov), limits),
        Err(HeifError::OverBudget { .. })
    ));

    let mut huge_meta = ftyp_box(b"msf1", &[]);
    huge_meta.extend_from_slice(&meta_with_ispe(MAX_SIDE + 1, 16));
    huge_meta.extend_from_slice(&ok_moov);
    assert!(matches!(
        parse_with_limits(&huge_meta, limits),
        Err(HeifError::OverBudget { .. })
    ));

    // `auxv`-only has no primary visual track.
    let mut only_aux = TrackSpec::pict(16, 16, &[(1, 100)]);
    only_aux.handler = *b"auxv";
    let only_aux_moov = build_moov(1000, 100, &[only_aux.build()]);
    assert!(matches!(
        parse_with_limits(&build_seq(b"msf1", &[], &only_aux_moov), limits),
        Err(HeifError::InvalidInput(_))
    ));

    // Zero dimension, zero timescale, zero frames, too many frames, too long duration.
    let zero_dim = build_moov(1000, 100, &[TrackSpec::pict(0, 16, &[(1, 100)]).build()]);
    assert!(matches!(
        parse_with_limits(&build_seq(b"msf1", &[], &zero_dim), limits),
        Err(HeifError::InvalidInput(_))
    ));

    let mut zero_ts = TrackSpec::pict(16, 16, &[(1, 100)]);
    zero_ts.timescale = 0;
    assert!(matches!(
        parse_with_limits(&build_seq(b"msf1", &[], &build_moov(1000, 100, &[zero_ts.build()])), limits),
        Err(HeifError::InvalidInput(_))
    ));

    let mut too_many = TrackSpec::pict(16, 16, &[(MAX_HEIF_SEQ_FRAMES + 1, 1)]);
    too_many.timescale = 60;
    assert!(matches!(
        parse_with_limits(&build_seq(b"msf1", &[], &build_moov(60, 60, &[too_many.build()])), limits),
        Err(HeifError::InvalidInput(_))
    ));

    let mut zero_frames = TrackSpec::pict(16, 16, &[(0, 100)]);
    zero_frames.stsz_count = 0;
    assert!(matches!(
        parse_with_limits(&build_seq(b"msf1", &[], &build_moov(1000, 0, &[zero_frames.build()])), limits),
        Err(HeifError::InvalidInput(_))
    ));

    let mut too_long = TrackSpec::pict(16, 16, &[(1, (MAX_HEIF_SEQ_DURATION_SECS + 1) as u32)]);
    too_long.timescale = 1;
    assert!(matches!(
        parse_with_limits(&build_seq(b"msf1", &[], &build_moov(1, 1, &[too_long.build()])), limits),
        Err(HeifError::InvalidInput(_))
    ));

    // Tight `max_encoded_bytes`, `max_pixels`, and `max_alloc`.
    let valid = build_seq(b"msf1", &[], &ok_moov);
    assert!(matches!(
        parse_with_limits(&valid, limits.with_max_encoded_bytes((valid.len() - 1) as u64)),
        Err(HeifError::OverBudget { .. })
    ));
    assert!(matches!(
        parse_with_limits(&valid, limits.with_max_pixels(32 * 32 - 1)),
        Err(HeifError::OverBudget { width: 32, height: 32 })
    ));
    assert!(matches!(
        parse_with_limits(&valid, limits.with_max_alloc(32 * 32 * 4 - 1)),
        Err(HeifError::OverBudget { width: 32, height: 32 })
    ));
}

#[cfg(not(all(feature = "heif", feature = "animated", any(unix, windows))))]
#[test]
fn heif_sequences_available_is_false_when_disabled() {
    assert!(!crate::heif_sequences_available());
}

#[cfg(all(feature = "heif", any(unix, windows)))]
#[test]
fn fit_to_canvas_pads_smaller_and_clamps_larger_frames() {
    let limits = ImageLimits::new();
    let px = vec![10, 20, 30, 255];
    assert_eq!(super::fit_to_canvas(1, 1, px.clone(), 1, 1, limits).unwrap(), px);

    let padded = super::fit_to_canvas(1, 1, px, 2, 2, limits).unwrap();
    assert_eq!(
        padded,
        vec![
            10, 20, 30, 255, 0, 0, 0, 0, // row 0
            0, 0, 0, 0, 0, 0, 0, 0, // row 1
        ]
    );

    let clamped = super::fit_to_canvas(2, 2, padded, 1, 1, limits).unwrap();
    assert_eq!(clamped, vec![10, 20, 30, 255]);
}

#[cfg(all(feature = "heif", target_vendor = "apple"))]
#[allow(unsafe_code)]
mod apple_imageio {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::Arc;

    use rune_objc::cf::CFRelease;
    use rune_objc::{CFDictionary, CFNumber, CFString};

    use crate::{
        AnimationControl, ImageCache, ImageLimits, RasterFormat, heif_sequences_available,
        probe_raster_with_format, raster_rgba_contain, raster_rgba_cover,
    };

    const BITMAP_INFO_RGBA8_PREMUL: u32 = 1 | (4 << 12);

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFDataCreateMutable(allocator: *const c_void, capacity: isize) -> *mut c_void;
        fn CFDataGetLength(data: *const c_void) -> isize;
        fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        static kCGColorSpaceSRGB: *const c_void;
        fn CGColorSpaceCreateWithName(name: *const c_void) -> *const c_void;
        fn CGColorSpaceRelease(space: *const c_void);
        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bpc: usize,
            bpr: usize,
            space: *const c_void,
            bitmap_info: u32,
        ) -> *const c_void;
        fn CGBitmapContextCreateImage(ctx: *const c_void) -> *const c_void;
        fn CGContextRelease(ctx: *const c_void);
        fn CGImageRelease(img: *const c_void);
    }

    #[link(name = "ImageIO", kind = "framework")]
    unsafe extern "C" {
        static kCGImagePropertyHEICSDictionary: *const CFString;
        static kCGImagePropertyHEICSDelayTime: *const CFString;
        static kCGImageDestinationLossyCompressionQuality: *const CFString;
        fn CGImageDestinationCreateWithData(
            data: *mut c_void,
            uti: *const CFString,
            count: usize,
            options: *const CFDictionary,
        ) -> *const c_void;
        fn CGImageDestinationAddImage(
            dest: *const c_void,
            image: *const c_void,
            properties: *const CFDictionary,
        );
        fn CGImageDestinationFinalize(dest: *const c_void) -> bool;
    }

    /// Encodes a real `public.heics` sequence using `ImageIO`. Each frame is `w x h` with three
    /// horizontal bands: transparent (`a = 0`), semi-transparent (`a = 128`, premultiplied from
    /// `rgb`), and opaque (`a = 255`, `rgb`).
    fn encode_alpha_heics(w: usize, h: usize, frames: &[([u8; 3], f64)]) -> Option<Vec<u8>> {
        // SAFETY: All CoreFoundation/CoreGraphics/ImageIO handles created below are checked for
        // NULL and released on exit; `raw` stays alive across `CGBitmapContextCreateImage` and
        // `CGImageDestinationFinalize`.
        unsafe {
            let cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
            if cs.is_null() {
                return None;
            }
            let data = CFDataCreateMutable(ptr::null(), 0);
            if data.is_null() {
                CGColorSpaceRelease(cs);
                return None;
            }
            let uti = CFString::from_str("public.heics");
            let dest = CGImageDestinationCreateWithData(data, uti.as_ptr(), frames.len(), ptr::null());
            if dest.is_null() {
                CFRelease(data.cast_const());
                CGColorSpaceRelease(cs);
                return None;
            }

            let quality = CFNumber::from_f64(1.0);
            let mut buffers = Vec::with_capacity(frames.len());
            for &([r, g, b], delay_secs) in frames {
                let mut raw = vec![0u8; w * h * 4];
                for y in 0..h {
                    for x in 0..w {
                        let px = if x < w / 3 {
                            [0, 0, 0, 0]
                        } else if x < (2 * w) / 3 {
                            // Premultiplied RGBA8 for straight `(r, g, b, 128)`.
                            [r / 2, g / 2, b / 2, 128]
                        } else {
                            [r, g, b, 255]
                        };
                        let off = (y * w + x) * 4;
                        raw[off..off + 4].copy_from_slice(&px);
                    }
                }
                let ctx = CGBitmapContextCreate(
                    raw.as_mut_ptr().cast(),
                    w,
                    h,
                    8,
                    w * 4,
                    cs,
                    BITMAP_INFO_RGBA8_PREMUL,
                );
                assert!(!ctx.is_null());
                let img = CGBitmapContextCreateImage(ctx);
                assert!(!img.is_null());
                let delay = CFNumber::from_f64(delay_secs);
                let heics_dict = CFDictionary::from_pairs(
                    &[kCGImagePropertyHEICSDelayTime.cast()],
                    &[delay.as_type_ref()],
                );
                let props = CFDictionary::from_pairs(
                    &[
                        kCGImagePropertyHEICSDictionary.cast(),
                        kCGImageDestinationLossyCompressionQuality.cast(),
                    ],
                    &[heics_dict.as_type_ref(), quality.as_type_ref()],
                );
                CGImageDestinationAddImage(dest, img, props.as_ptr());
                CGImageRelease(img);
                CGContextRelease(ctx);
                buffers.push(raw);
            }

            let ok = CGImageDestinationFinalize(dest);
            let out = if ok {
                let len = CFDataGetLength(data.cast_const()).max(0) as usize;
                let ptr = CFDataGetBytePtr(data.cast_const());
                Some(std::slice::from_raw_parts(ptr, len).to_vec())
            } else {
                None
            };
            drop(buffers);
            CFRelease(dest);
            CFRelease(data.cast_const());
            CGColorSpaceRelease(cs);
            out
        }
    }

    fn pixel_at(rgba: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
        let off = ((y * w + x) * 4) as usize;
        [rgba[off], rgba[off + 1], rgba[off + 2], rgba[off + 3]]
    }

    #[test]
    fn decodes_animated_heics_with_straight_alpha_timing_control_and_budgets() {
        assert_eq!(heif_sequences_available(), cfg!(feature = "animated"));
        let Some(bytes) = encode_alpha_heics(
            48,
            48,
            &[([250, 0, 0], 0.05), ([0, 250, 0], 0.05), ([0, 0, 250], 0.05)],
        ) else {
            return;
        };

        // Header probe succeeds; web preflight keeps rejecting HEIF for Chrome parity.
        let (info, fmt) = probe_raster_with_format(&bytes, ImageLimits::new()).unwrap();
        assert_eq!(fmt, RasterFormat::Heif);
        assert_eq!(info.encoded_size, [48, 48]);
        assert!(crate::header::check_with_limits(&bytes, ImageLimits::new()).is_err());

        // Direct frame iterator preserves transparent, straight-alpha semi-transparent, and opaque
        // pixels plus unclamped 50 ms timing (not ImageIO's 100 ms clamped DelayTime).
        let mut opened =
            crate::heif::HeifFrames::open(Arc::from(bytes.as_slice()), ImageLimits::new(), false)
                .expect("open HEICS");
        assert_eq!(opened.size, (48, 48));
        let mut frames = Vec::new();
        while let Some(res) = opened.frames.next_frame() {
            frames.push(res.expect("decode HEICS frame"));
        }
        assert_eq!(frames.len(), 3);
        for (i, f) in frames.iter().enumerate() {
            assert_eq!((f.width, f.height), (48, 48));
            assert!((f.delay_ms - 50.0).abs() < 5.0, "frame {i} delay_ms={}", f.delay_ms);

            let transparent = pixel_at(&f.rgba, 48, 4, 24);
            assert!(transparent[3] <= 10, "frame {i} expected transparent, got {transparent:?}");
            if transparent[3] == 0 {
                assert_eq!(&transparent[..3], &[0, 0, 0]);
            }

            let semi = pixel_at(&f.rgba, 48, 24, 24);
            assert!(
                (100..=156).contains(&semi[3]),
                "frame {i} expected semi-transparent alpha ~128, got {semi:?}"
            );
            // Unpremultiplied dominant channel must stay well above the premultiplied ~125 value.
            assert!(
                semi[i] >= 190,
                "frame {i} expected straight-alpha channel {i} >= 190, got {semi:?}"
            );

            let opaque = pixel_at(&f.rgba, 48, 42, 24);
            assert!(opaque[3] >= 245, "frame {i} expected opaque, got {opaque:?}");
            assert!(opaque[i] >= 200, "frame {i} expected dominant channel {i}, got {opaque:?}");
        }

        // Eager `ImageCache::load` + `AnimationControl` (pause, rate, loop, seek).
        let cache = ImageCache::new(Arc::new(|| {}));
        let img = cache.load(bytes.clone());
        assert_eq!(img.wait(), Ok([48, 48]));
        assert!(img.is_animated());
        let decoded = img.decoded().unwrap().unwrap();
        assert_eq!(decoded.motion.as_ref().unwrap().eager_frames().unwrap().len(), 2);

        let ctrl = AnimationControl::new();
        let _controlled = img.controlled(&ctrl);
        ctrl.pause();
        assert!(!ctrl.is_playing());
        ctrl.set_rate(2.0);
        assert_eq!(ctrl.rate(), 2.0);
        ctrl.set_looping(true);
        assert!(ctrl.looping());
        ctrl.seek_frame(2);
        assert_eq!(ctrl.current_frame(), 2);
        ctrl.seek(0.06);
        assert_eq!(ctrl.current_frame(), 1);
        ctrl.play();
        assert!(ctrl.is_playing());

        // `first_frame_only` returns a still frame 0.
        let first_only =
            cache.load_with_limits(bytes.clone(), ImageLimits::new().with_first_frame_only(true));
        assert_eq!(first_only.wait(), Ok([48, 48]));
        assert!(!first_only.is_animated());

        // Streaming mode (full-size and scaled) uses `Motion::Stream`.
        let streamed = cache
            .load_with_limits(bytes.clone(), ImageLimits::new().with_stream_animations_over(0));
        assert_eq!(streamed.wait(), Ok([48, 48]));
        assert!(streamed.is_animated());
        assert!(streamed.decoded().unwrap().unwrap().motion.as_ref().unwrap().is_stream());

        let streamed_scaled = cache.load_scaled_with_limits(
            bytes.clone(),
            24.0,
            1.0,
            ImageLimits::new().with_stream_animations_over(0),
        );
        assert_eq!(streamed_scaled.wait(), Ok([24, 24]));
        assert!(streamed_scaled.is_animated());
        assert!(
            streamed_scaled.decoded().unwrap().unwrap().motion.as_ref().unwrap().is_stream()
        );

        // Plain `load_scaled` keeps frame 0 only, matching GIF/APNG/WebP.
        let scaled = cache.load_scaled(bytes.clone(), 24.0, 1.0);
        assert_eq!(scaled.wait(), Ok([24, 24]));
        assert!(!scaled.is_animated());

        // Tight eager `max_alloc` fitting 1 frame (not 2) falls back cleanly to frame 0 still.
        let one_frame_bytes = 48 * 48 * 4;
        let capped = cache.load_with_limits(
            bytes.clone(),
            ImageLimits::new().with_max_alloc(one_frame_bytes + 1024),
        );
        assert_eq!(capped.wait(), Ok([48, 48]));
        assert!(!capped.is_animated());

        // Oversized `max_side` fails cleanly.
        let rejected = cache.load_with_limits(bytes.clone(), ImageLimits::new().with_max_side(16));
        assert!(rejected.wait().is_err());

        // `raster_rgba_contain` and `raster_rgba_cover` decode frame 0.
        let (cw, ch, contain) = raster_rgba_contain(&bytes, 24, 24, ImageLimits::new()).unwrap();
        assert_eq!((cw, ch), (24, 24));
        assert_eq!(contain.len(), 24 * 24 * 4);
        let cover = raster_rgba_cover(&bytes, 24, ImageLimits::new()).unwrap();
        assert_eq!(cover.len(), 24 * 24 * 4);
    }
}
