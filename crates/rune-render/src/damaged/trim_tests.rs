//! Unit tests for `CullScratch` / `Occlusion` 2×-hysteresis trims and `rune.render.damage` /
//! `rune.render.uploads` heap gauge accounting.

#![forbid(unsafe_code)]

use std::sync::Arc;

use bytemuck::Zeroable;

use super::DAMAGE_GAUGE;
use crate::damaged::{CullScratch, DamageState, RetainedHazards};
use crate::upload::occlude::Occlusion;
use crate::upload::{UPLOADS_GAUGE, Uploads};
use crate::{Instance, KIND_LAYER_END, KIND_RECT, LayerSpec, NO_CLIP};

fn rect_inst(x: f32, y: f32, w: f32, h: f32, alpha: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.3, 0.5, 0.7, alpha],
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

#[test]
fn cull_scratch_trim_unused_applies_2x_hysteresis_and_frees_spare() {
    let mut scratch = CullScratch::default();
    assert_eq!(scratch.heap_bytes(), 0);

    // Spike capacity well past 2× live length for units, unit_blocks, runs, and spare.
    // Cull with 2 rects first, then 1 rect so `cull_runs_into` recycles the excess inner run vec
    // into `scratch.spare` via its real runtime path.
    let instances: Vec<Instance> = (0..1200)
        .map(|i| rect_inst((i % 20) as f32 * 10.0, (i / 20) as f32 * 10.0, 8.0, 8.0, 1.0))
        .collect();
    scratch.units.reserve(8192);
    scratch.unit_blocks.reserve(256);
    let mut fallback = None;
    let (runs2, _) = scratch
        .cull_instances(&mut fallback, &instances, (1000, 1000), &[[0, 0, 100, 100], [100, 0, 200, 100]])
        .expect("balanced instances");
    scratch.stash_runs(Some(runs2));
    let (runs1, _) = scratch
        .cull_instances(&mut fallback, &instances, (1000, 1000), &[[0, 0, 200, 200]])
        .expect("balanced instances");
    scratch.stash_runs(Some(runs1));
    if let Some(arc) = scratch.runs.as_mut()
        && let Some(vec) = Arc::get_mut(arc)
    {
        vec[0].reserve(512);
    }

    let spiked_units_cap = scratch.units.capacity();
    let spiked_blocks_cap = scratch.unit_blocks.capacity();
    let spiked_bytes = scratch.heap_bytes();
    assert!(spiked_units_cap >= 8192);
    assert!(spiked_blocks_cap >= 256);
    assert!(!scratch.spare.is_empty(), "2-rect -> 1-rect cull must recycle excess vec into spare");

    // First trim_unused shrinks >2× oversized buffers while preserving live units & blocks.
    scratch.trim_unused();
    let trimmed_units_cap = scratch.units.capacity();
    let trimmed_blocks_cap = scratch.unit_blocks.capacity();
    assert!(trimmed_units_cap < spiked_units_cap, "units must shrink on >2× spike");
    assert!(trimmed_units_cap >= instances.len(), "live units preserved");
    assert!(trimmed_blocks_cap < spiked_blocks_cap, "unit_blocks must shrink on >2× spike");
    assert_eq!(scratch.spare.capacity(), 0, "spare released on trim_unused");
    assert!(scratch.heap_bytes() < spiked_bytes);

    // Second trim_unused at the same live length must not thrash (2× hysteresis).
    let after_first_bytes = scratch.heap_bytes();
    scratch.trim_unused();
    assert_eq!(scratch.units.capacity(), trimmed_units_cap, "2× hysteresis prevents thrash");
    assert_eq!(scratch.unit_blocks.capacity(), trimmed_blocks_cap);
    assert_eq!(scratch.heap_bytes(), after_first_bytes);

    // Empty scratch releases everything on trim_unused.
    scratch.units.clear();
    scratch.unit_blocks.clear();
    scratch.runs = None;
    scratch.trim_unused();
    assert_eq!(scratch.heap_bytes(), 0);
}

#[test]
fn damage_state_gauge_tracks_scratch_and_hazards_and_releases_on_trim_and_drop() {
    assert_eq!(DAMAGE_GAUGE.name(), "rune.render.damage");
    assert_eq!(DAMAGE_GAUGE.kind(), procwatch::GaugeKind::Heap);

    let mut d = DamageState::default();
    assert_eq!(d.gauge_bytes(), 0);

    // RetainedHazards accounts for prefix/blurs/layers and shrinks with 2× hysteresis.
    let mut hazards = RetainedHazards::default();
    assert_eq!(hazards.heap_bytes(), 0);
    hazards.prefix.reserve(512);
    hazards.prefix.push(rect_inst(0.0, 0.0, 10.0, 10.0, 1.0));
    let spiked_hazards = hazards.heap_bytes();
    assert!(spiked_hazards >= 512 * std::mem::size_of::<Instance>());
    hazards.trim_unused();
    assert!(hazards.heap_bytes() < spiked_hazards);
    assert_eq!(hazards.prefix.len(), 1);

    // Shared Arc<Runs> between `cycle` and `runs` is counted once (no double-count, no drop to 0).
    let shared_runs = Arc::new(vec![Vec::with_capacity(64)]);
    let shared_bytes = super::runs_heap_bytes(&shared_runs);
    d.cycle = Some(((1, (100, 100)), Ok(Arc::new((vec![[0, 0, 10, 10]], Arc::clone(&shared_runs), false)))));
    d.runs = Some(Arc::clone(&shared_runs));
    let with_shared = d.heap_bytes();
    assert!(with_shared >= shared_bytes && with_shared < shared_bytes * 2);

    // Grow CullScratch + armed buffers and sync gauge.
    d.scratch.units.reserve(4096);
    d.scratch.unit_blocks.reserve(128);
    d.scratch.spare.push(Vec::with_capacity(256));
    d.armed.reserve(64);
    d.sync_gauge();

    let spiked = d.heap_bytes();
    assert!(spiked > with_shared);
    if procwatch::gauges_enabled() {
        assert_eq!(d.gauge_bytes(), spiked);
        assert!(DAMAGE_GAUGE.get() >= spiked as i64);
        assert!(
            procwatch::gauges().iter().any(|(n, _)| *n == "rune.render.damage"),
            "rune.render.damage must register in procwatch::gauges()"
        );
    }

    // Soft trim_unused shrinks spiked buffers and updates the gauge lease.
    d.trim_unused();
    let trimmed = d.heap_bytes();
    assert!(trimmed < spiked);
    if procwatch::gauges_enabled() {
        assert_eq!(d.gauge_bytes(), trimmed);
    }

    // clear_retained zeroes both heap_bytes and the lease; dropping stays non-negative.
    drop(d.clear_retained());
    assert_eq!(d.heap_bytes(), 0);
    assert_eq!(d.gauge_bytes(), 0);
    drop(d);
    if procwatch::gauges_enabled() {
        assert!(DAMAGE_GAUGE.get() >= 0);
    }
}

#[test]
fn occlusion_2x_hysteresis_shrink_and_uploads_gauge_accounting() {
    assert_eq!(UPLOADS_GAUGE.name(), "rune.render.uploads");
    assert_eq!(UPLOADS_GAUGE.kind(), procwatch::GaugeKind::Heap);

    let mut uploads = Uploads::default();
    assert_eq!(uploads.occlusion.heap_bytes(), 0);
    assert_eq!(uploads.gauge.bytes(), 0);

    // Build an occluded scene of 3000 instances (2999 covered glyphs + 1 full-screen opaque rect).
    let mut big: Vec<Instance> = (0..2999)
        .map(|i| rect_inst(10.0 + (i % 40) as f32, 10.0 + (i / 40) as f32, 4.0, 4.0, 1.0))
        .collect();
    big.push(rect_inst(0.0, 0.0, 1000.0, 1000.0, 1.0));
    // Also spike layer_ends with nested layers & surface_fences.
    let mut nested = Vec::new();
    for _ in 0..96 {
        nested.push(Instance::begin_layer([0.0, 0.0, 100.0, 100.0], NO_CLIP, LayerSpec::default()));
    }
    for _ in 0..96 {
        nested.push(Instance { params: [0.0, KIND_LAYER_END, 0.0, 0.0], ..Zeroable::zeroed() });
    }
    uploads.occlusion.rebuild(&nested);
    let fences: Vec<u32> = (0..128).collect();
    uploads.occlusion.rebuild_with_fences(&big, &fences);
    uploads.sync_gauge();

    let spiked_occ = uploads.occlusion.heap_bytes();
    assert!(spiked_occ >= big.len() * std::mem::size_of::<u32>());
    assert!(uploads.occlusion.layer_ends.capacity() >= 96);
    assert!(uploads.occlusion.surface_fences.capacity() >= 128);
    if procwatch::gauges_enabled() {
        assert_eq!(uploads.gauge.bytes(), spiked_occ);
        assert!(UPLOADS_GAUGE.get() >= spiked_occ as i64);
    }

    // Drop to a small occluded scene (100 instances) and 4 fences: capacities stay spiked until trim.
    let mut small: Vec<Instance> = (0..99)
        .map(|i| rect_inst(10.0 + (i % 10) as f32, 10.0, 4.0, 4.0, 1.0))
        .collect();
    small.push(rect_inst(0.0, 0.0, 1000.0, 1000.0, 1.0));
    uploads.occlusion.rebuild_with_fences(&small, &[1, 2, 3, 4]);
    let before_trim_occ = uploads.occlusion.heap_bytes();
    assert!(before_trim_occ >= spiked_occ);

    // First trim_unused shrinks >2× oversized occluded_by, layer_ends, and surface_fences.
    #[cfg(not(target_arch = "wasm32"))]
    let _demoted = uploads.trim_unused_shadow(rune_core::time::now());
    #[cfg(target_arch = "wasm32")]
    {
        uploads.occlusion.trim_unused();
        uploads.sync_gauge();
    }

    let trimmed_occ = uploads.occlusion.heap_bytes();
    assert!(trimmed_occ < before_trim_occ, "trim_unused must shrink oversized occlusion buffers");
    let occ_cap_after = uploads.occlusion.occluded_by.capacity();
    let layer_cap_after = uploads.occlusion.layer_ends.capacity();
    let fence_cap_after = uploads.occlusion.surface_fences.capacity();
    assert!(occ_cap_after <= 2048 && occ_cap_after >= small.len());
    assert!(layer_cap_after <= 64);
    assert!(fence_cap_after <= 32 && fence_cap_after >= 4);
    if procwatch::gauges_enabled() {
        assert_eq!(uploads.gauge.bytes(), trimmed_occ);
    }

    // Second trim_unused must not thrash (2× hysteresis holds).
    uploads.occlusion.trim_unused();
    assert_eq!(uploads.occlusion.occluded_by.capacity(), occ_cap_after);
    assert_eq!(uploads.occlusion.layer_ends.capacity(), layer_cap_after);
    assert_eq!(uploads.occlusion.surface_fences.capacity(), fence_cap_after);

    // Unoccluded rebuild + empty fences + trim_unused releases occluded_by & surface_fences to 0.
    let mut occ = Occlusion::default();
    occ.rebuild_with_fences(&big, &fences);
    assert!(occ.occluded_by.capacity() >= big.len());
    occ.rebuild_with_fences(&[rect_inst(0.0, 0.0, 10.0, 10.0, 0.5)], &[]);
    assert!(occ.occluded_by.is_empty());
    occ.trim_unused();
    assert_eq!(occ.occluded_by.capacity(), 0);
    assert_eq!(occ.surface_fences.capacity(), 0);
}
