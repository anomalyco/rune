use super::*;

#[test]
fn latest_wins_and_releases_old_frames() {
    let surface = NativeSurface::new();
    surface.push_bytes(synthetic(16, 16, 0), 1).unwrap();
    let held = surface.latest().unwrap();
    let old = Arc::downgrade(&held);
    let producer = surface.clone();
    std::thread::spawn(move || {
        for id in 2..100 {
            producer.push_bytes(synthetic(16, 16, id), id).unwrap();
        }
    })
    .join()
    .unwrap();
    assert_eq!(surface.latest().unwrap().id, 99);
    assert!(old.upgrade().is_some());
    drop(held);
    assert!(old.upgrade().is_none());
    let newest = Arc::downgrade(&surface.latest().unwrap());
    surface.clear();
    assert!(newest.upgrade().is_none());
}

#[test]
fn range_endpoints_and_neutral_chroma() {
    for gamut in [ColorGamut::Srgb, ColorGamut::DisplayP3, ColorGamut::Bt2020] {
        for matrix in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020] {
            for transfer in [Transfer::Srgb, Transfer::Bt709, Transfer::Linear] {
                let c = ColorInfo {
                    matrix,
                    transfer,
                    gamut,
                };
                assert_eq!(nv12_reference(16, 128, 128, Format::Nv12Video, c), [0.0; 3]);
                assert_eq!(
                    p010_reference(64 << 6, 512 << 6, 512 << 6, Format::P010Video, c),
                    [0.0; 3]
                );
                for v in nv12_reference(235, 128, 128, Format::Nv12Video, c) {
                    assert!((v - 1.0).abs() < 1e-6, "{c:?}: nv12 white={v}");
                }
                for v in p010_reference(940 << 6, 512 << 6, 512 << 6, Format::P010Video, c) {
                    assert!((v - 1.0).abs() < 1e-6, "{c:?}: p010 video white={v}");
                }
                assert_eq!(nv12_reference(0, 128, 128, Format::Nv12Full, c), [0.0; 3]);
                assert_eq!(
                    p010_reference(0, 512 << 6, 512 << 6, Format::P010Full, c),
                    [0.0; 3]
                );
                for v in p010_reference(1023 << 6, 512 << 6, 512 << 6, Format::P010Full, c) {
                    assert!((v - 1.0).abs() < 1e-6, "{c:?}: p010 full white={v}");
                }
            }
        }
    }
    // Pure BT.2020 primaries in 10-bit P010 video range produce extended linear sRGB within 1/1023.
    let bt2020_lin = ColorInfo {
        matrix: Matrix::Bt2020,
        transfer: Transfer::Linear,
        gamut: ColorGamut::Bt2020,
    };
    let tol = 1.0 / 1023.0;
    for (codes, primary) in [
        ([294u16, 387, 960], [1.0f32, 0.0, 0.0]),
        ([658, 189, 100], [0.0, 1.0, 0.0]),
        ([116, 960, 476], [0.0, 0.0, 1.0]),
    ] {
        let got = p010_reference(
            codes[0] << 6,
            codes[1] << 6,
            codes[2] << 6,
            Format::P010Video,
            bt2020_lin,
        );
        let want = rune_core::color::linear_bt2020_to_srgb(primary);
        for ch in 0..3 {
            assert!(
                (got[ch] - want[ch]).abs() < tol,
                "primary {primary:?} ch {ch}: got={got:?}, want={want:?}"
            );
        }
    }
    let bt2020_red = p010_reference(294 << 6, 387 << 6, 960 << 6, Format::P010Video, bt2020_lin);
    assert!(
        bt2020_red[0] > 1.65 && bt2020_red[1] < -0.12 && bt2020_red[2] < -0.01,
        "{bt2020_red:?}"
    );
    // Display P3 primary red in NV12 full-range produces extended linear sRGB matching Color::p3.
    let srgb_red = nv12_reference(
        54,
        99,
        255,
        Format::Nv12Full,
        ColorInfo {
            matrix: Matrix::Bt709,
            transfer: Transfer::Srgb,
            gamut: ColorGamut::Srgb,
        },
    );
    let p3_red = nv12_reference(
        54,
        99,
        255,
        Format::Nv12Full,
        ColorInfo {
            matrix: Matrix::Bt709,
            transfer: Transfer::Srgb,
            gamut: ColorGamut::DisplayP3,
        },
    );
    assert_eq!(p3_red, rune_core::color::linear_p3_to_srgb(srgb_red));
    assert!(
        p3_red[0] > 1.2,
        "Display P3 red must exceed 1.2 linear sRGB: {p3_red:?}"
    );
    assert!(
        p3_red[1] < -0.04,
        "Display P3 red green channel must be negative: {p3_red:?}"
    );
}

#[test]
fn srgb_linear_matches_reference_formula_bit_for_bit() {
    let reference = |x: f32| {
        if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    for v in 0..=255u8 {
        let x = v as f32 / 255.0;
        assert_eq!(
            linear(x, Transfer::Srgb).to_bits(),
            reference(x).to_bits(),
            "byte {v}"
        );
    }
    for x in [-0.5, -0.0, 0.0, 0.04044, 0.04045, 0.04046, 0.5, 1.0, 1.5] {
        assert_eq!(
            linear(x, Transfer::Srgb).to_bits(),
            reference(x).to_bits(),
            "float {x}"
        );
    }
}

#[test]
fn revision_and_stamp_track_surface_mutations_without_holding_frames() {
    let a = NativeSurface::new();
    let b = NativeSurface::new();
    assert_ne!(
        a.revision(),
        b.revision(),
        "distinct surfaces start with distinct revisions"
    );
    assert_eq!(a.revision(), a.clone().revision(), "clones share revision");

    let r0 = a.revision();
    a.clear();
    assert_eq!(
        a.revision(),
        r0,
        "clearing an empty surface does not bump revision"
    );
    a.set_mirrored(false);
    assert_eq!(
        a.revision(),
        r0,
        "redundant set_mirrored(false) does not bump revision"
    );

    a.push_bytes(synthetic(16, 16, 0), 1).unwrap();
    let r1 = a.revision();
    assert!(r1 > r0, "push_bytes bumps revision");

    a.set_mirrored(true);
    let r2 = a.revision();
    assert!(r2 > r1, "set_mirrored(true) bumps revision");
    a.set_mirrored(true);
    assert_eq!(
        a.revision(),
        r2,
        "redundant set_mirrored(true) keeps revision"
    );

    a.clear();
    let r3 = a.revision();
    assert!(r3 > r2, "clear on a populated surface bumps revision");
    a.clear();
    assert_eq!(a.revision(), r3, "second clear while empty keeps revision");

    a.push_bytes(synthetic(16, 16, 0), 1).unwrap();
    let r4 = a.revision();
    assert!(r4 > r3, "re-pushing gets a fresh monotonic revision");

    let base = SurfaceDraw {
        surface: a.clone(),
        fit: SurfaceFit::Fit,
        place: SurfacePlace::CENTRED,
        filter: ImageFilter::Linear,
        before_instance: 3,
        rect: [0.0, 0.0, 100.0, 50.0],
        radii: [0.0; 4],
        clip: [0.0, 0.0, 100.0, 50.0],
        fade: [0; 4],
        opacity: 1.0,
    };
    let s0 = base.stamp();
    assert_eq!(s0, base.stamp());

    let mut neg_zero = base.clone();
    neg_zero.rect[0] = -0.0;
    assert_ne!(
        s0,
        neg_zero.stamp(),
        "stamp compares f32 fields bit-for-bit"
    );

    let anchored = base.clone().with_place(SurfacePlace::anchored(
        place::Align::Start,
        place::Align::End,
    ));
    assert_ne!(s0, anchored.stamp(), "anchor-only change changes stamp");

    let unscaled = base
        .clone()
        .with_place(SurfacePlace::CENTRED.with_unscaled(true));
    assert_ne!(s0, unscaled.stamp(), "unscaled-only change changes stamp");
    assert_ne!(
        anchored.stamp(),
        unscaled.stamp(),
        "distinct place values produce distinct stamps"
    );

    assert_eq!(base.filter, ImageFilter::Linear);
    assert_eq!(base.image_filter(), ImageFilter::Linear);
    let nearest = base.clone().with_image_filter(ImageFilter::Nearest);
    assert_eq!(nearest.filter, ImageFilter::Nearest);
    assert_eq!(nearest.image_filter(), ImageFilter::Nearest);
    assert_ne!(s0, nearest.stamp(), "filter-only change changes stamp");

    // Cloning the handle out of a customized draw never inherits per-draw place or filter.
    let fresh = SurfaceDraw::new(nearest.surface.clone(), [0.0, 0.0, 100.0, 50.0]);
    assert_eq!(fresh.surface.key(), a.key());
    assert_eq!(fresh.place, SurfacePlace::CENTRED);
    assert_eq!(fresh.filter, ImageFilter::Linear);
    assert_eq!(fresh.fit, SurfaceFit::Fit);
    assert_eq!(fresh.clip, NO_CLIP);
    assert_eq!(fresh.opacity, 1.0);

    // Two draws sharing one NativeSurface keep independent per-draw state while tracking pushes.
    let sibling_a = SurfaceDraw::new(a.clone(), [0.0, 0.0, 40.0, 20.0]);
    let sibling_b = SurfaceDraw {
        fit: SurfaceFit::Fill,
        place: SurfacePlace::anchored(place::Align::End, place::Align::Start).with_unscaled(true),
        filter: ImageFilter::Nearest,
        clip: [4.0, 2.0, 36.0, 18.0],
        opacity: 0.4,
        ..SurfaceDraw::new(a.clone(), [40.0, 0.0, 40.0, 20.0])
    };
    assert_eq!(sibling_a.surface.key(), sibling_b.surface.key());
    assert_ne!(sibling_a.stamp(), sibling_b.stamp());
    let (sa0, sb0) = (sibling_a.stamp(), sibling_b.stamp());

    a.push_bytes(synthetic(16, 16, 1), 2).unwrap();
    assert_ne!(s0, base.stamp(), "push_bytes changes stamp");
    assert_ne!(
        sa0,
        sibling_a.stamp(),
        "push_bytes invalidates first shared draw"
    );
    assert_ne!(
        sb0,
        sibling_b.stamp(),
        "push_bytes invalidates second shared draw"
    );
}

#[cfg(target_pointer_width = "64")]
#[test]
fn native_surface_and_surface_draw_layout_sizes() {
    use std::mem::{align_of, size_of};
    assert_eq!(size_of::<NativeSurface>(), 8);
    assert_eq!(align_of::<NativeSurface>(), 8);
    assert_eq!(size_of::<Option<NativeSurface>>(), 8);
    assert_eq!(align_of::<Option<NativeSurface>>(), 8);
    assert_eq!(size_of::<SurfaceDraw>(), 88);
    assert_eq!(align_of::<SurfaceDraw>(), 8);
    assert_eq!(size_of::<SurfaceStamp>(), 88);
    assert_eq!(align_of::<SurfaceStamp>(), 8);

    let plain = SurfaceDraw::new(NativeSurface::new(), [0.0, 0.0, 16.0, 16.0]);
    let inv = plain.clone().with_invert_colors(true);
    assert!(!plain.invert_colors());
    assert!(inv.invert_colors());
    assert_eq!(inv.opacity.abs(), 1.0);
    assert_ne!(plain.stamp(), inv.stamp(), "invert_colors toggle must invalidate SurfaceStamp");
    assert_eq!(inv.with_invert_colors(false).stamp(), plain.stamp());
}

#[test]
fn native_surface_id_is_monotonic_shared_by_clones_and_never_reused_after_drop() {
    use std::collections::HashSet;
    use std::num::NonZeroU64;

    let first = NativeSurface::new();
    let first_clone = first.clone();
    let second = NativeSurface::default();
    let id1 = first.id();
    let id2 = second.id();
    assert_eq!(id1, first_clone.id(), "clones share the same NativeSurfaceId");
    assert!(id1.get() > 0 && id2.get() > 0);
    assert!(id1 < id2, "NativeSurfaceId must be strictly monotonic: {id1:?} vs {id2:?}");
    assert_eq!(NativeSurfaceId::from_non_zero(NonZeroU64::new(id1.get()).unwrap()), id1);
    assert_eq!(id1.to_string(), id1.get().to_string());
    assert!(!format!("{id1:?}").is_empty());

    let copied: NativeSurfaceId = id1;
    let mut seen = HashSet::from([copied, id2]);
    drop(first_clone);
    drop(first);
    drop(second);

    let mut prev = id2;
    for _ in 0..64 {
        let next = NativeSurface::new();
        let id = next.id();
        assert!(id > prev, "dropped NativeSurfaceId must not be reused: {id:?} <= {prev:?}");
        assert!(seen.insert(id), "duplicate NativeSurfaceId {id:?}");
        prev = id;
    }
}

#[test]
fn push_bytes_with_recycler_and_peak_nits_records_sanitized_peak_and_recycles() {
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recording(Mutex<Vec<[Vec<u8>; 2]>>);

    impl Recording {
        fn take(&self) -> Vec<[Vec<u8>; 2]> {
            std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()))
        }
    }

    impl PlaneRecycler for Recording {
        fn recycle(&self, planes: [Vec<u8>; 2]) {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).push(planes);
        }
    }

    let surface = NativeSurface::new();
    let recycler = Arc::new(Recording::default());
    let as_dyn = || Arc::clone(&recycler) as Arc<dyn PlaneRecycler>;

    let first = synthetic(8, 4, 1);
    let first_ptr = first.planes[0].as_ptr();
    let first_cap = first.planes[0].capacity();
    surface
        .push_bytes_with_recycler_and_peak_nits(first, 1, as_dyn(), 4000.0)
        .unwrap();
    let held = surface.latest().unwrap();
    assert_eq!(held.hdr_peak_nits, Some(4000.0));
    assert!(recycler.take().is_empty());

    // Non-finite and out-of-range peak values are sanitized identically to push_bytes_with_peak_nits.
    surface
        .push_bytes_with_recycler_and_peak_nits(synthetic(8, 4, 2), 2, as_dyn(), f32::NAN)
        .unwrap();
    assert_eq!(surface.latest().unwrap().hdr_peak_nits, Some(DEFAULT_HDR_PEAK_NITS));
    assert!(recycler.take().is_empty(), "held frame must defer recycling");

    drop(held);
    let returned = recycler.take();
    assert_eq!(returned.len(), 1);
    assert_eq!(returned[0][0].as_ptr(), first_ptr);
    assert_eq!(returned[0][0].capacity(), first_cap);

    surface
        .push_bytes_with_recycler_and_peak_nits(synthetic(8, 4, 3), 3, as_dyn(), 50_000.0)
        .unwrap();
    assert_eq!(surface.latest().unwrap().hdr_peak_nits, Some(PQ_PEAK_NITS));
    assert_eq!(recycler.take().len(), 1);

    surface
        .push_bytes_with_recycler_and_peak_nits(synthetic(8, 4, 4), 4, as_dyn(), 50.0)
        .unwrap();
    assert_eq!(surface.latest().unwrap().hdr_peak_nits, Some(SDR_REFERENCE_WHITE_NITS));
    assert_eq!(recycler.take().len(), 1);

    // Validation failure returns the rejected buffers immediately and leaves the latest frame intact.
    let bad_buf = vec![0_u8; 4];
    let bad_ptr = bad_buf.as_ptr();
    let bad = ByteFrame {
        width: 8,
        height: 8,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [bad_buf, Vec::new()],
    };
    assert!(surface.push_bytes_with_recycler_and_peak_nits(bad, 5, as_dyn(), 1000.0).is_err());
    let rejected = recycler.take();
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0][0].as_ptr(), bad_ptr);
    let current = surface.latest().unwrap();
    assert_eq!(current.id, 4);
    assert_eq!(current.hdr_peak_nits, Some(SDR_REFERENCE_WHITE_NITS));
    drop(current);

    surface.clear();
    assert_eq!(recycler.take().len(), 1);
}
