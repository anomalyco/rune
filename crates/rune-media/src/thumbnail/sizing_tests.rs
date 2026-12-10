use super::*;
use crate::frame::{CropRect, DisplayGeometry, Rotation, SampleAspect};

#[test]
fn fit_square_preserves_clean_aperture_16_9_aspect() {
    // 1080p H.264/HEVC macroblock-padded buffer (1920x1088) cropped to 1920x1080.
    let geom = DisplayGeometry::from_coded([1920, 1088])
        .unwrap()
        .with_crop(CropRect::from_size(1920, 1080))
        .unwrap();

    let layout = resolve_thumbnail_layout(&geom, ThumbnailSizeSpec::fit_square(320)).unwrap();
    assert_eq!(layout.output_size, [320, 180]);
    assert_eq!(layout.width(), 320);
    assert_eq!(layout.height(), 180);
    assert_eq!(layout.estimated_rgba_bytes(), 320 * 180 * 4);
    assert!((layout.display_aspect - (16.0 / 9.0)).abs() < 1e-6);
    assert!((layout.scale_factor - (320.0 / 1920.0)).abs() < 1e-6);
}

#[test]
fn rotation_swaps_axes_for_portrait_thumbnails() {
    let geom_90 = DisplayGeometry::from_coded([1920, 1080])
        .unwrap()
        .with_rotation(Rotation::Deg90);
    let layout = resolve_thumbnail_layout(&geom_90, ThumbnailSizeSpec::fit_square(320)).unwrap();
    assert_eq!(layout.output_size, [180, 320]);
    assert!((layout.display_aspect - (9.0 / 16.0)).abs() < 1e-6);

    let geom_270 = DisplayGeometry::from_coded([1920, 1080])
        .unwrap()
        .with_rotation(Rotation::Deg270);
    let strip =
        resolve_thumbnail_layout(&geom_270, ThumbnailSizeSpec::fixed_height(160, 320)).unwrap();
    assert_eq!(strip.output_size, [90, 160]);
}

#[test]
fn non_square_sample_aspect_ratio_is_preserved() {
    // HDV 1440x1080 with 4:3 SAR displays as 1920x1080 (16:9).
    let hdv = DisplayGeometry::from_coded([1440, 1080])
        .unwrap()
        .with_sar(SampleAspect::new(4, 3).unwrap());
    let layout = resolve_thumbnail_layout(&hdv, ThumbnailSizeSpec::fixed_height(90, 320)).unwrap();
    assert_eq!(layout.output_size, [160, 90]);

    // NTSC DV 720x480 with 8:9 SAR displays as 640x480 (4:3).
    let dv = DisplayGeometry::from_coded([720, 480])
        .unwrap()
        .with_sar(SampleAspect::new(8, 9).unwrap());
    let dv_layout =
        resolve_thumbnail_layout(&dv, ThumbnailSizeSpec::fixed_width(160, 320)).unwrap();
    assert_eq!(dv_layout.output_size, [160, 120]);
}

#[test]
fn fixed_height_and_fixed_width_clamp_extreme_aspects_proportionally() {
    // Ultra-wide 2.4:1 frame in a narrow max_width filmstrip slot.
    let scope = DisplayGeometry::from_coded([3840, 1600]).unwrap();
    let strip =
        resolve_thumbnail_layout(&scope, ThumbnailSizeSpec::fixed_height(120, 200)).unwrap();
    assert_eq!(strip.output_size, [200, 83]);

    // Tall 9:16 portrait frame in a short max_height grid tile.
    let portrait = DisplayGeometry::from_coded([1920, 1080])
        .unwrap()
        .with_rotation(Rotation::Deg90);
    let tile =
        resolve_thumbnail_layout(&portrait, ThumbnailSizeSpec::fixed_width(180, 200)).unwrap();
    assert_eq!(tile.output_size, [113, 200]);
}

#[test]
fn upscale_guard_even_alignment_and_validation() {
    let small = DisplayGeometry::from_coded([160, 90]).unwrap();

    // Never upscales by default.
    let no_up = resolve_thumbnail_layout(&small, ThumbnailSizeSpec::fit_square(320)).unwrap();
    assert_eq!(no_up.output_size, [160, 90]);
    assert!((no_up.scale_factor - 1.0).abs() < 1e-6);

    // Explicit upscale scales cleanly up to target box.
    let up = resolve_thumbnail_layout(
        &small,
        ThumbnailSizeSpec::fit_square(320).with_allow_upscale(true),
    )
    .unwrap();
    assert_eq!(up.output_size, [320, 180]);

    // Even alignment floors odd outputs to even dimensions within bounds.
    let odd_source = DisplayGeometry::from_coded([1920, 1080]).unwrap();
    let even = resolve_thumbnail_layout(
        &odd_source,
        ThumbnailSizeSpec::fit_box(201, 201).with_even_dimensions(true),
    )
    .unwrap();
    assert_eq!(even.width() % 2, 0);
    assert_eq!(even.height() % 2, 0);
    assert!(even.width() <= 200);

    // Invalid target specs are rejected.
    assert_eq!(
        resolve_thumbnail_layout(&small, ThumbnailSizeSpec::fit_square(0)),
        Err(ThumbnailStripError::InvalidTargetSize([0, 0]))
    );
    assert_eq!(
        resolve_thumbnail_layout(
            &small,
            ThumbnailSizeSpec::fit_box(MAX_THUMBNAIL_DIMENSION + 1, 100)
        ),
        Err(ThumbnailStripError::InvalidTargetSize([MAX_THUMBNAIL_DIMENSION + 1, 100]))
    );
}