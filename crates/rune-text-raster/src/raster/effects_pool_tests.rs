use super::*;

const EMPTY_SFNT: [u8; 12] = [0x00, 0x01, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0];

fn build_rect_path(x0: f32, y0: f32, x1: f32, y1: f32) -> PathBuf {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y0);
    pb.line_to(x1, y1);
    pb.line_to(x0, y1);
    pb.close();
    pb.finish().expect("non-empty rectangle path")
}

fn build_curved_path(scale: f32) -> PathBuf {
    let mut pb = PathBuilder::new();
    pb.move_to(2.0 * scale, 1.5 * scale);
    pb.line_to(12.0 * scale, 2.0 * scale);
    pb.quad_to(14.0 * scale, 10.0 * scale, 6.0 * scale, 11.5 * scale);
    pb.close();
    pb.finish().expect("non-empty curved path")
}

fn unwrap_union_mask(res: UnionRaster) -> EffectMask {
    match res {
        UnionRaster::Mask(mask) => mask,
        UnionRaster::FallbackFill => panic!("expected union mask, got FallbackFill"),
        UnionRaster::Empty => panic!("expected union mask, got Empty"),
    }
}

#[test]
fn pooled_effect_raster_matches_fresh_scratch_without_residue() {
    shrink_idle_scratch();

    let small_src: Vec<u8> = (0..35usize).map(|i| ((i * 53 + 11) % 256) as u8).collect();
    let expected_small_blur = blur_alpha(&small_src, 7, 5, 1.25).expect("cold small blur");

    let large_src = vec![255u8; 64 * 64];
    let large_blur = blur_alpha(&large_src, 64, 64, 4.5).expect("large blur");
    assert!(!large_blur.0.is_empty());

    let got_small_blur = blur_alpha(&small_src, 7, 5, 1.25).expect("warm small blur");
    assert_eq!(got_small_blur, expected_small_blur);

    let small_fill = build_rect_path(1.0, 1.0, 9.5, 11.5);
    let large_curve = build_curved_path(4.0);

    let mut fresh_stroked = PathBuf::new();
    assert!(stroke_path_into(&small_fill, 2.5, &mut fresh_stroked));
    let expected_union = unwrap_union_mask(rasterize_union(
        &mut small_fill.clone(),
        &mut fresh_stroked.clone(),
        &mut Vec::new(),
    ));

    let mut reused_stroked = PathBuf::new();
    assert!(stroke_path_into(&large_curve, 5.0, &mut reused_stroked));
    assert!(stroke_path_into(&small_fill, 2.5, &mut reused_stroked));
    assert_eq!(reused_stroked, fresh_stroked);

    assert!(!stroke_path_into(&small_fill, 0.0, &mut reused_stroked));
    assert!(reused_stroked.verbs().is_empty());
    assert!(reused_stroked.points().is_empty());

    let mut poisoned_mask = vec![0xFEu8; 4096];
    let got_union = unwrap_union_mask(rasterize_union(
        &mut small_fill.clone(),
        &mut fresh_stroked,
        &mut poisoned_mask,
    ));
    assert_eq!(got_union, expected_union);

    let pooled_union = with_effect_scratch(|scratch| {
        scratch.path = large_curve;
        assert!(stroke_path_into(&scratch.path, 4.0, &mut scratch.stroked));
        let large_union = unwrap_union_mask(rasterize_union(
            &mut scratch.path,
            &mut scratch.stroked,
            &mut scratch.mask,
        ));
        assert!(!large_union.0.is_empty());

        scratch.path = small_fill;
        assert!(stroke_path_into(&scratch.path, 2.5, &mut scratch.stroked));
        unwrap_union_mask(rasterize_union(
            &mut scratch.path,
            &mut scratch.stroked,
            &mut scratch.mask,
        ))
    });
    assert_eq!(pooled_union, expected_union);

    shrink_idle_scratch();
}

#[test]
fn rasterize_union_preserves_fill_path_on_fallback_fill() {
    let mut fill = build_rect_path(2.0, 2.0, 12.0, 12.0);
    let mut expected_fill = fill.clone();
    let mut oversized_stroke = build_rect_path(0.0, 0.0, (MAX_EFFECT_DIM + 20) as f32, 10.0);
    let mut tmp = Vec::new();

    let res = rasterize_union(&mut fill, &mut oversized_stroke, &mut tmp);
    assert!(matches!(res, UnionRaster::FallbackFill));
    assert_eq!(fill, expected_fill);
    assert_eq!(rasterize_path(&mut fill), rasterize_path(&mut expected_fill));
}

#[test]
fn shrink_idle_scratch_releases_all_pooled_effect_buffers() {
    shrink_idle_scratch();
    let empty_font = FontRef::from_data(&EMPTY_SFNT).expect("valid empty SFNT header");

    let mut stroked = PathBuf::new();
    assert!(stroke_path_into(&build_rect_path(1.0, 1.0, 10.0, 10.0), 2.0, &mut stroked));
    let warmed = blur_alpha(&[200u8; 16], 4, 4, 1.5).expect("blur succeeds");
    assert!(!warmed.0.is_empty());

    with_effect_scratch(|s| {
        s.location.push(F2Dot14::from_raw(1234));
        s.builder.move_to(0.0, 0.0);
        s.builder.line_to(10.0, 10.0);
        s.path = build_rect_path(0.0, 0.0, 10.0, 10.0);
        assert!(!glyph_path(s, &empty_font, 7, 0, &[512], 1, 16.0, 0.0, 0.0, 0));
        assert!(s.path.verbs().is_empty());
        s.path = build_rect_path(0.0, 0.0, 10.0, 10.0);
        s.stroked = build_rect_path(0.0, 0.0, 12.0, 12.0);
        s.mask.resize(64, 1);
        s.tmp.reserve(MAX_BLUR_TMP_CAP * 4);
        s.accum.resize(16, 1.0);
    });

    EFFECT_SCRATCH.with(|cell| {
        let s = cell.borrow();
        assert!(s.location.is_empty() && s.location.capacity() > 0);
        assert!(s.builder.is_empty() && s.builder.heap_bytes() > 0);
        assert!(s.path.verbs().is_empty() && s.path.heap_bytes() > 0);
        assert!(s.stroked.verbs().is_empty() && s.stroked.heap_bytes() > 0);
        assert!(s.mask.is_empty() && s.mask.capacity() > 0);
        assert!(s.tmp.is_empty() && s.tmp.capacity() > 0 && s.tmp.capacity() < MAX_BLUR_TMP_CAP * 2);
        assert!(s.accum.is_empty() && s.accum.capacity() > 0);
    });

    shrink_idle_scratch();

    EFFECT_SCRATCH.with(|cell| {
        let s = cell.borrow();
        assert_eq!(s.glyph.allocated_bytes(), 0);
        assert_eq!(s.location.capacity(), 0);
        assert_eq!(s.builder.heap_bytes(), 0);
        assert_eq!(s.path.heap_bytes(), 0);
        assert_eq!(s.stroked.heap_bytes(), 0);
        assert_eq!(s.tmp.capacity(), 0);
        assert_eq!(s.accum.capacity(), 0);
        assert_eq!(s.mask.capacity(), 0);
    });
    EFFECT_STROKER.with(|cell| {
        assert_eq!(cell.borrow().heap_bytes(), 0);
    });
}

#[test]
fn reentrant_effect_scratch_and_blur_use_owned_fallback() {
    shrink_idle_scratch();
    let src: Vec<u8> = (0..24usize).map(|i| ((i * 37 + 7) % 256) as u8).collect();
    let expected = blur_alpha(&src, 6, 4, 1.5).expect("valid blur");

    EFFECT_SCRATCH.with(|cell| {
        let _held = cell.borrow_mut();
        let got = blur_alpha(&src, 6, 4, 1.5).expect("fallback blur");
        assert_eq!(got, expected);
        let fallback_len = with_effect_scratch(|s| {
            s.mask.resize(8, 3);
            s.mask.len()
        });
        assert_eq!(fallback_len, 8);
        shrink_idle_scratch();
    });

    shrink_idle_scratch();
}
