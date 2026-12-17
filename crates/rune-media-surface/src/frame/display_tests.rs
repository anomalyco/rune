use super::*;
use crate::native_surface::Orient;

const ALL_ORIENTS: [Orient; 8] = [
    Orient::UP,
    Orient::ROTATE_90_CW,
    Orient::ROTATE_180,
    Orient::ROTATE_270_CW,
    Orient::FLIP_H,
    Orient::FLIP_V,
    Orient::TRANSPOSE,
    Orient::TRANSVERSE,
];

#[test]
fn crop_rect_insets_and_validation() {
    let coded = [1920, 1088];
    let full = CropRect::full(coded);
    assert!(full.is_full(coded));
    assert_eq!(full.origin(), [0, 0]);
    assert_eq!(full.size(), [1920, 1088]);
    assert!(full.validate_within(coded).is_ok());

    // H.264 1080p macroblock padding: 8 bottom rows cropped.
    let clean = CropRect::from_insets(coded, 0, 0, 0, 8).unwrap();
    assert_eq!(clean, CropRect::new(0, 0, 1920, 1080));
    assert!(!clean.is_full(coded));

    // Symmetric aperture crop.
    let aperture = CropRect::from_insets([1952, 1104], 16, 12, 16, 12).unwrap();
    assert_eq!(aperture, CropRect::new(16, 12, 1920, 1080));

    // Reject zero size, out-of-bounds, and overflow.
    assert!(matches!(
        CropRect::new(0, 0, 0, 1080).validate_within(coded),
        Err(FrameError::InvalidCrop { .. })
    ));
    assert!(matches!(
        CropRect::new(1, 0, 1920, 1080).validate_within(coded),
        Err(FrameError::InvalidCrop { .. })
    ));
    assert!(matches!(
        CropRect::new(u32::MAX, 0, 2, 10).validate_within(coded),
        Err(FrameError::InvalidCrop { .. })
    ));
    assert!(matches!(
        CropRect::from_insets(coded, 1920, 0, 0, 0),
        Err(FrameError::InvalidCrop { .. })
    ));
    assert!(matches!(
        CropRect::from_insets(coded, u32::MAX, 0, 1, 0),
        Err(FrameError::InvalidCrop { .. })
    ));
}

#[test]
fn sample_aspect_reduces_and_normalizes_broadcast_formats() {
    assert!(SampleAspect::SQUARE.is_square());
    assert_eq!(SampleAspect::new(16, 12).unwrap(), SampleAspect::new(4, 3).unwrap());
    assert_eq!(SampleAspect::new(16, 12).unwrap().to_string(), "4:3");
    assert!(matches!(SampleAspect::new(0, 1), Err(FrameError::InvalidSampleAspect { .. })));
    assert!(matches!(SampleAspect::new(1, 0), Err(FrameError::InvalidSampleAspect { .. })));

    // HDV 1440x1080 @ 4:3 -> 1920x1080.
    let hdv = SampleAspect::new(4, 3).unwrap();
    assert_eq!(hdv.apply_to_size([1440, 1080]), [1920, 1080]);
    // NTSC DV 720x480 @ 8:9 -> 640x480.
    let ntsc_4_3 = SampleAspect::new(8, 9).unwrap();
    assert_eq!(ntsc_4_3.apply_to_size([720, 480]), [640, 480]);
    // NTSC widescreen 720x480 @ 32:27 -> 853x480.
    let ntsc_16_9 = SampleAspect::new(32, 27).unwrap();
    assert_eq!(ntsc_16_9.apply_to_size([720, 480]), [853, 480]);
    // PAL 4:3 720x576 @ 16:15 -> 768x576.
    let pal_4_3 = SampleAspect::new(16, 15).unwrap();
    assert_eq!(pal_4_3.apply_to_size([720, 576]), [768, 576]);
    // PAL 16:9 720x576 @ 64:45 -> 1024x576.
    let pal_16_9 = SampleAspect::new(64, 45).unwrap();
    assert_eq!(pal_16_9.apply_to_size([720, 576]), [1024, 576]);
}

#[test]
fn rotation_flip_exif_and_dihedral_group_laws() {
    assert_eq!(Rotation::from_degrees_cw(0), Some(Rotation::Deg0));
    assert_eq!(Rotation::from_degrees_cw(90), Some(Rotation::Deg90));
    assert_eq!(Rotation::from_degrees_cw(180), Some(Rotation::Deg180));
    assert_eq!(Rotation::from_degrees_cw(270), Some(Rotation::Deg270));
    assert_eq!(Rotation::from_degrees_cw(-90), Some(Rotation::Deg270));
    assert_eq!(Rotation::from_degrees_cw(450), Some(Rotation::Deg90));
    assert_eq!(Rotation::from_degrees_cw(45), None);
    assert_eq!(Rotation::from_degrees_ccw(90), Some(Rotation::Deg270));
    assert_eq!(Rotation::from_degrees_ccw(-90), Some(Rotation::Deg90));
    assert_eq!(Rotation::from_degrees_ccw(i32::MIN), None);

    // Every EXIF tag 1..=8 maps to a distinct valid Orient.
    let exif: Vec<Orient> = (1..=8).map(|t| Orient::from_exif(t).unwrap()).collect();
    assert_eq!(exif.len(), 8);
    assert!(Orient::from_exif(0).is_none());
    assert!(Orient::from_exif(9).is_none());
    for o in ALL_ORIENTS {
        assert!(exif.contains(&o), "missing EXIF mapping for {o:?}");
    }

    // Group closure, inverse, and canonical decompose() round-trip across all 8 D4 elements.
    for a in ALL_ORIENTS {
        assert_eq!(a.then(a.inverse()), Orient::UP);
        assert_eq!(a.inverse().then(a), Orient::UP);
        let (rot, flip_h) = a.decompose();
        let rebuilt = rot.with_flip(if flip_h { Flip::Horizontal } else { Flip::None });
        assert_eq!(rebuilt, a, "decompose round-trip failed for {a:?}");
        for b in ALL_ORIENTS {
            let prod = a.then(b);
            assert!(prod.is_valid(), "{a:?}.then({b:?}) must remain valid D4");
        }
    }

    // Composing 90° CW + 90° CW = 180°, Flip::Both = 180°.
    assert_eq!(Orient::ROTATE_90_CW.then(Orient::ROTATE_90_CW), Orient::ROTATE_180);
    assert_eq!(Rotation::Deg0.with_flip(Flip::Both), Orient::ROTATE_180);
    assert_eq!(Rotation::Deg90.with_flip(Flip::Horizontal), Orient::TRANSPOSE);
    assert_eq!(Rotation::Deg270.with_flip(Flip::Horizontal), Orient::TRANSVERSE);
}

#[test]
fn display_geometry_normalizes_macroblock_crop_sar_and_rotations() {
    // 1920x1088 macroblock-padded buffer with 1920x1080 active picture.
    let base = DisplayGeometry::from_coded([1920, 1088])
        .unwrap()
        .with_crop(CropRect::from_size(1920, 1080))
        .unwrap();
    assert!(base.is_cropped());
    assert_eq!(base.coded_size(), [1920, 1088]);
    assert_eq!(base.display_size(), [1920, 1080]);
    assert_eq!(base.display_width(), 1920);
    assert_eq!(base.display_height(), 1080);
    assert!((base.display_aspect() - (16.0 / 9.0)).abs() < 1e-9);
    assert_eq!(base.crop_pixel_rect(), [0.0, 0.0, 1920.0, 1080.0]);
    let uv = base.crop_uv_rect();
    assert_eq!(uv[0], 0.0);
    assert_eq!(uv[1], 0.0);
    assert!((uv[2] - 1.0).abs() < 1e-6);
    assert!((uv[3] - (1080.0 / 1088.0)).abs() < 1e-6);

    // 90° and 270° swap display dimensions to portrait 1080x1920; 180° keeps 1920x1080.
    for (rot, expected_size, expected_aspect) in [
        (Rotation::Deg0, [1920, 1080], 16.0 / 9.0),
        (Rotation::Deg90, [1080, 1920], 9.0 / 16.0),
        (Rotation::Deg180, [1920, 1080], 16.0 / 9.0),
        (Rotation::Deg270, [1080, 1920], 9.0 / 16.0),
    ] {
        let g = base.with_rotation(rot);
        assert_eq!(g.coded_size(), [1920, 1088]);
        assert_eq!(g.display_size(), expected_size);
        assert_eq!(g.rotation(), rot);
        assert!(!g.is_flipped_horizontal());
        assert!((g.display_aspect() - expected_aspect).abs() < 1e-9);
    }

    // Anamorphic 1440x1088 cropped to 1440x1080 @ SAR 4:3 rotated 90° CW -> 1080x1920 (9:16).
    let anamorphic = DisplayGeometry::from_coded([1440, 1088])
        .unwrap()
        .with_crop_insets(0, 0, 0, 8)
        .unwrap()
        .with_sar(SampleAspect::new(4, 3).unwrap())
        .with_rotation(Rotation::Deg90);
    assert_eq!(anamorphic.unrotated_display_size(), [1920, 1080]);
    assert_eq!(anamorphic.display_size(), [1080, 1920]);
    assert!((anamorphic.display_aspect() - (9.0 / 16.0)).abs() < 1e-9);

    // Invalid coded dimensions and orient matrices are rejected cleanly.
    assert!(matches!(DisplayGeometry::from_coded([0, 1080]), Err(FrameError::InvalidCodedSize(_))));
    assert!(matches!(
        DisplayGeometry::from_coded([MAX_FRAME_DIMENSION + 1, 16]),
        Err(FrameError::InvalidCodedSize(_))
    ));
    assert!(matches!(
        base.with_orient(Orient([2, 0, 0, 1])),
        Err(FrameError::InvalidOrient(_))
    ));
}

#[test]
fn orient_then_handles_arbitrary_i8_elements_without_overflow() {
    const MIN_SQUARED: Orient = Orient([i8::MIN; 4]).then(Orient([i8::MIN; 4]));
    assert_eq!(MIN_SQUARED, Orient([i8::MAX; 4]));

    let all_min = Orient([i8::MIN; 4]);
    let all_max = Orient([i8::MAX; 4]);
    assert_eq!(all_max.then(all_max), Orient([i8::MAX; 4]));
    assert_eq!(all_min.then(all_max), Orient([i8::MIN; 4]));

    let mixed = Orient([i8::MIN, i8::MAX, 10, -10]).then(Orient([1, 0, 1, 0]));
    assert_eq!(mixed, Orient([-1, 0, 0, 0]));

    for a in ALL_ORIENTS {
        assert_eq!(a.then(Orient::UP), a);
        assert_eq!(Orient::UP.then(a), a);
        for b in ALL_ORIENTS {
            assert!(ALL_ORIENTS.contains(&a.then(b)));
        }
    }
}