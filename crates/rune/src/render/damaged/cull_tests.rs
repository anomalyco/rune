use super::*;
use crate::render::{KIND_RECT, LayerSpec, NO_CLIP};

fn rect_inst(rect: [f32; 4]) -> Instance {
    Instance {
        rect,
        radii: [0.0; 4],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

#[test]
fn patched_bounds_unions_overflowing_child_inside_layer_and_respects_clip() {
    let layer = Instance::begin_layer([10.0, 10.0, 16.0, 16.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() });
    let fill = rect_inst([10.0, 10.0, 16.0, 16.0]);
    let overflow = rect_inst([10.0, 10.0, 60.0, 16.0]);
    let insts = [layer, fill, overflow, Instance::end_layer()];

    let b = patched_bounds(&insts, 0, 200, 100);
    assert!(b[0] <= 10 && b[1] <= 10, "origin covered: {b:?}");
    assert!(b[2] >= 70 && b[3] >= 26, "overflowing child covered: {b:?}");

    let (rects, _, has_layer) = cycle_cull(&insts, &[0], (200, 100)).expect("cycle_cull");
    assert!(has_layer, "patched layer marks layers_reached");
    assert_eq!(rects.len(), 1);
    assert!(rects[0][0] + rects[0][2] >= 70, "damage rect covers overflowing child: {rects:?}");

    // Clipped layer bounds stay clamped to the layer's clip rectangle.
    let clipped = Instance::begin_layer([10.0, 10.0, 16.0, 16.0], [10.0, 10.0, 40.0, 26.0], LayerSpec { opacity: 0.5, ..Default::default() });
    let insts_clipped = [clipped, fill, overflow, Instance::end_layer()];
    let cb = patched_bounds(&insts_clipped, 0, 200, 100);
    assert!(cb[2] <= 40, "clipped layer stops at clip right edge: {cb:?}");
}

fn build_mixed_instances(count: usize) -> Vec<Instance> {
    let mut out = Vec::with_capacity(count);
    let mut i = 0;
    while i < count {
        if i % 37 == 5 && i + 3 < count {
            let x = ((i % 20) * 24) as f32;
            let y = ((i / 20) * 18) as f32;
            out.push(Instance::begin_layer([x, y, 20.0, 14.0], NO_CLIP, LayerSpec { opacity: 0.7, ..Default::default() }));
            out.push(rect_inst([x, y, 20.0, 14.0]));
            out.push(rect_inst([x + 6.0, y + 2.0, 18.0, 10.0]));
            out.push(Instance::end_layer());
            i += 4;
        } else {
            let x = ((i % 25) * 20) as f32;
            let y = ((i / 25) * 16) as f32;
            out.push(rect_inst([x, y, 14.0, 12.0]));
            i += 1;
        }
    }
    out
}

#[test]
fn units_into_matches_units_and_reuses_capacity() {
    let size = (640, 480);
    let mut scratch = Units::new();

    // Parity across 0, 1, 100, and 500 instances (including balanced layers).
    for &count in &[0usize, 1, 100, 500] {
        let insts = build_mixed_instances(count);
        let expected = units(&insts, size).expect("balanced units");
        units_into(&insts, size, &mut scratch).expect("units_into");
        assert_eq!(scratch, expected, "units_into mismatch for count={count}");
    }

    // After warming up on 500 instances, capacity stays steady across consecutive calls.
    let warmed_cap = scratch.capacity();
    assert!(warmed_cap >= scratch.len() && warmed_cap > 0);
    for &count in &[500usize, 100, 1, 0, 500, 250, 500] {
        let insts = build_mixed_instances(count);
        let expected = units(&insts, size).expect("balanced units");
        units_into(&insts, size, &mut scratch).expect("units_into reuse");
        assert_eq!(scratch, expected, "reuse mismatch for count={count}");
        assert_eq!(scratch.capacity(), warmed_cap, "unexpected realloc for count={count}");
    }

    // Unbalanced layer returns Err("open layer"), clears output, and preserves capacity.
    let unbalanced = [
        Instance::begin_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP, LayerSpec::default()),
        rect_inst([0.0, 0.0, 10.0, 10.0]),
    ];
    assert_eq!(units_into(&unbalanced, size, &mut scratch), Err("open layer"));
    assert!(scratch.is_empty(), "error clears partial output");
    assert_eq!(scratch.capacity(), warmed_cap, "error preserves capacity");
}

#[test]
fn cull_runs_into_and_scratch_match_cull_runs_and_recycle_allocations() {
    let size = (640, 480);
    let insts = build_mixed_instances(500);
    let u = units(&insts, size).expect("units");
    let rect_sets: &[&[[i32; 4]]] = &[
        &[[0, 0, 40, 32]],
        &[[0, 0, 40, 32], [200, 80, 260, 120], [400, 160, 480, 220], [100, 260, 180, 310]],
        &[[200, 80, 260, 120]],
        &[[0, 0, 60, 40], [320, 120, 400, 200], [40, 220, 120, 280]],
    ];
    let always = [3u32, 120, 410];

    let mut runs = Runs::new();
    let mut spare = Runs::new();
    for (step, rects) in rect_sets.iter().enumerate() {
        let (_, expected_runs, expected_layers) = cull_runs(&insts, &u, rects, &always);
        let got_layers = cull_runs_into(&insts, &u, rects, &always, &mut runs, &mut spare);
        assert_eq!(got_layers, expected_layers, "step {step}: layers flag mismatch");
        assert_eq!(runs, *expected_runs, "step {step}: runs mismatch");
        assert!(spare.len() <= MAX_RECTS, "spare stays bounded by MAX_RECTS");
    }

    // CullScratch reuses the same unique Arc<Runs> once stashed and never mutates a shared Arc.
    let mut scratch = CullScratch::default();
    let mut active: Option<std::sync::Arc<Runs>> = None;
    let rects = &[[0, 0, 80, 60], [240, 120, 320, 180]];

    let (first, l1) = scratch.cull_instances(&mut active, &insts, size, rects).expect("first cull");
    let (_, exp, exp_l) = cull_runs(&insts, &u, rects, &[]);
    assert_eq!(l1, exp_l);
    assert_eq!(*first, *exp);
    let first_ptr = std::sync::Arc::as_ptr(&first);
    let units_cap = scratch.units.capacity();
    assert!(units_cap > 0);
    scratch.stash_runs(Some(first));

    let (second, _) = scratch.cull_instances(&mut active, &insts, size, rects).expect("second cull");
    assert_eq!(std::sync::Arc::as_ptr(&second), first_ptr, "unique runs Arc reused");
    assert_eq!(scratch.units.capacity(), units_cap, "units_scratch capacity stays steady");

    // Holding a clone keeps the Arc shared, so the next cull allocates instead of mutating it.
    let held_clone = std::sync::Arc::clone(&second);
    let held_snapshot = (*held_clone).clone();
    active = Some(second);
    let (third, _) = scratch.cull_instances(&mut active, &insts, size, &[[400, 200, 460, 250]]).expect("third cull");
    assert!(!std::sync::Arc::ptr_eq(&third, &held_clone), "shared Arc must never be mutated");
    assert_eq!(*held_clone, held_snapshot, "shared clone contents untouched");

    // Oversized spike trims back down on smaller frame, and clear_and_shrink releases all capacity.
    scratch.units.reserve(CullScratch::UNITS_TRIM_CAP + 4096);
    let spiked_cap = scratch.units.capacity();
    assert!(spiked_cap > CullScratch::UNITS_TRIM_CAP);
    let trimmed = scratch.cull_instances(&mut active, &insts[..10], size, &[[0, 0, 20, 20]]).expect("trimmed");
    drop(trimmed);
    assert!(scratch.units.capacity() < spiked_cap && scratch.units.capacity() <= 2048, "spiked units_scratch trims back down");

    scratch.stash_runs(Some(third));
    scratch.clear_and_shrink();
    assert_eq!(scratch.units.capacity(), 0);
    assert!(scratch.runs.is_none());
    assert_eq!(scratch.spare.capacity(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn arm_damage_culled_matches_cull_runs_and_reuses_scratch_capacity() {
    use super::super::{Gpu, KeptDraw, OFFSCREEN_FORMAT, Renderer};

    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (640, 480);
    let clear = [0.1, 0.1, 0.1, 1.0];
    let insts = build_mixed_instances(500);
    let mut rt = crate::Runtime::new((), |_: &(), _| crate::el().size(1.0, 1.0), (1.0, 1.0), crate::Env::default());
    rt.frame(0.0);

    let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("cull-scratch-target"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.core_mut().text.atlas, &insts, size);

    let rects_u32 = [[0u32, 0, 64, 48], [240, 120, 80, 64]];
    let rects_i32 = [[0i32, 0, 64, 48], [240, 120, 320, 184]];
    let expected_units = units(&insts, size).expect("units");
    let (_, expected_runs, expected_layers) = cull_runs(&insts, &expected_units, &rects_i32, &[]);

    // Frame 0 primes directly without allocating retained texture; frame 1 allocates & catches up whole.
    for _ in 0..2 {
        renderer.arm_damage_culled(&gpu.device, &gpu.queue, &insts, &rects_u32, clear, size, OFFSCREEN_FORMAT, true);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &view, clear);
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Whole));
        renderer.submit(&gpu.queue, enc);
    }
    renderer.arm_damage_culled(&gpu.device, &gpu.queue, &insts, &rects_u32, clear, size, OFFSCREEN_FORMAT, true);
    let (units_cap, armed_cap, runs_ptr) = {
        let d = renderer.lock_damage();
        let r = d.runs.as_ref().expect("runs armed");
        assert_eq!(**r, *expected_runs);
        assert_eq!(d.layers_reached, expected_layers);
        (d.scratch.units.capacity(), d.armed.capacity(), std::sync::Arc::as_ptr(r))
    };
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &view, clear);
    assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Partial));
    renderer.submit(&gpu.queue, enc);

    // Frames 2..=5: partial draws reuse units_scratch, armed, and runs Arc without reallocating.
    for frame in 2..=5 {
        renderer.arm_damage_culled(&gpu.device, &gpu.queue, &insts, &rects_u32, clear, size, OFFSCREEN_FORMAT, true);
        {
            let d = renderer.lock_damage();
            let r = d.runs.as_ref().expect("runs armed");
            assert_eq!(**r, *expected_runs, "frame {frame}: runs parity");
            assert_eq!(d.scratch.units.capacity(), units_cap, "frame {frame}: units_scratch cap steady");
            assert_eq!(d.armed.capacity(), armed_cap, "frame {frame}: armed cap steady");
            assert_eq!(std::sync::Arc::as_ptr(r), runs_ptr, "frame {frame}: runs Arc reused");
        }
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &view, clear);
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Partial), "frame {frame}: partial draw");
        renderer.submit(&gpu.queue, enc);
    }

    renderer.release_damage_retained();
    let d = renderer.lock_damage();
    assert_eq!(d.scratch.units.capacity(), 0);
    assert_eq!(d.armed.capacity(), 0);
    assert!(d.scratch.runs.is_none());
}

fn pop_last_two_area(mut rects: Vec<[i32; 4]>, max: usize) -> u128 {
    while rects.len() > max {
        let (Some(a), Some(b)) = (rects.pop(), rects.pop()) else { break };
        rects.push(rect_union(a, b));
    }
    rects.iter().map(|r| u128::from(rect_area(r))).sum()
}

fn assert_all_covered(inputs: &[[i32; 4]], outputs: &[[i32; 4]], size: (u32, u32)) {
    let w = size.0.min(i32::MAX as u32) as i32;
    let h = size.1.min(i32::MAX as u32) as i32;
    assert!(outputs.len() <= MAX_RECTS, "expected <= {MAX_RECTS} rects, got {}", outputs.len());
    for &o in outputs {
        assert!(!rect_empty(&o), "output rect must be non-empty: {o:?}");
        assert!(o[0] >= 0 && o[1] >= 0 && o[2] <= w && o[3] <= h, "output rect out of bounds {size:?}: {o:?}");
    }
    for &b in inputs {
        if rect_empty(&b) || w == 0 || h == 0 {
            continue;
        }
        let padded = [
            b[0].saturating_sub(2).max(0),
            b[1].saturating_sub(2).max(0),
            b[2].saturating_add(2).min(w),
            b[3].saturating_add(2).min(h),
        ];
        if rect_empty(&padded) {
            continue;
        }
        assert!(
            outputs.iter().any(|o| rect_contains(o, &padded)),
            "padded input rect {padded:?} (from {b:?}) not covered by outputs {outputs:?}",
        );
    }
}

#[test]
fn gather_bounds_keeps_up_to_max_rects_disjoint_indicators_separate() {
    assert_eq!(MAX_RECTS, 8);
    let size = (3840, 2160);
    let indicators = [
        [20, 20, 40, 40],       // sidebar spinner
        [600, 20, 620, 40],     // tab spinner
        [1800, 20, 1840, 40],   // titlebar status
        [3760, 20, 3820, 40],   // clock
        [400, 1000, 404, 1020], // caret
        [1900, 900, 2100, 940], // streaming pane line
        [20, 2100, 120, 2140],  // statusbar left
        [3700, 2100, 3820, 2140], // statusbar right
    ];
    for count in 1..=MAX_RECTS {
        let slice = &indicators[..count];
        let out = gather_bounds(slice.iter().copied(), size);
        assert_eq!(out.len(), count, "expected {count} disjoint rects without merging: {out:?}");
        assert_all_covered(slice, &out, size);
    }
}

#[test]
fn gather_bounds_min_waste_merges_adjacent_pairs_over_opposite_corners() {
    let size = (3840, 2160);
    // 10 disjoint 20x20 rects: two nearby horizontal pairs (16 px padded gap > 8 px near threshold),
    // four mid-screen indicators, and opposite 4K corners placed LAST to trigger worst-case pop-last-two.
    let inputs = [
        [100, 100, 120, 120],
        [140, 100, 160, 120],
        [100, 500, 120, 520],
        [140, 500, 160, 520],
        [900, 300, 920, 320],
        [1900, 700, 1920, 720],
        [2800, 1200, 2820, 1220],
        [1200, 1800, 1220, 1820],
        [10, 10, 30, 30],
        [3800, 2120, 3820, 2140],
    ];
    let padded: Vec<[i32; 4]> = inputs.iter().map(|b| [b[0] - 2, b[1] - 2, b[2] + 2, b[3] + 2]).collect();
    let naive_area = pop_last_two_area(padded, MAX_RECTS);

    let out = gather_bounds(inputs.iter().copied(), size);
    assert_eq!(out.len(), MAX_RECTS);
    assert_all_covered(&inputs, &out, size);

    // Both adjacent pairs merged tightly; opposite 4K corners stayed untouched.
    assert!(out.contains(&[98, 98, 162, 122]), "first adjacent pair must merge: {out:?}");
    assert!(out.contains(&[98, 498, 162, 522]), "second adjacent pair must merge: {out:?}");
    assert!(out.contains(&[8, 8, 32, 32]), "top-left corner must stay separate: {out:?}");
    assert!(out.contains(&[3798, 2118, 3822, 2142]), "bottom-right corner must stay separate: {out:?}");

    let merged_area: u128 = out.iter().map(|r| u128::from(rect_area(r))).sum();
    assert_eq!(merged_area, 6 * (24 * 24) + 2 * (64 * 24));
    assert!(
        merged_area * 1000 < naive_area,
        "min-waste area ({merged_area}) must be orders of magnitude smaller than pop-last-two ({naive_area})",
    );

    // Same merge result regardless of whether opposite corners appear first instead of last.
    let mut reversed = inputs;
    reversed.reverse();
    let out_rev = gather_bounds(reversed.iter().copied(), size);
    let rev_area: u128 = out_rev.iter().map(|r| u128::from(rect_area(r))).sum();
    assert_eq!(rev_area, merged_area);
    assert_all_covered(&reversed, &out_rev, size);
}

#[test]
fn gather_bounds_deterministic_fuzz_always_covers_every_pixel_and_beats_or_ties_pop_last_two() {
    let size = (2560, 1440);
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        seed >> 33
    };
    let mut strictly_better = 0usize;
    for case in 0..40usize {
        let count = (case % 30) + 1;
        let mut inputs = Vec::with_capacity(count);
        for _ in 0..count {
            let x = (next() % (size.0 as u64 - 40)) as i32;
            let y = (next() % (size.1 as u64 - 40)) as i32;
            let w = (next() % 36 + 4) as i32;
            let h = (next() % 36 + 4) as i32;
            inputs.push([x, y, x + w, y + h]);
        }
        let mut pre = Vec::new();
        for &b in &inputs {
            let padded = [(b[0] - 2).max(0), (b[1] - 2).max(0), (b[2] + 2).min(size.0 as i32), (b[3] + 2).min(size.1 as i32)];
            push_near_rect(&mut pre, padded);
        }
        let out = gather_bounds(inputs.iter().copied(), size);
        assert_all_covered(&inputs, &out, size);
        if pre.len() > MAX_RECTS {
            let got: u128 = out.iter().map(|r| u128::from(rect_area(r))).sum();
            let naive = pop_last_two_area(pre, MAX_RECTS);
            if got < naive {
                strictly_better += 1;
            }
        }
    }
    assert!(strictly_better >= 15, "min-waste should beat pop-last-two on most overflow cases, got {strictly_better}");
}

#[test]
fn gather_bounds_and_merge_min_waste_handle_degenerate_overlapping_duplicate_and_contained_rects() {
    // Empty sizes and empty iterators produce no rects.
    assert!(gather_bounds(std::iter::empty(), (800, 600)).is_empty());
    assert!(gather_bounds([[10, 10, 20, 20]].into_iter(), (0, 600)).is_empty());
    assert!(gather_bounds([[10, 10, 20, 20]].into_iter(), (800, 0)).is_empty());

    // Zero-area, inverted, and fully off-screen rects are skipped; edge bleed inside 2 px pad is kept.
    let mixed = [
        [10, 10, 10, 20],     // zero width
        [10, 20, 30, 20],     // zero height
        [30, 10, 10, 20],     // inverted x
        [10, 30, 20, 10],     // inverted y
        [-100, -100, -50, -50], // fully left/above
        [120, 10, 150, 30],   // fully right of 100x100 viewport
        [10, 120, 30, 150],   // fully below 100x100 viewport
        [-5, 10, -1, 20],     // 1 px left of viewport -> +2 pad enters [0, 8, 1, 22]
        [40, 40, 60, 60],     // duplicate #1
        [40, 40, 60, 60],     // duplicate #2
        [45, 45, 55, 55],     // strictly contained
        [52, 42, 70, 58],     // overlapping
    ];
    let out = gather_bounds(mixed.iter().copied(), (100, 100));
    assert_eq!(out.len(), 2, "expected edge bleed + coalesced overlapping cluster: {out:?}");
    assert!(out.contains(&[0, 8, 1, 22]));
    assert!(out.contains(&[38, 38, 72, 62]));
    assert_all_covered(&mixed, &out, (100, 100));

    // Direct merge_min_waste: negative waste prefers duplicate/overlapping/contained pairs over disjoint ones,
    // and absorbs a 3rd identical rect at zero extra area so disjoint rects stay untouched.
    let mut rects = vec![
        [0, 0, 20, 20],
        [0, 0, 20, 20], // duplicate #1 (waste = -400)
        [0, 0, 20, 20], // duplicate #2 (absorbed for free by retain)
        [100, 0, 120, 20],
        [200, 0, 220, 20],
        [10, 10, 10, 10], // empty (dropped)
    ];
    merge_min_waste(&mut rects, 3);
    assert_eq!(rects.len(), 3);
    assert!(rects.contains(&[0, 0, 20, 20]));
    assert!(rects.contains(&[100, 0, 120, 20]));
    assert!(rects.contains(&[200, 0, 220, 20]));

    // Tie-breaking: equal zero waste prefers the smaller union box.
    let mut ties = vec![
        [0, 0, 100, 20],
        [100, 0, 200, 20], // touching, waste = 0, union area = 4000
        [0, 100, 10, 110],
        [10, 100, 20, 110], // touching, waste = 0, union area = 200 (wins tie)
    ];
    merge_min_waste(&mut ties, 3);
    assert_eq!(ties.len(), 3);
    assert!(ties.contains(&[0, 100, 20, 110]), "smaller zero-waste pair should merge first: {ties:?}");

    // max == 1 collapses to exact bounding box; max == 0 clears.
    let mut one = vec![[10, 20, 30, 40], [100, 5, 120, 80], [50, 50, 60, 60]];
    merge_min_waste(&mut one, 1);
    assert_eq!(one, vec![[10, 5, 120, 80]]);
    merge_min_waste(&mut one, 0);
    assert!(one.is_empty());
}

#[test]
fn gather_bounds_and_merge_min_waste_avoid_u32_and_i32_area_overflow() {
    // 100_000 x 100_000 union = 10_000_000_000 > u32::MAX (4_294_967_295).
    // With u32/i32 multiplication, the opposite-corner union wraps and could falsely beat nearby pairs.
    let big = (100_000u32, 100_000u32);
    let mut inputs = vec![
        [1_000, 1_000, 1_020, 1_020],
        [1_060, 1_000, 1_080, 1_020], // nearby pair: padded gap 36 px, waste = 36 * 24 = 864
        [20_000, 20_000, 20_020, 20_020],
        [40_000, 20_000, 40_020, 20_020],
        [60_000, 20_000, 60_020, 20_020],
        [20_000, 60_000, 20_020, 60_020],
        [40_000, 60_000, 40_020, 60_020],
        [0, 0, 20, 20],
        [99_980, 99_980, 100_000, 100_000],
    ];
    let out = gather_bounds(inputs.iter().copied(), big);
    assert_eq!(out.len(), MAX_RECTS);
    assert!(out.contains(&[998, 998, 1_082, 1_022]), "nearby pair must win on >u32::MAX canvas: {out:?}");
    assert!(out.contains(&[0, 0, 22, 22]));
    assert!(out.contains(&[99_978, 99_978, 100_000, 100_000]));
    assert_all_covered(&inputs, &out, big);

    // Full-range signed i32 rects: area = (u32::MAX)^2 fits in u64, and area(a) + area(b) > u64::MAX
    // is handled cleanly in i128 without panic or saturation bugs.
    let full = [i32::MIN, i32::MIN, i32::MAX, i32::MAX];
    assert_eq!(rect_area(&full), u64::from(u32::MAX) * u64::from(u32::MAX));
    let mut extreme = vec![full, full, [0, 0, 10, 10]];
    merge_min_waste(&mut extreme, 1);
    assert_eq!(extreme, vec![full]);

    // Coordinates near i32::MAX and u32::MAX size never wrap/panic on +2 pad or +8 proximity check.
    inputs.clear();
    inputs.push([i32::MAX - 20, 0, i32::MAX - 10, 10]);
    inputs.push([i32::MAX - 5, 0, i32::MAX, 10]);
    inputs.push([i32::MIN, i32::MIN, i32::MIN + 10, i32::MIN + 10]); // far off-screen
    let clamped = gather_bounds(inputs.iter().copied(), (u32::MAX, u32::MAX));
    assert_eq!(clamped, vec![[i32::MAX - 22, 0, i32::MAX, 12]]);
    assert_all_covered(&inputs, &clamped, (u32::MAX, u32::MAX));
}

#[test]
fn gather_bounds_and_merge_min_waste_prebin_1000_disjoint_rects_with_full_coverage() {
    // 40 x 25 = 1,000 disjoint 10x10 rects spaced 100 px apart (> 8 px near threshold after +2 pad).
    let size = (4000u32, 2500u32);
    let mut grid = Vec::with_capacity(1000);
    for row in 0..25i32 {
        for col in 0..40i32 {
            let x = col * 100 + 10;
            let y = row * 100 + 10;
            grid.push([x, y, x + 10, y + 10]);
        }
    }
    let out = gather_bounds(grid.iter().copied(), size);
    assert!(!out.is_empty() && out.len() <= MAX_RECTS, "expected 1..={MAX_RECTS} rects, got {}", out.len());
    assert_all_covered(&grid, &out, size);

    // Direct merge_min_waste with negative & full-range [i32::MIN, i32::MAX] coords (> 64 rects),
    // including a huge rect spanning all cells: zero overflow and 100% coverage.
    let mut extreme = Vec::with_capacity(81);
    for i in 0..80i64 {
        let x = (i64::from(i32::MIN) + i * 50_000_000) as i32;
        let y = (-1_000_000 + i * 25_000) as i32;
        extreme.push([x, y, x + 100, y + 100]);
    }
    extreme.push([i32::MIN, i32::MIN, i32::MAX, i32::MAX]);
    let extreme_inputs = extreme.clone();
    merge_min_waste(&mut extreme, MAX_RECTS);
    assert!(extreme.len() <= MAX_RECTS);
    for r in &extreme_inputs {
        assert!(extreme.iter().any(|o| rect_contains(o, r)), "missed extreme rect {r:?}");
    }

    // Collinear vertical column (1-px wide shared x span) + max >= 64 preservation check.
    let mut col_rects: Vec<[i32; 4]> = (0..80i32).map(|i| [42, i * 30, 43, i * 30 + 10]).collect();
    let col_inputs = col_rects.clone();
    merge_min_waste(&mut col_rects, 80);
    assert_eq!(col_rects.len(), 80, "must not pre-bin when len <= max");
    merge_min_waste(&mut col_rects, 64);
    assert!(col_rects.len() <= 64);
    for r in &col_inputs {
        assert!(col_rects.iter().any(|o| rect_contains(o, r)), "missed collinear rect {r:?}");
    }
    merge_min_waste(&mut col_rects, MAX_RECTS);
    assert!(col_rects.len() <= MAX_RECTS);
    for r in &col_inputs {
        assert!(col_rects.iter().any(|o| rect_contains(o, r)), "missed collinear rect after cap {r:?}");
    }
}

/// Reference O(rects * units) culling implementation matching the pre-optimization contract
/// (using `i64` for the 1 px pad so extreme `i32` bounds can be verified without overflow).
fn naive_cull_runs(
    instances: &[Instance],
    units: &[(std::ops::Range<u32>, [i32; 4])],
    rects: &[[i32; 4]],
    always: &[u32],
) -> (Runs, bool) {
    let holds = |u: &std::ops::Range<u32>| {
        always.get(always.partition_point(|&a| a < u.start)).is_some_and(|&a| a < u.end)
    };
    let mut runs = Vec::with_capacity(rects.len());
    for r in rects {
        let mut rect_runs: Vec<std::ops::Range<u32>> = Vec::new();
        let mut gap_barrier = false;
        for (unit, b) in units {
            let reaches = !rect_empty(b)
                && i64::from(b[0]) - 1 < i64::from(r[2])
                && i64::from(r[0]) < i64::from(b[2]) + 1
                && i64::from(b[1]) - 1 < i64::from(r[3])
                && i64::from(r[1]) < i64::from(b[3]) + 1;
            if !reaches && !holds(unit) {
                if matches!(instances[unit.start as usize].kind(), Some(Kind::Layer | Kind::BackdropBlur | Kind::Effect)) {
                    gap_barrier = true;
                }
                continue;
            }
            match rect_runs.last_mut() {
                Some(run) if !gap_barrier && unit.start - run.end <= 16 => run.end = unit.end,
                _ => rect_runs.push(unit.clone()),
            }
            gap_barrier = false;
        }
        runs.push(rect_runs);
    }
    let has_layer = units.iter().any(|(u, _)| {
        instances[u.start as usize].kind() == Some(Kind::Layer)
            && runs.iter().flatten().any(|r| r.start <= u.start && u.end <= r.end)
    });
    (runs, has_layer)
}

fn effect_inst(rect: [f32; 4], clip: [f32; 4], bleed: f32) -> Instance {
    Instance {
        rect,
        radii: [0.0; 4],
        fill: [0.0; 4],
        border: [0.0; 4],
        params: [0.0, crate::render::KIND_EFFECT, bleed, 1.0],
        uv: [0.0; 4],
        clip,
        fade: [0; 4],
    }
}

fn blur_inst(rect: [f32; 4], clip: [f32; 4], sigma: f32) -> Instance {
    Instance {
        rect,
        radii: [0.0; 4],
        fill: [0.0; 4],
        border: [0.0; 4],
        params: [sigma, crate::render::KIND_BACKDROP_BLUR, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade: [0; 4],
    }
}

#[test]
fn cull_runs_into_matches_naive_across_rect_counts_barriers_and_union_gaps() {
    let size = (1280, 720);
    // Construct a scene exercising: plain rects outside union AABB, plain rects & barriers inside
    // union AABB but strictly between disjoint dirty rects, barriers hitting one rect and missing
    // another, nested clipped/turned layers, backdrop blurs, effects, empty-bounds rects, and
    // exact gap-bridge boundaries (15, 16, 17).
    let mut insts = vec![
        rect_inst([0.0, 0.0, 12.0, 12.0]),       // strictly outside union of mid/right rects
        rect_inst([100.0, 100.0, 20.0, 20.0]),   // hits r0
        rect_inst([300.0, 100.0, 20.0, 20.0]),   // inside union [100..600], between disjoint r0 & r1
        Instance::begin_layer([310.0, 100.0, 20.0, 20.0], [305.0, 95.0, 340.0, 130.0], LayerSpec { opacity: 0.6, ..Default::default() }),
        rect_inst([310.0, 100.0, 20.0, 20.0]),
        Instance::end_layer(),                   // layer barrier strictly between r0 & r1
        rect_inst([104.0, 104.0, 10.0, 10.0]),   // hits r0 again (must NOT bridge across layer)
        blur_inst([500.0, 100.0, 20.0, 20.0], NO_CLIP, 8.0), // hits r1, barrier for r0
        rect_inst([106.0, 106.0, 8.0, 8.0]),     // hits r0 (must NOT bridge across blur)
        effect_inst([10.0, 650.0, 20.0, 20.0], NO_CLIP, 4.0), // strictly outside union, barrier for both
        rect_inst([108.0, 108.0, 6.0, 6.0]),     // hits r0 (must NOT bridge across outside-union effect)
        rect_inst([504.0, 104.0, 10.0, 10.0]),   // hits r1 (must NOT bridge across outside-union effect)
        rect_inst([0.0, 0.0, 0.0, 0.0]),         // empty bounds
    ];
    // Exact gap-bridge boundaries (15, 16 merge; 17 splits) with plain rects outside union.
    for gap in [15usize, 16, 17] {
        insts.push(rect_inst([100.0, 100.0, 16.0, 16.0]));
        for _ in 0..gap {
            insts.push(rect_inst([1200.0, 680.0, 8.0, 8.0]));
        }
        insts.push(rect_inst([100.0, 100.0, 16.0, 16.0]));
    }
    // Nested balanced layer with turned composite.
    insts.push(Instance::begin_layer([500.0, 100.0, 30.0, 30.0], NO_CLIP, LayerSpec { opacity: 0.8, ..Default::default() }).turned(0.35, [515.0, 115.0]));
    insts.push(Instance::begin_layer([505.0, 105.0, 10.0, 10.0], NO_CLIP, LayerSpec { blur: 3.0, ..Default::default() }));
    insts.push(rect_inst([505.0, 105.0, 10.0, 10.0]));
    insts.push(Instance::end_layer());
    insts.push(Instance::end_layer());

    let u = units(&insts, size).expect("balanced units");
    let rect_cases: &[&[[i32; 4]]] = &[
        &[],
        &[[100, 100, 120, 120]],
        &[[100, 100, 120, 120], [500, 100, 520, 120]],
        &[[100, 100, 120, 120], [120, 100, 140, 120], [121, 100, 140, 120]], // 1-px touch boundary
        &[[100, 100, 100, 120], [520, 100, 500, 120]],                      // empty & inverted rects
        &[
            [10, 10, 20, 20],
            [100, 100, 120, 120],
            [200, 100, 220, 120],
            [300, 100, 320, 120],
            [400, 100, 420, 120],
            [500, 100, 520, 120],
            [600, 100, 620, 120],
            [700, 100, 720, 120],
        ], // MAX_RECTS (8)
        &[
            [10, 10, 20, 20],
            [100, 100, 120, 120],
            [200, 100, 220, 120],
            [300, 100, 320, 120],
            [400, 100, 420, 120],
            [500, 100, 520, 120],
            [600, 100, 620, 120],
            [700, 100, 720, 120],
            [505, 105, 515, 115],
        ], // > MAX_RECTS (9 -> multi-chunk + single tail)
    ];
    let last_layer_inner = (insts.len() - 3) as u32;
    let always_cases: &[&[u32]] = &[
        &[],
        &[0],
        &[4],                       // inside skipped layer unit (must set has_layer when rects non-empty)
        &[4, 4, 12, last_layer_inner, 9999], // duplicates, empty-bounds slot, nested layer slot, past-end slot
    ];

    let mut runs = Runs::new();
    let mut spare = Runs::new();
    for (ri, &rects) in rect_cases.iter().enumerate() {
        for (ai, &always) in always_cases.iter().enumerate() {
            let (exp_runs, exp_layers) = naive_cull_runs(&insts, &u, rects, always);
            let got_layers = cull_runs_into(&insts, &u, rects, always, &mut runs, &mut spare);
            assert_eq!(got_layers, exp_layers, "case r={ri} a={ai}: layers mismatch");
            assert_eq!(runs, exp_runs, "case r={ri} a={ai}: runs mismatch");
            assert!(spare.len() <= MAX_RECTS);
        }
    }

    // Extreme signed i32 bounds never overflow rect_reaches.
    let extreme_insts = [rect_inst([0.0, 0.0, 1.0, 1.0]), rect_inst([0.0, 0.0, 1.0, 1.0])];
    let extreme_units = vec![
        (0u32..1u32, [i32::MIN, i32::MIN, i32::MIN + 10, i32::MIN + 10]),
        (1u32..2u32, [i32::MAX - 10, i32::MAX - 10, i32::MAX, i32::MAX]),
    ];
    let extreme_rects = [[i32::MIN + 10, i32::MIN + 10, i32::MIN + 20, i32::MIN + 20], [i32::MAX, i32::MAX, i32::MAX, i32::MAX]];
    let (exp_runs, exp_layers) = naive_cull_runs(&extreme_insts, &extreme_units, &extreme_rects, &[]);
    let got_layers = cull_runs_into(&extreme_insts, &extreme_units, &extreme_rects, &[], &mut runs, &mut spare);
    assert_eq!(got_layers, exp_layers);
    assert_eq!(runs, exp_runs);
}

#[test]
fn cull_runs_into_deterministic_fuzz_matches_naive_bit_for_bit() {
    let size = (1024u32, 768u32);
    let mut seed = 0xd1b5_4a32_d192_ed03u64;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        seed >> 32
    };
    let mut runs = Runs::new();
    let mut spare = Runs::new();
    for case in 0..48usize {
        let target = (next() % 220 + 1) as usize;
        let mut insts = Vec::with_capacity(target + 4);
        while insts.len() < target {
            let x = (next() % 1000) as f32;
            let y = (next() % 740) as f32;
            let w = (next() % 64) as f32;
            let h = (next() % 48) as f32;
            let clip = if next() % 5 == 0 { [x + 2.0, y + 2.0, x + w.max(4.0), y + h.max(4.0)] } else { NO_CLIP };
            match next() % 16 {
                0 => {
                    insts.push(Instance::begin_layer([x, y, w, h], clip, LayerSpec { opacity: 0.75, ..Default::default() }));
                    insts.push(rect_inst([x + 4.0, y + 2.0, w + 10.0, h + 6.0]));
                    insts.push(Instance::end_layer());
                }
                1 => insts.push(blur_inst([x, y, w, h], clip, 6.0)),
                2 => insts.push(effect_inst([x, y, w, h], clip, (next() % 6) as f32)),
                _ => {
                    let mut r = rect_inst([x, y, w, h]);
                    r.clip = clip;
                    insts.push(r);
                }
            }
        }
        let u = units(&insts, size).expect("balanced fuzz units");
        let rect_count = case % 11; // exercises 0, 1, 2..=8, 9, 10
        let rects: Vec<[i32; 4]> = (0..rect_count)
            .map(|_| {
                let x = (next() % 980) as i32;
                let y = (next() % 720) as i32;
                let w = (next() % 90) as i32;
                let h = (next() % 70) as i32;
                [x, y, x + w, y + h]
            })
            .collect();
        let always_count = (next() % 6) as usize;
        let mut always: Vec<u32> = (0..always_count).map(|_| (next() as usize % insts.len()) as u32).collect();
        always.sort_unstable();
        let (exp_runs, exp_layers) = naive_cull_runs(&insts, &u, &rects, &always);
        let got_layers = cull_runs_into(&insts, &u, &rects, &always, &mut runs, &mut spare);
        assert_eq!(got_layers, exp_layers, "fuzz case {case}: layers mismatch");
        assert_eq!(runs, exp_runs, "fuzz case {case}: runs mismatch");
    }
}

#[test]
fn cached_units_reuses_unchanged_and_color_only_and_patches_isolated_blocks() {
    let size = (1280u32, 720u32);
    let rects = [[0i32, 0, 120, 80], [900, 500, 1020, 620]];
    let mut insts: Vec<Instance> = (0..512usize)
        .map(|i| rect_inst([(i % 32) as f32 * 36.0, (i / 32) as f32 * 40.0, 20.0, 18.0]))
        .collect();
    // Place a multi-block Kind::Layer scope spanning indices 10..200 (blocks 0, 1, 2, 3) so
    // block 2 (128..192) lies strictly inside the layer scope while blocks 4..8 lie outside.
    insts[10] = Instance::begin_layer([40.0, 40.0, 100.0, 100.0], NO_CLIP, LayerSpec { opacity: 0.6, ..Default::default() });
    insts[200] = Instance::end_layer();

    let mut scratch = CullScratch::default();
    let mut active = None;

    // 1. Cold build populates cached units.
    let (r1, l1) = scratch.cull_instances(&mut active, &insts, size, &rects).expect("cold");
    assert_eq!((scratch.full_rebuilds, scratch.patched_blocks), (1, 0));
    assert_eq!(scratch.units, units(&insts, size).unwrap());
    let (_, exp_r1, exp_l1) = cull_runs(&insts, &units(&insts, size).unwrap(), &rects, &[]);
    assert_eq!((&*r1, l1), (&*exp_r1, exp_l1));

    // 2. Identical frame reuses cached units with zero rebuilds and zero block patches.
    let (r2, l2) = scratch.cull_instances(&mut active, &insts, size, &rects).expect("identical");
    assert_eq!((scratch.full_rebuilds, scratch.patched_blocks), (1, 0));
    assert_eq!((&*r2, l2), (&*exp_r1, exp_l1));

    // 3. Colour/radii/fade-only edits (both outside and on an ordinary sibling inside a layer
    //    block) keep the geometry digest identical and skip pixel_bounds completely.
    insts[300].fill = [0.2, 0.9, 0.4, 0.8];
    insts[300].radii = [4.0; 4];
    insts[300].fade = [1, 2, 3, 4];
    insts[11].fill = [0.9, 0.3, 0.1, 1.0];
    insts[11].border = [2.0, 0.0, 0.0, 1.0];
    scratch.cull_instances(&mut active, &insts, size, &rects).expect("color only");
    assert_eq!((scratch.full_rebuilds, scratch.patched_blocks), (1, 0));
    assert_eq!(scratch.units, units(&insts, size).unwrap());

    // 4. Geometry move in an isolated non-layer block patches only that 1 block.
    insts[300].rect = [910.0, 510.0, 40.0, 40.0];
    let (r4, l4) = scratch.cull_instances(&mut active, &insts, size, &rects).expect("move outside layer");
    assert_eq!((scratch.full_rebuilds, scratch.patched_blocks), (1, 1));
    assert_eq!(scratch.units, units(&insts, size).unwrap());
    let (_, exp_r4, exp_l4) = cull_runs(&insts, &units(&insts, size).unwrap(), &rects, &[]);
    assert_eq!((&*r4, l4), (&*exp_r4, exp_l4));

    // 5. Geometry move of a child strictly inside a multi-block Kind::Layer scope updates the
    //    enclosing layer unit's union bounds without a full rebuild.
    insts[150].rect = [920.0, 520.0, 30.0, 30.0];
    let (r5, l5) = scratch.cull_instances(&mut active, &insts, size, &rects).expect("move inside layer");
    assert_eq!((scratch.full_rebuilds, scratch.patched_blocks), (1, 2));
    assert_eq!(scratch.units, units(&insts, size).unwrap());
    let (_, exp_r5, exp_l5) = cull_runs(&insts, &units(&insts, size).unwrap(), &rects, &[]);
    assert_eq!((&*r5, l5), (&*exp_r5, exp_l5));
}

#[test]
fn cached_units_rebuilds_cleanly_on_structural_and_viewport_changes() {
    let size = (800u32, 600u32);
    let rects = [[0i32, 0, 100, 100]];
    let mut insts: Vec<Instance> = (0..256usize)
        .map(|i| rect_inst([(i % 16) as f32 * 40.0, (i / 16) as f32 * 30.0, 20.0, 16.0]))
        .collect();
    let mut scratch = CullScratch::default();
    let mut active = None;

    scratch.cull_instances(&mut active, &insts, size, &rects).expect("init");
    assert_eq!(scratch.full_rebuilds, 1);

    // 1. Viewport resize invalidates cache and rebuilds.
    scratch.cull_instances(&mut active, &insts, (640, 480), &rects).expect("resize");
    assert_eq!(scratch.full_rebuilds, 2);
    assert_eq!(scratch.units, units(&insts, (640, 480)).unwrap());

    // 2. Length change invalidates cache and rebuilds.
    insts.push(rect_inst([10.0, 10.0, 20.0, 20.0]));
    scratch.cull_instances(&mut active, &insts, (640, 480), &rects).expect("grow");
    assert_eq!(scratch.full_rebuilds, 3);
    assert_eq!(scratch.units, units(&insts, (640, 480)).unwrap());

    // 3. Turning a plain instance into a balanced Kind::Layer pair triggers a structural rebuild.
    insts[130] = Instance::begin_layer([10.0, 10.0, 50.0, 50.0], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() });
    insts[135] = Instance::end_layer();
    scratch.cull_instances(&mut active, &insts, (640, 480), &rects).expect("add layer");
    assert_eq!(scratch.full_rebuilds, 4);
    assert_eq!(scratch.units, units(&insts, (640, 480)).unwrap());

    // 4. Editing a Kind::Layer marker's transform (border/fill) in a layer block triggers rebuild.
    insts[130] = insts[130].turned(0.4, [35.0, 35.0]);
    scratch.cull_instances(&mut active, &insts, (640, 480), &rects).expect("turn layer");
    assert_eq!(scratch.full_rebuilds, 5);
    assert_eq!(scratch.units, units(&insts, (640, 480)).unwrap());

    // 5. Unbalanced open layer returns None and clears the cache cleanly.
    insts[135] = rect_inst([10.0, 10.0, 20.0, 20.0]);
    assert!(scratch.cull_instances(&mut active, &insts, (640, 480), &rects).is_none());
    assert!(scratch.units_key.is_none());

    // 6. Restoring valid balanced instances rebuilds cleanly; dirty non-layer blocks patch in place.
    insts[135] = Instance::end_layer();
    scratch.cull_instances(&mut active, &insts, (640, 480), &rects).expect("recover");
    assert_eq!(scratch.full_rebuilds, 6);
    for inst in &mut insts {
        if !matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd)) {
            inst.rect[0] += 5.0;
        }
    }
    scratch.cull_instances(&mut active, &insts, (640, 480), &rects).expect("many dirty blocks");
    assert_eq!(scratch.full_rebuilds, 6);
    assert_eq!(scratch.units, units(&insts, (640, 480)).unwrap());
}
