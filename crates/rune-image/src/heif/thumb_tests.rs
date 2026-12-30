use super::thumb::{
    HandleColor, PrimaryMeta, ThumbCandidate, ThumbnailTarget, aspect_ratio_matches,
    is_eligible_candidate, is_eligible_dims, resolve_thumbnail_color, sort_eligible_candidates,
};
use crate::ColorGamut;
use crate::mips::ResizeTarget;
use crate::place::SurfaceFit;

#[test]
fn thumbnail_eligibility_matches_scaled_resized_contain_and_cover_targets() {
    let primary = PrimaryMeta { width: 4032, height: 3024, has_alpha: false };
    let thumb_320 = ThumbCandidate { id: 10, width: 320, height: 240, has_alpha: false };

    // 256 px scaled load (`file_scaled`/`load_scaled`): target is 256x192 <= 320x240 -> eligible.
    assert!(is_eligible_candidate(
        primary,
        thumb_320,
        ThumbnailTarget::Resize(ResizeTarget::max_square(256)),
    ));
    // Exact 320 px scaled load: target is 320x240 == 320x240 -> eligible.
    assert!(is_eligible_candidate(
        primary,
        thumb_320,
        ThumbnailTarget::Resize(ResizeTarget::max_square(320)),
    ));
    // 512 px or full-res scaled load: target 512x384 > 320x240 -> skipped.
    assert!(!is_eligible_candidate(
        primary,
        thumb_320,
        ThumbnailTarget::Resize(ResizeTarget::max_square(512)),
    ));
    assert!(!is_eligible_candidate(
        primary,
        thumb_320,
        ThumbnailTarget::Resize(ResizeTarget::max_square(4032)),
    ));

    // `file_resized` / `load_resized` across Fit, Fill, and Stretch modes.
    assert!(is_eligible_candidate(
        primary,
        thumb_320,
        ThumbnailTarget::Resize(ResizeTarget::exact(256, 256, SurfaceFit::Fit)),
    ));
    // Fill into 200x200 requires 267x200 <= 320x240 -> eligible.
    assert!(is_eligible_candidate(
        primary,
        thumb_320,
        ThumbnailTarget::Resize(ResizeTarget::exact(200, 200, SurfaceFit::Fill)),
    ));
    // Fill into 256x256 requires 341x256 > 320x240 -> skipped.
    assert!(!is_eligible_candidate(
        primary,
        thumb_320,
        ThumbnailTarget::Resize(ResizeTarget::exact(256, 256, SurfaceFit::Fill)),
    ));
    // Stretch into 300x150 <= 320x240 -> eligible; 300x250 fails height -> skipped.
    assert!(is_eligible_candidate(
        primary,
        thumb_320,
        ThumbnailTarget::Resize(ResizeTarget::exact(300, 150, SurfaceFit::Stretch)),
    ));
    assert!(!is_eligible_candidate(
        primary,
        thumb_320,
        ThumbnailTarget::Resize(ResizeTarget::exact(300, 250, SurfaceFit::Stretch)),
    ));

    // `raster_rgba_contain` (256x256 -> 256x192 eligible; 400x400 -> 400x300 skipped).
    assert!(is_eligible_candidate(
        primary,
        thumb_320,
        ThumbnailTarget::Resize(ResizeTarget::contain(256, 256)),
    ));
    assert!(!is_eligible_candidate(
        primary,
        thumb_320,
        ThumbnailTarget::Resize(ResizeTarget::contain(400, 400)),
    ));

    // `raster_rgba_cover`: center-cropped square short side must be >= px.
    assert!(is_eligible_candidate(primary, thumb_320, ThumbnailTarget::Cover(200)));
    assert!(is_eligible_candidate(primary, thumb_320, ThumbnailTarget::Cover(240)));
    assert!(!is_eligible_candidate(primary, thumb_320, ThumbnailTarget::Cover(256)));
    assert!(!is_eligible_candidate(primary, thumb_320, ThumbnailTarget::Cover(0)));

    // Thumbnail that is not strictly smaller than primary is never selected.
    let same_size = ThumbCandidate { id: 11, width: 4032, height: 3024, has_alpha: false };
    assert!(!is_eligible_candidate(
        primary,
        same_size,
        ThumbnailTarget::Resize(ResizeTarget::max_square(256)),
    ));
    // No downscale needed on primary (e.g. cover px >= primary short side) skips thumbnail.
    let small_primary = PrimaryMeta { width: 200, height: 150, has_alpha: false };
    let tiny_thumb = ThumbCandidate { id: 12, width: 160, height: 120, has_alpha: false };
    assert!(!is_eligible_candidate(small_primary, tiny_thumb, ThumbnailTarget::Cover(150)));
    assert!(!is_eligible_candidate(
        small_primary,
        tiny_thumb,
        ThumbnailTarget::Resize(ResizeTarget::max_square(256)),
    ));
}

#[test]
fn alpha_presence_and_aspect_ratio_tolerance_filter_mismatched_thumbnails() {
    let opaque_primary = PrimaryMeta { width: 4032, height: 3024, has_alpha: false };
    let alpha_primary = PrimaryMeta { width: 4032, height: 3024, has_alpha: true };
    let target = ThumbnailTarget::Resize(ResizeTarget::max_square(256));

    // Alpha mismatch in either direction must reject the thumbnail.
    assert!(!is_eligible_candidate(
        alpha_primary,
        ThumbCandidate { id: 1, width: 320, height: 240, has_alpha: false },
        target,
    ));
    assert!(!is_eligible_candidate(
        opaque_primary,
        ThumbCandidate { id: 2, width: 320, height: 240, has_alpha: true },
        target,
    ));
    assert!(is_eligible_candidate(
        alpha_primary,
        ThumbCandidate { id: 3, width: 320, height: 240, has_alpha: true },
        target,
    ));

    // Exact and even-rounded aspect ratios within 2% pass.
    assert!(aspect_ratio_matches((4032, 3024), (320, 240)));
    assert!(aspect_ratio_matches((4032, 3024), (320, 238)));
    assert!(aspect_ratio_matches((4032, 3024), (320, 244)));
    assert!(aspect_ratio_matches((4000, 2250), (300, 168)));
    assert!(aspect_ratio_matches((1000, 667), (256, 170)));
    assert!(aspect_ratio_matches((1001, 1000), (256, 256)));

    // Cropped, letterboxed, or unrotated thumbnails outside 2% are rejected.
    assert!(!aspect_ratio_matches((4032, 3024), (240, 240))); // square crop on 4:3
    assert!(!aspect_ratio_matches((3024, 4032), (320, 240))); // unrotated landscape thumb on portrait primary
    assert!(!aspect_ratio_matches((4032, 3024), (320, 213))); // 3:2 vs 4:3
    assert!(!aspect_ratio_matches((4032, 3024), (320, 256))); // 5:4 vs 4:3
    assert!(!aspect_ratio_matches((4000, 2250), (320, 200))); // 16:10 vs 16:9
    assert!(!aspect_ratio_matches((4032, 3024), (320, 235))); // 2.08% > 2%
    assert!(!aspect_ratio_matches((0, 100), (100, 100)));
    assert!(!aspect_ratio_matches((100, 100), (100, 0)));

    // Zero dimensions always fail eligibility.
    assert!(!is_eligible_dims((0, 3024), (320, 240), target));
    assert!(!is_eligible_dims((4032, 3024), (0, 240), target));
}

#[test]
fn thumbnail_color_resolution_inherits_primary_or_uses_explicit_thumbnail_profile() {
    let p3_icc = HandleColor::RawIcc(vec![1, 2, 3, 4]);
    let srgb_icc = HandleColor::RawIcc(vec![9, 8, 7]);
    let p3_nclx = HandleColor::Nclx(Some(ColorGamut::DisplayP3));
    let srgb_nclx = HandleColor::Nclx(Some(ColorGamut::Srgb));
    let unknown_nclx = HandleColor::Nclx(None);

    // Untagged thumbnail inherits primary's ICC or nclx profile.
    assert_eq!(
        resolve_thumbnail_color(&p3_icc, &HandleColor::None),
        Some((Some([1, 2, 3, 4].as_slice()), None))
    );
    assert_eq!(
        resolve_thumbnail_color(&p3_nclx, &HandleColor::None),
        Some((None, Some(ColorGamut::DisplayP3)))
    );
    assert_eq!(
        resolve_thumbnail_color(&HandleColor::None, &HandleColor::None),
        Some((None, None))
    );

    // Thumbnail with explicit ICC or recognized nclx uses its own profile.
    assert_eq!(
        resolve_thumbnail_color(&p3_icc, &srgb_icc),
        Some((Some([9, 8, 7].as_slice()), None))
    );
    assert_eq!(
        resolve_thumbnail_color(&p3_icc, &srgb_nclx),
        Some((None, Some(ColorGamut::Srgb)))
    );
    assert_eq!(
        resolve_thumbnail_color(&HandleColor::None, &p3_nclx),
        Some((None, Some(ColorGamut::DisplayP3)))
    );

    // Unreadable/oversized thumbnail profile is rejected so decode falls back to primary.
    assert_eq!(resolve_thumbnail_color(&HandleColor::None, &HandleColor::Unreadable), None);
    assert_eq!(resolve_thumbnail_color(&p3_icc, &HandleColor::Unreadable), None);

    // Unrecognized nclx on thumbnail falls back to primary when primary has a known profile,
    // while remaining consistent when primary also has no recognized profile.
    assert_eq!(resolve_thumbnail_color(&p3_icc, &unknown_nclx), None);
    assert_eq!(resolve_thumbnail_color(&p3_nclx, &unknown_nclx), None);
    assert_eq!(resolve_thumbnail_color(&HandleColor::None, &unknown_nclx), Some((None, None)));
    assert_eq!(resolve_thumbnail_color(&unknown_nclx, &unknown_nclx), Some((None, None)));
}

#[test]
fn sort_eligible_candidates_prefers_smallest_area_and_preserves_tie_order() {
    let mut items = vec![
        (ThumbCandidate { id: 1, width: 640, height: 480, has_alpha: false }, "large"),
        (ThumbCandidate { id: 2, width: 320, height: 240, has_alpha: false }, "small_a"),
        (ThumbCandidate { id: 3, width: 320, height: 240, has_alpha: false }, "small_b"),
        (ThumbCandidate { id: 4, width: 480, height: 360, has_alpha: false }, "medium"),
    ];
    sort_eligible_candidates(&mut items);
    let order: Vec<(u32, &str)> = items.iter().map(|(c, tag)| (c.id, *tag)).collect();
    assert_eq!(order, vec![(2, "small_a"), (3, "small_b"), (4, "medium"), (1, "large")]);
}
