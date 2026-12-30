use super::thumb::{
    MAX_THUMBNAILS, ThumbCandidate, aspect_matches, eligible_area, required_thumbnail_size,
    resolve_thumbnail_color, select_thumbnail,
};
use super::{HeifStill, finish_still_alive};
use crate::mips::ResizeTarget;
use crate::place::SurfaceFit;
use crate::{ColorGamut, ImageLimits};

fn cand(w: i32, h: i32, has_alpha: bool) -> ThumbCandidate {
    ThumbCandidate { ispe: None, raw_width: w, raw_height: h, has_alpha }
}

#[test]
fn required_thumbnail_size_covers_fit_fill_stretch_and_skips_full_res() {
    assert_eq!(required_thumbnail_size(4032, 3024, None), None);
    assert_eq!(
        required_thumbnail_size(4032, 3024, Some(ResizeTarget::max_square(256))),
        Some((256, 192))
    );
    assert_eq!(
        required_thumbnail_size(4032, 3024, Some(ResizeTarget::max_square(512))),
        Some((512, 384))
    );
    // Cover/Fill requires the shorter side to reach the target box.
    let fill = ResizeTarget { width: 256, height: 256, fit: SurfaceFit::Fill, preserve_intrinsic: false };
    assert_eq!(required_thumbnail_size(4032, 3024, Some(fill)), Some((341, 256)));
    // Stretch clamps to primary and still allows a thumbnail when at least one axis shrinks.
    let stretch = ResizeTarget::exact(200, 150, SurfaceFit::Stretch);
    assert_eq!(required_thumbnail_size(4032, 3024, Some(stretch)), Some((200, 150)));
    // Full-resolution or upscaling targets skip thumbnails.
    assert_eq!(required_thumbnail_size(4032, 3024, Some(ResizeTarget::max_square(4032))), None);
    assert_eq!(required_thumbnail_size(200, 150, Some(fill)), None);
    assert_eq!(required_thumbnail_size(0, 3024, Some(ResizeTarget::max_square(256))), None);
    assert_eq!(required_thumbnail_size(4032, 3024, Some(ResizeTarget::max_square(0))), None);
}

#[test]
fn aspect_matches_allows_rounding_and_rejects_mismatch_or_unrotated() {
    assert!(aspect_matches(320, 240, 4032, 3024));
    assert!(aspect_matches(320, 241, 4032, 3024));
    assert!(aspect_matches(320, 239, 4032, 3024));
    // Unrotated 90/270 deg thumbnail (3:4 vs 4:3).
    assert!(!aspect_matches(240, 320, 4032, 3024));
    // Square-cropped, 3:2 vs 4:3, and 16:9 vs 4:3 thumbnails.
    assert!(!aspect_matches(320, 320, 4032, 3024));
    assert!(!aspect_matches(320, 240, 6000, 4000));
    assert!(!aspect_matches(320, 240, 4000, 2250));
    // Zero dimensions and overflow-free extreme values.
    assert!(!aspect_matches(0, 240, 4032, 3024));
    assert!(!aspect_matches(320, 0, 4032, 3024));
    assert!(aspect_matches(u32::MAX, u32::MAX, u32::MAX, u32::MAX));
}

#[test]
fn select_thumbnail_picks_smallest_qualifying_and_enforces_guards() {
    let limits = ImageLimits::new();
    let list = [
        cand(160, 120, false),  // too small for 256x192
        cand(640, 480, false),  // eligible, larger
        cand(320, 240, true),   // alpha mismatch
        cand(240, 320, false),  // unrotated aspect mismatch
        cand(320, 240, false),  // eligible, smallest
        cand(4032, 3024, false), // not smaller than primary
    ];
    assert_eq!(select_thumbnail(&list, 4032, 3024, false, 256, 192, limits), Some(4));
    // 512px target skips 320x240 and picks 640x480.
    assert_eq!(select_thumbnail(&list, 4032, 3024, false, 512, 384, limits), Some(1));
    // 1024px target finds no qualifying thumbnail (falls back to primary).
    assert_eq!(select_thumbnail(&list, 4032, 3024, false, 1024, 768, limits), None);
    // Alpha-bearing primary matches only alpha-bearing thumbnail.
    assert_eq!(select_thumbnail(&list, 4032, 3024, true, 256, 192, limits), Some(2));
    // Cover 256px on 4:3 needs (341, 256), so 320x240 is rejected in favor of 640x480.
    assert_eq!(select_thumbnail(&list, 4032, 3024, false, 341, 256, limits), Some(1));

    // Hostile `ispe` or transformed dimensions exceeding ImageLimits are rejected.
    let tight = ImageLimits::new().with_max_side(512);
    let huge_ispe = ThumbCandidate {
        ispe: Some((4096, 4096)),
        raw_width: 320,
        raw_height: 240,
        has_alpha: false,
    };
    assert_eq!(eligible_area(huge_ispe, 4032, 3024, false, 256, 192, tight), None);
    assert_eq!(eligible_area(cand(640, 480, false), 4032, 3024, false, 256, 192, tight), None);
    assert_eq!(eligible_area(cand(-1, 240, false), 4032, 3024, false, 256, 192, limits), None);
    assert_eq!(eligible_area(cand(320, 0, false), 4032, 3024, false, 256, 192, limits), None);

    // Candidate list inspection stays bounded by MAX_THUMBNAILS.
    let mut many = vec![cand(64, 48, false); MAX_THUMBNAILS];
    many.push(cand(320, 240, false));
    assert_eq!(select_thumbnail(&many, 4032, 3024, false, 256, 192, limits), None);
}

#[test]
fn resolve_thumbnail_color_inherits_only_when_absent() {
    let p_icc = b"primary-icc";
    let t_icc = b"thumb-icc";
    // Thumbnail's own readable profile wins.
    assert_eq!(
        resolve_thumbnail_color(Some(t_icc), None, true, Some(p_icc), None),
        Some((Some(t_icc.as_slice()), None))
    );
    assert_eq!(
        resolve_thumbnail_color(None, Some(ColorGamut::Srgb), true, None, Some(ColorGamut::DisplayP3)),
        Some((None, Some(ColorGamut::Srgb)))
    );
    // Missing `colr` box on thumbnail inherits primary's profile.
    assert_eq!(
        resolve_thumbnail_color(None, None, false, Some(p_icc), None),
        Some((Some(p_icc.as_slice()), None))
    );
    assert_eq!(
        resolve_thumbnail_color(None, None, false, None, Some(ColorGamut::DisplayP3)),
        Some((None, Some(ColorGamut::DisplayP3)))
    );
    // Unreadable/unsupported `colr` box on thumbnail rejects when primary has a known profile.
    assert_eq!(
        resolve_thumbnail_color(None, None, true, Some(p_icc), None),
        None
    );
    assert_eq!(
        resolve_thumbnail_color(None, None, true, None, Some(ColorGamut::DisplayP3)),
        None
    );
    // Both unreadable/absent falls through as untagged.
    assert_eq!(resolve_thumbnail_color(None, None, true, None, None), Some((None, None)));
}

#[test]
fn finish_still_preserves_primary_intrinsic_and_exact_target_dimensions() {
    let limits = ImageLimits::new().with_mips(false);
    // 320x241 thumbnail (1 px rounding) for a 4032x3024 primary image.
    let make_still = || HeifStill {
        width: 320,
        height: 241,
        rgba: vec![128u8; 320 * 241 * 4],
        gamut: ColorGamut::DisplayP3,
        primary_size: [4032, 3024],
    };

    let resized = ResizeTarget::exact(256, 256, SurfaceFit::Fit);
    let dec = finish_still_alive(make_still(), Some(resized), limits, &|| true)
        .expect("alive")
        .expect("decoded");
    assert_eq!((dec.mips[0].width, dec.mips[0].height), (256, 192));
    assert_eq!(dec.intrinsic, Some([4032.0, 3024.0]));
    assert_eq!(dec.gamut, ColorGamut::DisplayP3);

    let scaled = ResizeTarget::max_square(256);
    let dec_scaled = finish_still_alive(make_still(), Some(scaled), limits, &|| true)
        .expect("alive")
        .expect("decoded");
    assert_eq!((dec_scaled.mips[0].width, dec_scaled.mips[0].height), (256, 192));
    assert_eq!(dec_scaled.intrinsic, None);

    // Output limits are still enforced on the resolved target dimensions.
    let too_small = ImageLimits::new().with_max_side(128).with_max_source_side(4096);
    assert!(
        finish_still_alive(make_still(), Some(scaled), too_small, &|| true)
            .expect("alive")
            .is_err()
    );
}
