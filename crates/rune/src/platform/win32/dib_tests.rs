use super::damage::{
    BlitPlan, CLIP_AREA_DEN, CLIP_AREA_NUM, MAX_CLIP_RECTS, PixelRect, plan_all, plan_damage,
};
use super::{cpu_dib_capacity, exceeds_dib_limit, layered, validated_dib_spec};

#[test]
fn dib_dimension_validation_accepts_valid_sizes_and_rejects_above_max_layered_dim() {
    let max = layered::MAX_LAYERED_DIM;

    // Zero clamps up to 1x1, matching DibHeaderSpec::top_down_bgra.
    let (zero, zero_bytes) = validated_dib_spec(0, 0).expect("0x0 clamps to 1x1");
    assert_eq!(zero.dimensions(), (1, 1));
    assert_eq!(zero_bytes, 4);

    // Ordinary window and 4K display sizes match DibHeaderSpec exactly.
    for (w, h) in [(1, 1), (1280, 800), (3840, 2160), (max, 2160), (2160, max), (max, max)] {
        let (header, bytes) = validated_dib_spec(w, h).unwrap_or_else(|| panic!("{w}x{h} must fit"));
        assert_eq!(header.dimensions(), (w, h));
        assert_eq!(header.height, -(h as i32), "top-down DIB requires negative biHeight");
        assert_eq!(bytes, w as usize * h as usize * 4);
    }

    // Anything above MAX_LAYERED_DIM must return None instead of silently clamping the GDI
    // section header while recording unclamped width/height on Dib.
    for (w, h) in [
        (max + 1, 1),
        (1, max + 1),
        (max + 1, max + 1),
        (11520, 2160),
        (2160, 11520),
        (16384, 2160),
        (u32::MAX, 1),
        (1, u32::MAX),
        (u32::MAX, u32::MAX),
    ] {
        assert_eq!(validated_dib_spec(w, h), None, "{w}x{h} must be rejected");
    }
}

#[test]
fn cpu_dib_capacity_clamps_surround_display_while_letting_oversized_windows_fall_back() {
    let max = layered::MAX_LAYERED_DIM;

    // Normal window on a triple-4K Surround monitor (11520x2160): display clamps to 8192x2160 so
    // CPU boot still succeeds without exceeding MAX_LAYERED_DIM.
    let cap = cpu_dib_capacity((1280, 800), (11520, 2160));
    assert_eq!(cap, (max, 2160));
    assert!(validated_dib_spec(cap.0, cap.1).is_some());
    assert!(!exceeds_dib_limit((1280, 800)));

    // Vertical triple-4K stack (3840x10800) likewise clamps display height to 8192.
    let vcap = cpu_dib_capacity((1280, 800), (3840, 10800));
    assert_eq!(vcap, (3840, max));
    assert!(validated_dib_spec(vcap.0, vcap.1).is_some());

    // Normal displays <= 8192 stay bit-identical to dev.
    assert_eq!(cpu_dib_capacity((1280, 800), (2560, 1440)), (2560, 1440));
    assert_eq!(cpu_dib_capacity((1920, 1080), (0, 0)), (1920, 1080));

    // A window itself wider/taller than 8192 keeps its true size so Dib::new returns None and the
    // window escalates to GPU rendering instead of corrupting a clamped GDI section.
    let huge = cpu_dib_capacity((10000, 600), (11520, 2160));
    assert_eq!(huge, (10000, 2160));
    assert_eq!(validated_dib_spec(huge.0, huge.1), None);
    assert!(exceeds_dib_limit((10000, 600)));
    assert!(exceeds_dib_limit((600, 10000)));
}

#[test]
fn damage_opposite_corner_tiles_at_1080p_clip_to_point_two_percent_area() {
    let top_left = [0, 0, 64, 32];
    let bottom_right = [1856, 1048, 1920, 1080];
    let plan = plan_damage(&[bottom_right, top_left], (1920, 1080));

    let expected_bounds = PixelRect { x0: 0, y0: 0, x1: 1920, y1: 1080 };
    assert!(matches!(plan, BlitPlan::Clipped { len: 2, .. }));
    assert_eq!(plan.bounds(), Some(expected_bounds));
    assert_eq!(
        plan.rects(),
        &[
            PixelRect { x0: 0, y0: 0, x1: 64, y1: 32 },
            PixelRect { x0: 1856, y0: 1048, x1: 1920, y1: 1080 },
        ]
    );

    let bbox_area = expected_bounds.area();
    let clipped_area = plan.covered_area();
    assert_eq!(bbox_area, 1920 * 1080);
    assert_eq!(clipped_area, 2 * 64 * 32);
    // 4,096 / 2,073,600 ≈ 0.1975% (vs 100% bounding box).
    let ratio = clipped_area as f64 / bbox_area as f64;
    assert!(ratio > 0.0019 && ratio < 0.0021, "expected ~0.20% clipped area, got {ratio:.6}");
}

#[test]
fn damage_coalesces_overlaps_transitive_chains_and_exact_edges_without_bloating_l_shapes() {
    // Transitive overlap chain (A overlaps B, B overlaps C; inserted out of order) plus one
    // distant tile on the opposite edge.
    let a = [0, 0, 40, 40];
    let c = [60, 0, 100, 40];
    let b = [30, 0, 70, 40];
    let far = [1800, 1000, 1920, 1080];
    let plan = plan_damage(&[a, c, b, far], (1920, 1080));

    assert!(matches!(plan, BlitPlan::Clipped { len: 2, .. }));
    assert_eq!(
        plan.rects(),
        &[
            PixelRect { x0: 0, y0: 0, x1: 100, y1: 40 },
            PixelRect { x0: 1800, y0: 1000, x1: 1920, y1: 1080 },
        ]
    );

    // Exact shared-edge horizontal and vertical adjacency coalesce with zero waste.
    let exact_edge = plan_damage(
        &[
            [0, 0, 64, 32],
            [64, 0, 128, 32],
            [0, 32, 128, 64],
            [1856, 1048, 1920, 1080],
        ],
        (1920, 1080),
    );
    assert!(matches!(exact_edge, BlitPlan::Clipped { len: 2, .. }));
    assert_eq!(
        exact_edge.rects(),
        &[
            PixelRect { x0: 0, y0: 0, x1: 128, y1: 64 },
            PixelRect { x0: 1856, y0: 1048, x1: 1920, y1: 1080 },
        ]
    );

    // Partial-edge L-shape touches at x=64 but has mismatched height: must stay two disjoint rects
    // rather than inflating into [0, 0, 128, 1000].
    let l_shape = plan_damage(&[[0, 0, 64, 32], [64, 0, 128, 1000]], (1920, 1080));
    assert!(matches!(l_shape, BlitPlan::Clipped { len: 2, .. }));
    assert_eq!(l_shape.covered_area(), 64 * 32 + 64 * 1000);
}

#[test]
fn damage_respects_sixty_percent_area_cutoff_and_single_rect_fast_path() {
    assert_eq!((CLIP_AREA_NUM, CLIP_AREA_DEN), (3, 5));

    // Single dirty rect skips clip region setup and emits plain Bounds.
    let single = plan_damage(&[[10, 20, 74, 52]], (1920, 1080));
    assert_eq!(single, BlitPlan::Bounds(PixelRect { x0: 10, y0: 20, x1: 74, y1: 52 }));

    // Exact 60% of 100x100 bounding box (30*100 + 30*100 = 6000 / 10000) falls back to Bounds.
    let at_cutoff = plan_damage(&[[0, 0, 30, 100], [70, 0, 100, 100]], (200, 200));
    assert_eq!(at_cutoff, BlitPlan::Bounds(PixelRect { x0: 0, y0: 0, x1: 100, y1: 100 }));

    // Strictly below 60% (29*100 + 30*100 = 5900 / 10000 = 59%) uses Clipped.
    let below_cutoff = plan_damage(&[[0, 0, 29, 100], [70, 0, 100, 100]], (200, 200));
    assert!(matches!(below_cutoff, BlitPlan::Clipped { len: 2, .. }));
    assert_eq!(below_cutoff.covered_area(), 5900);
}

#[test]
fn damage_rect_cap_falls_back_to_full_union_bounds_while_coalescing_within_cap() {
    // Exactly MAX_CLIP_RECTS small disjoint tiles stay Clipped.
    let mut at_cap = Vec::new();
    for i in 0..MAX_CLIP_RECTS as u32 {
        let x = i * 200;
        let y = i * 100;
        at_cap.push([x, y, x + 32, y + 32]);
    }
    let clipped = plan_damage(&at_cap, (1920, 1080));
    assert!(matches!(clipped, BlitPlan::Clipped { len, .. } if len == MAX_CLIP_RECTS));
    assert_eq!(clipped.covered_area(), MAX_CLIP_RECTS as u64 * 32 * 32);

    // One additional disjoint rect exceeds MAX_CLIP_RECTS and falls back to Bounds, still
    // covering every rect including the overflow tail.
    let mut over_cap = at_cap.clone();
    over_cap.push([1800, 1000, 1900, 1060]);
    let fallback = plan_damage(&over_cap, (1920, 1080));
    assert_eq!(fallback, BlitPlan::Bounds(PixelRect { x0: 0, y0: 0, x1: 1900, y1: 1060 }));

    // More than MAX_CLIP_RECTS raw rects that coalesce down to <= MAX_CLIP_RECTS stay Clipped.
    let mut coalesced = at_cap;
    coalesced.push([16, 16, 48, 48]); // overlaps tile 0
    let still_clipped = plan_damage(&coalesced, (1920, 1080));
    assert!(matches!(still_clipped, BlitPlan::Clipped { len, .. } if len == MAX_CLIP_RECTS));
}

#[test]
fn damage_clamps_empty_inverted_and_out_of_bounds_rects_and_keeps_plan_all_intact() {
    assert_eq!(plan_damage(&[], (1920, 1080)), BlitPlan::Empty);
    assert_eq!(plan_damage(&[[0, 0, 64, 32]], (0, 1080)), BlitPlan::Empty);
    assert_eq!(plan_damage(&[[0, 0, 64, 32]], (1920, 0)), BlitPlan::Empty);
    assert_eq!(
        plan_damage(
            &[
                [100, 100, 100, 200],  // zero width
                [100, 200, 200, 100],  // inverted y
                [2000, 0, 2100, 100],  // outside right edge
                [0, 1200, 100, 1300],  // outside bottom edge
            ],
            (1920, 1080),
        ),
        BlitPlan::Empty
    );

    // Partially out-of-bounds rects clamp to client bounds while empty siblings are ignored.
    let clamped = plan_damage(
        &[
            [50, 50, 20, 80],         // inverted, dropped
            [0, 0, 64, 32],           // valid
            [1900, 1060, 2500, 1400], // clamped to [1900, 1060, 1920, 1080]
        ],
        (1920, 1080),
    );
    assert!(matches!(clamped, BlitPlan::Clipped { len: 2, .. }));
    assert_eq!(
        clamped.rects(),
        &[
            PixelRect { x0: 0, y0: 0, x1: 64, y1: 32 },
            PixelRect { x0: 1900, y0: 1060, x1: 1920, y1: 1080 },
        ]
    );
    assert_eq!(clamped.bounds(), Some(PixelRect { x0: 0, y0: 0, x1: 1920, y1: 1080 }));

    // Blit::All planning remains untouched for whole-window copies and skips zero dimensions.
    assert_eq!(plan_all((0, 1080)), BlitPlan::Empty);
    assert_eq!(plan_all((1920, 0)), BlitPlan::Empty);
    assert_eq!(plan_all((1920, 1080)), BlitPlan::Bounds(PixelRect { x0: 0, y0: 0, x1: 1920, y1: 1080 }));
}

#[cfg(target_os = "windows")]
#[test]
fn gdi_dib_new_rejects_oversized_dimensions_and_agrees_on_valid_buffer() {
    let max = layered::MAX_LAYERED_DIM;
    assert!(super::Dib::new(max + 1, 32).is_none());
    assert!(super::Dib::new(32, max + 1).is_none());
    assert!(super::Dib::new(11520, 2160).is_none());

    let mut dib = super::Dib::new(64, 32).expect("64x32 DIB");
    assert_eq!(dib.size(), (64, 32));
    assert_eq!(dib.stride(), 256);
    assert_eq!(dib.bytes().len(), 64 * 32 * 4);
}

#[cfg(target_os = "windows")]
#[test]
fn gdi_clipped_single_bitblt_copies_only_disjoint_rects_and_restores_dc() {
    use windows_sys::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, GdiFlush, GetClipRgn};

    let (w, h) = (128u32, 64u32);
    let mut src = super::Dib::new(w, h).expect("src DIB");
    let mut dst = super::Dib::new(w, h).expect("dst DIB");

    let src_px = [0x33u8, 0x22, 0x11, 0xFF];
    let dst_px = [0xCCu8, 0xBB, 0xAA, 0xFF];
    for chunk in src.bytes().chunks_exact_mut(4) {
        chunk.copy_from_slice(&src_px);
    }
    for chunk in dst.bytes().chunks_exact_mut(4) {
        chunk.copy_from_slice(&dst_px);
    }

    let r0 = [0, 0, 16, 16];
    let r1 = [112, 48, 128, 64];
    let plan = plan_damage(&[r0, r1], (w, h));
    let BlitPlan::Clipped { bounds, .. } = plan else {
        panic!("expected Clipped plan for opposite-corner rects, got {plan:?}");
    };

    // SAFETY: `dst` and `src` hold live DIB memory DCs and `bounds`/`rects` fit inside `w x h`.
    let outcome = unsafe { super::try_clipped_blit(dst.dc(), src.dc(), bounds, plan.rects()) };
    assert_eq!(outcome, super::ClipOutcome::Blitted, "clipped single BitBlt must succeed on memory DCs");

    // SAFETY: `GdiFlush` flushes batched GDI writes before reading DIB section memory.
    unsafe {
        GdiFlush();
    }

    // Verify the destination DC has no leftover application clip region after RestoreDC.
    // SAFETY: `CreateRectRgn` yields a probe `HRGN` for `GetClipRgn`, freed immediately after.
    let has_clip = unsafe {
        let probe = CreateRectRgn(0, 0, 1, 1);
        assert!(!probe.is_null());
        let res = GetClipRgn(dst.dc(), probe);
        DeleteObject(probe);
        res
    };
    assert_eq!(has_clip, 0, "RestoreDC must clear the temporary clip region");

    // Verify every pixel: inside r0 or r1 must equal src_px, everywhere else (including inside
    // the union bounding box) must remain untouched dst_px.
    let stride = dst.stride();
    let bytes = dst.bytes();
    for y in 0..h {
        for x in 0..w {
            let off = y as usize * stride + x as usize * 4;
            let got = &bytes[off..off + 4];
            let inside = (x < 16 && y < 16) || (x >= 112 && y >= 48);
            let want = if inside { &src_px } else { &dst_px };
            assert_eq!(got, want, "pixel mismatch at ({x}, {y}) (inside={inside})");
        }
    }
}

#[cfg(target_os = "windows")]
#[test]
fn gdi_try_clipped_blit_distinguishes_clip_setup_fallback_from_bitblt_failure() {
    use windows_sys::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, GetClipRgn};

    let (w, h) = (64u32, 32u32);
    let src = super::Dib::new(w, h).expect("src DIB");
    let dst = super::Dib::new(w, h).expect("dst DIB");
    let bounds = PixelRect { x0: 0, y0: 0, x1: w, y1: h };

    // Empty clip rect slice fails region construction before BitBlt is called -> Fallback.
    // SAFETY: `dst` and `src` are live DIB memory DCs and `bounds` lies inside `w x h`.
    let setup_fail = unsafe { super::try_clipped_blit(dst.dc(), src.dc(), bounds, &[]) };
    assert_eq!(setup_fail, super::ClipOutcome::Fallback);

    // Valid clip region on `dst` with an invalid null `src` DC lets clip setup succeed and causes
    // `BitBlt` itself to fail -> Failed (caller must not issue a second `BitBlt`).
    let rects = [
        PixelRect { x0: 0, y0: 0, x1: 8, y1: 8 },
        PixelRect { x0: 56, y0: 24, x1: 64, y1: 32 },
    ];
    // SAFETY: `dst` is a valid memory DC; passing a null `src` DC to GDI `BitBlt` with `SRCCOPY`
    // is rejected cleanly by GDI handle validation with return value 0.
    let blit_fail = unsafe { super::try_clipped_blit(dst.dc(), std::ptr::null_mut(), bounds, &rects) };
    assert_eq!(blit_fail, super::ClipOutcome::Failed);

    // Verify `RestoreDC` still cleared the temporary clip region after `BitBlt` failure.
    // SAFETY: `CreateRectRgn` yields a probe `HRGN` for `GetClipRgn`, freed immediately after.
    let has_clip = unsafe {
        let probe = CreateRectRgn(0, 0, 1, 1);
        assert!(!probe.is_null());
        let res = GetClipRgn(dst.dc(), probe);
        DeleteObject(probe);
        res
    };
    assert_eq!(has_clip, 0, "RestoreDC must clear the clip region even when BitBlt fails");
}
