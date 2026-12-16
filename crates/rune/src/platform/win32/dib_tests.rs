use super::damage::{
    BlitPlan, CLIP_AREA_DEN, CLIP_AREA_NUM, LARGE_SKIP_CLIP_AREA_DEN, LARGE_SKIP_CLIP_AREA_NUM,
    LARGE_SKIP_MIN_PIXELS, MAX_CLIP_RECTS, PixelRect, plan_all, plan_damage,
};
use super::{
    cpu_dib_capacity, exceeds_dib_limit, for_each_visible_page, layered, validated_dib_spec,
};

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

    let mut clip_rgns = super::ClipRgnCache::default();
    // SAFETY: `dst` and `src` hold live DIB memory DCs and `bounds`/`rects` fit inside `w x h`.
    let outcome = unsafe { super::try_clipped_blit(dst.dc(), src.dc(), bounds, plan.rects(), &mut clip_rgns) };
    assert_eq!(outcome, super::ClipOutcome::Blitted, "clipped single BitBlt must succeed on memory DCs");

    // SAFETY: `GdiFlush` flushes batched GDI writes before reading DIB section memory.
    unsafe {
        GdiFlush();
    }

    // Verify the destination DC has no leftover application clip region after SelectClipRgn(null).
    // SAFETY: `CreateRectRgn` yields a probe `HRGN` for `GetClipRgn`, freed immediately after.
    let has_clip = unsafe {
        let probe = CreateRectRgn(0, 0, 1, 1);
        assert!(!probe.is_null());
        let res = GetClipRgn(dst.dc(), probe);
        DeleteObject(probe);
        res
    };
    assert_eq!(has_clip, 0, "SelectClipRgn(dst, null) must clear the temporary clip region");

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

    let mut clip_rgns = super::ClipRgnCache::default();
    // Empty clip rect slice fails region construction before BitBlt is called -> Fallback.
    // SAFETY: `dst` and `src` are live DIB memory DCs and `bounds` lies inside `w x h`.
    let setup_fail = unsafe { super::try_clipped_blit(dst.dc(), src.dc(), bounds, &[], &mut clip_rgns) };
    assert_eq!(setup_fail, super::ClipOutcome::Fallback);

    // Valid clip region on `dst` with an invalid null `src` DC lets clip setup succeed and causes
    // `BitBlt` itself to fail -> Failed (caller must not issue a second `BitBlt`).
    let rects = [
        PixelRect { x0: 0, y0: 0, x1: 8, y1: 8 },
        PixelRect { x0: 56, y0: 24, x1: 64, y1: 32 },
    ];
    // SAFETY: `dst` is a valid memory DC; passing a null `src` DC to GDI `BitBlt` with `SRCCOPY`
    // is rejected cleanly by GDI handle validation with return value 0.
    let blit_fail = unsafe {
        super::try_clipped_blit(dst.dc(), std::ptr::null_mut(), bounds, &rects, &mut clip_rgns)
    };
    assert_eq!(blit_fail, super::ClipOutcome::Failed);

    // Verify `ClipGuard` (`SelectClipRgn(dst, null)`) still cleared the clip region after `BitBlt` failure.
    // SAFETY: `CreateRectRgn` yields a probe `HRGN` for `GetClipRgn`, freed immediately after.
    let has_clip = unsafe {
        let probe = CreateRectRgn(0, 0, 1, 1);
        assert!(!probe.is_null());
        let res = GetClipRgn(dst.dc(), probe);
        DeleteObject(probe);
        res
    };
    assert_eq!(has_clip, 0, "SelectClipRgn(dst, null) must clear the clip region even when BitBlt fails");
}

#[test]
fn damage_raises_clip_threshold_to_eighty_five_percent_when_skipping_at_least_256_kib() {
    assert_eq!(
        (LARGE_SKIP_CLIP_AREA_NUM, LARGE_SKIP_CLIP_AREA_DEN, LARGE_SKIP_MIN_PIXELS),
        (17, 20, 65_536)
    );

    // Realistic 1920x1280 L-shaped scroll + top-left status update (~80.9% coverage, skips
    // 468,480 px ≈ 1.79 MiB >= 256 KiB): stays Clipped instead of blitting 9.75 MB.
    let scroll_and_badge =
        plan_damage(&[[0, 0, 300, 64], [300, 64, 1920, 1280]], (1920, 1280));
    assert!(matches!(scroll_and_badge, BlitPlan::Clipped { len: 2, .. }));
    assert_eq!(scroll_and_badge.covered_area(), 300 * 64 + 1620 * 1216);

    // Exact 85% boundary on a 1000x1000 bounding box (skips 150,000 px >= 65,536):
    // 850,000 / 1,000,000 falls back to Bounds; 849,000 / 1,000,000 stays Clipped.
    let at_85 = plan_damage(&[[0, 0, 500, 1000], [650, 0, 1000, 1000]], (1200, 1200));
    assert_eq!(at_85, BlitPlan::Bounds(PixelRect { x0: 0, y0: 0, x1: 1000, y1: 1000 }));

    let below_85 = plan_damage(&[[0, 0, 499, 1000], [650, 0, 1000, 1000]], (1200, 1200));
    assert!(matches!(below_85, BlitPlan::Clipped { len: 2, .. }));
    assert_eq!(below_85.covered_area(), 849_000);

    // Exact 256 KiB (65,536 px) skipped-pixel threshold at ~66.7% coverage (between 60% and 85%):
    // 65,535 clean pixels skipped stays on the 60% cutoff (-> Bounds), while 65,536 unlocks 85%
    // (-> Clipped).
    let shy_of_256k = plan_damage(&[[0, 0, 1, 1], [65_536, 0, 196_608, 1]], (200_000, 4));
    assert_eq!(shy_of_256k, BlitPlan::Bounds(PixelRect { x0: 0, y0: 0, x1: 196_608, y1: 1 }));

    let at_256k = plan_damage(&[[0, 0, 1, 1], [65_537, 0, 196_609, 1]], (200_000, 4));
    assert!(matches!(at_256k, BlitPlan::Clipped { len: 2, .. }));
    assert_eq!(at_256k.covered_area(), 131_073);
}

#[test]
fn present_state_machine_enforces_single_in_flight_and_incremental_sync_rules() {
    use super::sync::{FrontSync, PresentEffect, PresentEvent, PresentState, step_present};

    let mut state = PresentState::default();
    assert_eq!(state, PresentState::Idle { synced: None });

    let f1 = FrontSync { generation: 1, size: (1280, 800), stride: 2560 * 4 };
    let fx: Vec<_> = step_present(&mut state, PresentEvent::Submit { target: f1 }).into_iter().collect();
    assert_eq!(fx, vec![PresentEffect::SyncFull, PresentEffect::DispatchWorker]);
    assert_eq!(state, PresentState::Presenting { in_flight: f1 });

    // Completion transitions Presenting -> Idle while remembering synced generation.
    assert!(step_present(&mut state, PresentEvent::Completed { failed: false }).is_empty());
    assert_eq!(state, PresentState::Idle { synced: Some(f1) });

    // Next consecutive generation at matching (size, stride) uses incremental UploadPlan sync.
    let f2 = FrontSync { generation: 2, ..f1 };
    let fx: Vec<_> = step_present(&mut state, PresentEvent::Submit { target: f2 }).into_iter().collect();
    assert_eq!(fx, vec![PresentEffect::SyncIncremental, PresentEffect::DispatchWorker]);
    assert_eq!(state, PresentState::Presenting { in_flight: f2 });

    // Submitting while previous BitBlt is still in flight waits first, then syncs incrementally.
    let f3 = FrontSync { generation: 3, ..f1 };
    let fx: Vec<_> = step_present(&mut state, PresentEvent::Submit { target: f3 }).into_iter().collect();
    assert_eq!(
        fx,
        vec![PresentEffect::WaitWorker, PresentEffect::SyncIncremental, PresentEffect::DispatchWorker]
    );
    assert_eq!(state, PresentState::Presenting { in_flight: f3 });

    // Re-presenting identical (generation, size, stride) waits and skips RAM sync.
    let fx: Vec<_> = step_present(&mut state, PresentEvent::Submit { target: f3 }).into_iter().collect();
    assert_eq!(fx, vec![PresentEffect::WaitWorker, PresentEffect::DispatchWorker]);

    // Resize, stride change, or skipped generation forces a full client sync.
    let resized = FrontSync { generation: 4, size: (1440, 900), stride: f1.stride };
    let fx: Vec<_> = step_present(&mut state, PresentEvent::Submit { target: resized }).into_iter().collect();
    assert_eq!(fx, vec![PresentEffect::WaitWorker, PresentEffect::SyncFull, PresentEffect::DispatchWorker]);

    // Failed completion invalidates front sync so recovery always performs SyncFull.
    assert!(step_present(&mut state, PresentEvent::Completed { failed: true }).is_empty());
    assert_eq!(state, PresentState::Idle { synced: None });
    assert!(step_present(&mut state, PresentEvent::Completed { failed: false }).is_empty());

    let f5 = FrontSync { generation: 5, ..resized };
    let fx: Vec<_> = step_present(&mut state, PresentEvent::Submit { target: f5 }).into_iter().collect();
    assert_eq!(fx, vec![PresentEffect::SyncFull, PresentEffect::DispatchWorker]);

    // Drain preserves synced snapshot when invalidate_front is false, and clears it when true.
    let fx: Vec<_> = step_present(&mut state, PresentEvent::Drain { invalidate_front: false })
        .into_iter()
        .collect();
    assert_eq!(fx, vec![PresentEffect::WaitWorker]);
    assert_eq!(state, PresentState::Idle { synced: Some(f5) });

    // Non-consecutive generation (skipped intermediate sync-fallback frame) forces SyncFull.
    let f7 = FrontSync { generation: 7, ..resized };
    let fx: Vec<_> = step_present(&mut state, PresentEvent::Submit { target: f7 }).into_iter().collect();
    assert_eq!(fx, vec![PresentEffect::SyncFull, PresentEffect::DispatchWorker]);

    let fx: Vec<_> = step_present(&mut state, PresentEvent::Drain { invalidate_front: true })
        .into_iter()
        .collect();
    assert_eq!(fx, vec![PresentEffect::WaitWorker]);
    assert_eq!(state, PresentState::Idle { synced: None });
    assert!(step_present(&mut state, PresentEvent::Drain { invalidate_front: true }).is_empty());
}

fn fill_pattern(buf: &mut [u8], stride: usize, size: (u32, u32), seed: u32) {
    for y in 0..size.1 {
        for x in 0..size.0 {
            let off = y as usize * stride + x as usize * 4;
            let v = x.wrapping_mul(37).wrapping_add(y.wrapping_mul(131)).wrapping_add(seed);
            buf[off..off + 4].copy_from_slice(&[
                (v & 0xFF) as u8,
                ((v >> 8) & 0xFF) as u8,
                ((v >> 16) & 0xFF) as u8,
                0xFF,
            ]);
        }
    }
}

fn assert_active_eq_and_slack_preserved(
    front: &[u8],
    back: &[u8],
    stride: usize,
    size: (u32, u32),
    total_rows: u32,
    slack_sentinel: u8,
) {
    let row_bytes = size.0 as usize * 4;
    for y in 0..size.1 as usize {
        let off = y * stride;
        assert_eq!(
            &front[off..off + row_bytes],
            &back[off..off + row_bytes],
            "active row {y} diverged between front and back"
        );
        assert!(
            front[off + row_bytes..off + stride].iter().all(|&b| b == slack_sentinel),
            "slack columns on row {y} must remain untouched"
        );
    }
    for y in size.1 as usize..total_rows as usize {
        let off = y * stride;
        assert!(
            front[off..off + stride].iter().all(|&b| b == slack_sentinel),
            "slack row {y} must remain untouched"
        );
    }
}

#[test]
fn upload_plan_sync_front_matches_full_copy_byte_for_byte_across_scroll_directions_and_stride() {
    use super::sync::{sync_front_full, sync_front_incremental};
    use crate::render::cpu_boot::{ScrollBlit, UploadPlan};

    let (dib_w, dib_h) = (192u32, 128u32);
    let stride = dib_w as usize * 4;
    let size = (128u32, 96u32);
    let slack = 0xA5u8;

    let mut back = vec![0x5Au8; stride * dib_h as usize];
    let mut front = vec![slack; stride * dib_h as usize];
    fill_pattern(&mut back, stride, size, 1);
    assert!(sync_front_full(&mut front, &back, stride, size));
    assert_active_eq_and_slack_preserved(&front, &back, stride, size, dib_h, slack);

    // Helper: apply an exact reference blit + dirty upload strips onto `back`, then verify
    // `sync_front_incremental` produces byte-identical pixels on `front`.
    let mut check_case = |blit: ScrollBlit, uploads: &[[u32; 4]], seed: u32| {
        let prev_back = back.clone();
        let row_bytes = blit.width as usize * 4;
        for row in 0..blit.height as usize {
            let src = (blit.src_y as usize + row) * stride + blit.src_x as usize * 4;
            let dst = (blit.dst_y as usize + row) * stride + blit.dst_x as usize * 4;
            back[dst..dst + row_bytes].copy_from_slice(&prev_back[src..src + row_bytes]);
        }
        for &[x0, y0, x1, y1] in uploads {
            for y in y0..y1 {
                for x in x0..x1 {
                    let off = y as usize * stride + x as usize * 4;
                    let v = x.wrapping_mul(19).wrapping_add(y.wrapping_mul(73)).wrapping_add(seed);
                    back[off..off + 4].copy_from_slice(&[
                        (v & 0xFF) as u8,
                        ((v >> 8) & 0xFF) as u8,
                        ((v >> 16) & 0xFF) as u8,
                        0xFF,
                    ]);
                }
            }
        }
        let plan = UploadPlan { blit: Some(blit), uploads, present_rects: uploads };
        assert!(sync_front_incremental(&mut front, &back, stride, size, &plan));
        assert_active_eq_and_slack_preserved(&front, &back, stride, size, dib_h, slack);
    };

    // 1. Vertical scroll up (dst_y < src_y).
    check_case(
        ScrollBlit { src_x: 8, src_y: 24, dst_x: 8, dst_y: 8, width: 112, height: 72 },
        &[[8, 80, 120, 96]],
        10,
    );
    // 2. Vertical scroll down (dst_y > src_y).
    check_case(
        ScrollBlit { src_x: 8, src_y: 8, dst_x: 8, dst_y: 24, width: 112, height: 72 },
        &[[8, 8, 120, 24]],
        20,
    );
    // 3. Pure horizontal scroll left (overlapping intra-row copy_within).
    check_case(
        ScrollBlit { src_x: 24, src_y: 8, dst_x: 8, dst_y: 8, width: 96, height: 80 },
        &[[104, 8, 120, 88]],
        30,
    );
    // 4. Pure horizontal scroll right (overlapping intra-row copy_within).
    check_case(
        ScrollBlit { src_x: 8, src_y: 8, dst_x: 24, dst_y: 8, width: 96, height: 80 },
        &[[8, 8, 24, 88]],
        40,
    );
    // 5. 2D diagonal scroll up-left and down-right.
    check_case(
        ScrollBlit { src_x: 20, src_y: 20, dst_x: 8, dst_y: 8, width: 96, height: 68 },
        &[[104, 8, 116, 76], [8, 76, 116, 88]],
        50,
    );
    check_case(
        ScrollBlit { src_x: 8, src_y: 8, dst_x: 20, dst_y: 20, width: 96, height: 68 },
        &[[8, 8, 116, 20], [8, 20, 20, 88]],
        60,
    );

    // 6. Full-width contiguous stride (stride == size.0 * 4) vertical scroll up and down.
    let tight_size = (64u32, 64u32);
    let tight_stride = tight_size.0 as usize * 4;
    let mut tight_back = vec![0u8; tight_stride * tight_size.1 as usize];
    let mut tight_front = vec![0u8; tight_stride * tight_size.1 as usize];
    fill_pattern(&mut tight_back, tight_stride, tight_size, 99);
    assert!(sync_front_full(&mut tight_front, &tight_back, tight_stride, tight_size));
    assert_eq!(tight_front, tight_back);

    let blit_up = ScrollBlit { src_x: 0, src_y: 16, dst_x: 0, dst_y: 0, width: 64, height: 48 };
    tight_back.copy_within(16 * tight_stride..64 * tight_stride, 0);
    for y in 48..64 {
        for x in 0..64 {
            let off = y * tight_stride + x * 4;
            tight_back[off..off + 4].copy_from_slice(&[0x11, 0x22, 0x33, 0xFF]);
        }
    }
    let up_uploads = [[0, 48, 64, 64]];
    assert!(sync_front_incremental(
        &mut tight_front,
        &tight_back,
        tight_stride,
        tight_size,
        &UploadPlan { blit: Some(blit_up), uploads: &up_uploads, present_rects: &up_uploads },
    ));
    assert_eq!(tight_front, tight_back);

    // Invalid ScrollBlit falls back safely to full sync; undersized buffers return false.
    let bad_blit = ScrollBlit { src_x: 0, src_y: 0, dst_x: 0, dst_y: 0, width: 64, height: 64 };
    fill_pattern(&mut tight_back, tight_stride, tight_size, 777);
    assert!(sync_front_incremental(
        &mut tight_front,
        &tight_back,
        tight_stride,
        tight_size,
        &UploadPlan { blit: Some(bad_blit), uploads: &[], present_rects: &[] },
    ));
    assert_eq!(tight_front, tight_back);
    assert!(!sync_front_full(&mut tight_front[..16], &tight_back, tight_stride, tight_size));
}

#[test]
fn upload_plan_sync_front_matches_real_cpu_painter_multi_frame_scroll() {
    use super::sync::{sync_front_full, sync_front_incremental};
    use crate::pixels::ImageAtlas;
    use crate::render::cpu_boot::{CpuPainter, Scene, Target};
    use crate::render::{Instance, KIND_RECT, NO_CLIP};
    use crate::text::Atlas;

    let box_inst = |rect: [f32; 4], fill: [f32; 4], clip: [f32; 4]| Instance {
        rect,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade: [0; 4],
    };

    let size = (384u32, 320u32);
    let stride = 416usize * 4;
    let clip = [0.0, 32.0, 384.0, 320.0];
    let clear = [0.07, 0.08, 0.10, 1.0];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());

    let build_scene = |scroll_y: f32| -> Vec<Instance> {
        let mut out = vec![
            box_inst([0.0, 0.0, 384.0, 320.0], clear, NO_CLIP),
            box_inst([0.0, 0.0, 384.0, 32.0], [0.11, 0.13, 0.17, 1.0], NO_CLIP),
            box_inst([12.0, 8.0, 88.0, 16.0], [0.24, 0.56, 0.88, 1.0], NO_CLIP),
        ];
        for row in 0..48u32 {
            let y = 38.0 + row as f32 * 36.0 - scroll_y;
            let fill = [
                0.16 + ((row * 29) % 60) as f32 / 100.0,
                0.20 + ((row * 43) % 55) as f32 / 100.0,
                0.24 + ((row * 61) % 55) as f32 / 100.0,
                1.0,
            ];
            out.push(box_inst([8.0, y, 368.0, 28.0], fill, clip));
            let accent = [1.0 - fill[0], 0.35 + (row % 5) as f32 * 0.12, fill[1], 1.0];
            out.push(box_inst([18.0, y + 6.0, 44.0 + (row % 7) as f32 * 18.0, 12.0], accent, clip));
        }
        out
    };

    let mut painter = CpuPainter::new(2);
    let mut back = vec![0u8; stride * size.1 as usize];
    let mut front = vec![0xCCu8; stride * size.1 as usize];

    let mut scroll_y = 256.0f32;
    let first = build_scene(scroll_y);
    let p0 = painter
        .paint(
            &Scene::new(&first, &atlas, &images, size, clear).srgb_blend(true),
            &mut Target::with_stride(&mut back, size.0, size.1, stride),
        )
        .expect("initial paint");
    assert!(painter.upload_plan_for(&p0, size, stride).blit.is_none());
    assert!(sync_front_full(&mut front, &back, stride, size));
    assert_active_eq_and_slack_preserved(&front, &back, stride, size, size.1, 0xCC);

    let mut saw_scroll_blit = false;
    for step in 0..8u32 {
        scroll_y += if step < 4 { 16.0 } else { -16.0 };
        let insts = build_scene(scroll_y);
        let painted = painter
            .paint(
                &Scene::new(&insts, &atlas, &images, size, clear).srgb_blend(true),
                &mut Target::with_stride(&mut back, size.0, size.1, stride),
            )
            .expect("scroll paint");
        let plan = painter.upload_plan_for(&painted, size, stride);
        saw_scroll_blit |= plan.blit.is_some();
        assert!(sync_front_incremental(&mut front, &back, stride, size, &plan));
        assert_active_eq_and_slack_preserved(&front, &back, stride, size, size.1, 0xCC);
    }
    assert!(saw_scroll_blit, "expected at least one validated ScrollBlit across scroll steps");
}

#[cfg(target_os = "windows")]
#[test]
fn gdi_clip_rgn_cache_reuses_persistent_handles_across_frames() {
    use windows_sys::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, GdiFlush, GetClipRgn};

    let (w, h) = (128u32, 64u32);
    let mut src = super::Dib::new(w, h).expect("src DIB");
    let mut dst = super::Dib::new(w, h).expect("dst DIB");
    let mut cache = super::ClipRgnCache::default();
    assert_eq!(cache.handles(), (std::ptr::null_mut(), std::ptr::null_mut()));

    let frames: &[([[u32; 4]; 2], [u8; 4])] = &[
        ([[0, 0, 16, 16], [112, 48, 128, 64]], [0x11, 0x22, 0x33, 0xFF]),
        ([[16, 0, 32, 16], [96, 32, 112, 48]], [0x44, 0x55, 0x66, 0xFF]),
        ([[0, 48, 16, 64], [112, 0, 128, 16]], [0x77, 0x88, 0x99, 0xFF]),
    ];
    let bg = [0xEEu8, 0xDD, 0xCC, 0xFF];
    let mut first_handles = None;

    for (rects, color) in frames {
        for chunk in src.bytes().chunks_exact_mut(4) {
            chunk.copy_from_slice(color);
        }
        for chunk in dst.bytes().chunks_exact_mut(4) {
            chunk.copy_from_slice(&bg);
        }
        let plan = plan_damage(rects, (w, h));
        let BlitPlan::Clipped { bounds, .. } = plan else {
            panic!("expected Clipped plan, got {plan:?}");
        };
        // SAFETY: `dst` and `src` hold live DIB memory DCs and `bounds`/`rects` fit inside `w x h`.
        let outcome =
            unsafe { super::try_clipped_blit(dst.dc(), src.dc(), bounds, plan.rects(), &mut cache) };
        assert_eq!(outcome, super::ClipOutcome::Blitted);
        let handles = cache.handles();
        assert!(!handles.0.is_null() && !handles.1.is_null());
        if let Some(prev) = first_handles {
            assert_eq!(handles, prev, "ClipRgnCache must reuse its two persistent HRGNs across frames");
        } else {
            first_handles = Some(handles);
        }

        // SAFETY: flushes GDI before inspecting DIB bytes and destination clip state.
        let has_clip = unsafe {
            GdiFlush();
            let probe = CreateRectRgn(0, 0, 1, 1);
            assert!(!probe.is_null());
            let res = GetClipRgn(dst.dc(), probe);
            DeleteObject(probe);
            res
        };
        assert_eq!(has_clip, 0, "SelectClipRgn(dst, null) must leave zero clip region on dst");

        let stride = dst.stride();
        let bytes = dst.bytes();
        let in_rect = |x: u32, y: u32, r: [u32; 4]| x >= r[0] && x < r[2] && y >= r[1] && y < r[3];
        for y in 0..h {
            for x in 0..w {
                let off = y as usize * stride + x as usize * 4;
                let inside = in_rect(x, y, rects[0]) || in_rect(x, y, rects[1]);
                let want = if inside { color } else { &bg };
                assert_eq!(&bytes[off..off + 4], want, "pixel mismatch at ({x}, {y})");
            }
        }
    }
}

#[cfg(target_os = "windows")]
#[test]
fn gdi_detached_front_dib_lazily_binds_dc_and_copies_pixels() {
    use windows_sys::Win32::Graphics::Gdi::GdiFlush;

    let (w, h) = (64u32, 32u32);
    let mut front = super::Dib::new_detached(w, h).expect("detached front DIB");
    assert!(front.dc().is_null(), "detached front DIB must not create a memory DC on UI thread");
    let px = [0x12u8, 0x34, 0x56, 0xFF];
    for chunk in front.bytes().chunks_exact_mut(4) {
        chunk.copy_from_slice(&px);
    }
    let dc = front.ensure_dc().expect("lazy ensure_dc must succeed");
    assert!(!dc.is_null());
    assert_eq!(front.dc(), dc);

    let dst = super::Dib::new(w, h).expect("dst DIB");
    let bounds = PixelRect { x0: 0, y0: 0, x1: w, y1: h };
    // SAFETY: `dst.dc()` and `dc` are live memory DCs and `bounds` fits inside `w x h`.
    assert_ne!(unsafe { super::blit_rect(dst.dc(), dc, bounds) }, 0);
    // SAFETY: flushes GDI before reading `dst`'s mapped DIB pixels.
    unsafe {
        GdiFlush();
    }
    assert_eq!(dst.bytes_ref(), front.bytes_ref());
    front.detach_dc();
    assert!(front.dc().is_null(), "detach_dc must release the worker-owned memory DC cleanly");
}

#[test]
fn visible_pages_match_exact_display_window_matrix() {
    let cases = [
        (0usize, 1920 * 4, 680 * 4, 760, 1235, "1920x1080 / 680x760"),
        (0, 2560 * 4, 680 * 4, 760, 1140, "2560x1440 / 680x760"),
        (0, 3840 * 4, 1280 * 4, 800, 1600, "3840x2160 / 1280x800"),
        (0, 3840 * 4, 680 * 4, 760, 1140, "3840x2160 / 680x760"),
        (0, 3840 * 4, 390 * 4, 844, 1055, "3840x2160 / 390x844"),
        (0, 5120 * 4, 680 * 4, 760, 760, "5120x2880 / 680x760 aligned"),
        (2048, 5120 * 4, 680 * 4, 760, 1520, "5120x2880 / 680x760 +2048"),
        (0, 3840 * 4, 3840 * 4, 2160, 8100, "3840x2160 / 3840x2160 aligned"),
        (1, 3840 * 4, 3840 * 4, 2160, 8101, "3840x2160 / 3840x2160 unaligned"),
    ];
    for (base, stride, width, rows, expected, label) in cases {
        let mut count = 0usize;
        let mut prev: Option<usize> = None;
        for_each_visible_page(base, stride, width, rows, |off| {
            assert!(prev.is_none_or(|p| off > p), "{label}: offsets not strictly ascending");
            assert!(off / stride < rows && off % stride < width, "{label}: offset {off} out of rect");
            prev = Some(off);
            count += 1;
        });
        assert_eq!(count, expected, "{label}");
    }
}

#[test]
fn visible_pages_match_brute_force_oracle_and_guard_overflow() {
    use std::collections::BTreeSet;

    let collect = |base: usize, stride: usize, row_bytes: usize, rows: usize| {
        let mut out = Vec::new();
        for_each_visible_page(base, stride, row_bytes, rows, |off| out.push(off));
        out
    };

    assert!(collect(0, 0, 16, 4).is_empty());

    let bases = [0usize, 1, 4, 63, 2048, 4092, 4095];
    let strides = [1usize, 4, 16, 63, 256, 1024, 2048, 4095, 4096, 4097, 8192];
    for base in bases {
        for stride in strides {
            for row_bytes in [0, 1, 4, stride / 2, stride - 1, stride, stride + 7] {
                for rows in [0usize, 1, 2, 3, 5] {
                    let got = collect(base, stride, row_bytes, rows);
                    let width = row_bytes.min(stride);
                    let mut want = BTreeSet::new();
                    if width > 0 {
                        for y in 0..rows {
                            let lo = base + y * stride;
                            let hi = lo + width - 1;
                            for page in (lo / 4096)..=(hi / 4096) {
                                want.insert(page);
                            }
                        }
                    }
                    assert!(got.windows(2).all(|w| w[0] < w[1]));
                    for &off in &got {
                        assert!(off / stride < rows && off % stride < width);
                    }
                    let got_pages: Vec<usize> = got.iter().map(|&off| (base + off) / 4096).collect();
                    let want_pages: Vec<usize> = want.into_iter().collect();
                    assert_eq!(got_pages, want_pages, "base={base} stride={stride} w={row_bytes} r={rows}");
                }
            }
        }
    }

    // Overflow guards must stop cleanly without wrapping or panicking (including 32-bit `usize`).
    assert!(collect(0, 4096, 4096, usize::MAX).is_empty());
    assert!(collect(usize::MAX, 4096, 4096, usize::MAX).is_empty());
    assert!(collect(2, usize::MAX, usize::MAX, 1).is_empty());
    assert_eq!(collect(4, usize::MAX, 4, 2), vec![0]);
    assert_eq!(collect(0, usize::MAX, 4, 2), vec![0]);
    let over_half = (usize::MAX / 2) + 2;
    assert_eq!(collect(0, over_half, 4, 3), vec![0, over_half]);
}

#[cfg(all(target_os = "windows", feature = "cpu-boot"))]
#[test]
fn gdi_sparse_prefault_paints_blits_and_grows_in_place() {
    use crate::pixels::ImageAtlas;
    use crate::render::cpu_boot::{CpuPainter, Scene, Target};
    use crate::render::{Instance, KIND_RECT, NO_CLIP};
    use crate::text::Atlas;
    use windows_sys::Win32::Graphics::Gdi::GdiFlush;

    let rect_inst = |rect: [f32; 4], fill: [f32; 4]| Instance {
        rect,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };

    let (cap_w, cap_h) = (2048u32, 64u32);
    let dib = super::Dib::new(cap_w, cap_h).expect("2048x64 DIB");
    let mut dib = super::Prefault::start(dib, (160, 32)).take().expect("sparse prefault worker");
    assert_eq!(dib.size(), (cap_w, cap_h));
    let stride = dib.stride();
    let dst = super::Dib::new(cap_w, cap_h).expect("dst DIB");
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let clear = [0.08, 0.12, 0.18, 1.0];
    let mut painter = CpuPainter::new(1);

    let small = [
        rect_inst([0.0, 0.0, 160.0, 32.0], [0.16, 0.24, 0.36, 1.0]),
        rect_inst([12.0, 6.0, 120.0, 18.0], [0.85, 0.35, 0.20, 1.0]),
    ];
    let grown = [
        rect_inst([0.0, 0.0, 1400.0, 56.0], [0.10, 0.28, 0.22, 1.0]),
        rect_inst([12.0, 6.0, 120.0, 18.0], [0.85, 0.35, 0.20, 1.0]),
        rect_inst([960.0, 4.0, 420.0, 24.0], [0.25, 0.55, 0.92, 1.0]),
        rect_inst([40.0, 36.0, 1320.0, 16.0], [0.92, 0.78, 0.22, 1.0]),
    ];
    for (w, h, insts) in [(160u32, 32u32, small.as_slice()), (1400, 56, grown.as_slice())] {
        let scene = Scene::new(insts, &atlas, &images, (w, h), clear).srgb_blend(true);
        painter
            .paint(&scene, &mut Target::with_stride(dib.bytes(), w, h, stride))
            .expect("retained DIB paint");
        let bounds = PixelRect { x0: 0, y0: 0, x1: w, y1: h };
        // SAFETY: `dst.dc()` and `dib.dc()` are live memory DCs and `bounds` fits inside `2048x64`.
        assert_ne!(unsafe { super::blit_rect(dst.dc(), dib.dc(), bounds) }, 0);
        // SAFETY: flushes GDI before reading `dst`'s mapped DIB pixels.
        unsafe {
            GdiFlush();
        }

        let row_bytes = w as usize * 4;
        let mut oracle = vec![0u8; row_bytes * h as usize];
        CpuPainter::new(1)
            .paint(&scene, &mut Target::new(&mut oracle, w, h))
            .expect("fresh oracle paint");
        let dib_bytes = dib.bytes_ref();
        let dst_bytes = dst.bytes_ref();
        for y in 0..h as usize {
            let want = &oracle[y * row_bytes..(y + 1) * row_bytes];
            let off = y * stride;
            assert_eq!(&dib_bytes[off..off + row_bytes], want, "DIB mismatch at {w}x{h} row {y}");
            assert_eq!(&dst_bytes[off..off + row_bytes], want, "BitBlt mismatch at {w}x{h} row {y}");
        }
        assert_eq!(oracle[((h - 1) as usize * w as usize + (w - 1) as usize) * 4 + 3], 0xFF);
    }
}
