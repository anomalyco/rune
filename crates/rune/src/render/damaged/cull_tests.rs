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
    use super::super::{Gpu, KeptDraw, OFFSCREEN_FORMAT, Renderer, wgpu};

    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (640, 480);
    let clear = [0.1, 0.1, 0.1, 1.0];
    let insts = build_mixed_instances(500);
    let mut rt = crate::Runtime::new((), |_: &(), _| crate::el().size(1.0, 1.0), (1.0, 1.0), crate::Env::default());
    rt.frame(0.0);

    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("cull-scratch-target"),
        size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.core_mut().text.atlas, &insts, size);

    let rects_u32 = [[0u32, 0, 64, 48], [240, 120, 80, 64]];
    let rects_i32 = [[0i32, 0, 64, 48], [240, 120, 320, 184]];
    let expected_units = units(&insts, size).expect("units");
    let (_, expected_runs, expected_layers) = cull_runs(&insts, &expected_units, &rects_i32, &[]);

    // Frame 1: warm up retained texture (whole) and scratch buffers.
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
    assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Whole));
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