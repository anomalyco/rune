//! Pure-Rust (GPU-free) unit tests for Metal pass dirty-bit tracking (`invalid_mask`), clean-state
//! fast-path gating (`run_clean_check` backing `graphics_clean` / `compute_clean`), immediate/bind-group
//! change detection, dynamic-state deduplication, and unconditional per-draw/dispatch checks.

#![forbid(unsafe_code)]

use std::sync::Arc;

use crate::indirect::{IndirectDrawKind, validate_dispatch, validate_draw, validate_indirect_index_slice};
use crate::metal::MAX_IMMEDIATE_SIZE;
use crate::metal::binding::{GROUPS, active_group_mask, run_clean_check};
use crate::metal::compute::PassBindings;
use crate::metal::layout::{BindGroupLayout, GroupRaw, LayoutRaw, PipelineLayout};
use crate::metal::submit::Keep;
use crate::types::BufferUsages;

use super::DynamicState;
use super::indirect::{DrawCheck, check_draw_state, check_index_range, check_vertex_slots};

struct FlushLog {
    applied: usize,
    applied_offsets: Vec<Vec<u32>>,
    sizes: usize,
    immediates: Vec<Vec<u8>>,
    allow_apply: bool,
    allow_sizes: bool,
}

impl Default for FlushLog {
    fn default() -> Self {
        Self {
            applied: 0,
            applied_offsets: Vec::new(),
            sizes: 0,
            immediates: Vec::new(),
            allow_apply: true,
            allow_sizes: true,
        }
    }
}

fn make_group(invalid: bool) -> Arc<GroupRaw> {
    let mut group = GroupRaw::default();
    group.invalid = invalid;
    Arc::new(group)
}

fn make_layout(groups: usize, immediates: u32) -> Arc<LayoutRaw> {
    let bgls: Vec<Option<&BindGroupLayout>> = vec![None; groups];
    PipelineLayout::try_from_groups(&bgls, immediates)
        .expect("empty test pipeline layout")
        .raw
}

fn flush_with(bindings: &mut PassBindings, layout: &LayoutRaw, keep: &mut Keep, log: &mut FlushLog) -> bool {
    bindings.flush(
        layout,
        keep,
        log,
        |_| {},
        |bound, _, _, _, log| {
            log.applied += 1;
            log.applied_offsets.push(bound.offsets.as_slice().to_vec());
            log.allow_apply
        },
        |_, _, _, log| {
            log.sizes += 1;
            log.allow_sizes
        },
        |bytes, log| {
            log.immediates.push(bytes.to_vec());
        },
    )
}

#[test]
fn active_group_mask_covers_and_clamps_all_slots() {
    assert_eq!(GROUPS, 8);
    assert_eq!(active_group_mask(0), 0x00);
    assert_eq!(active_group_mask(1), 0x01);
    assert_eq!(active_group_mask(2), 0x03);
    assert_eq!(active_group_mask(4), 0x0F);
    assert_eq!(active_group_mask(7), 0x7F);
    assert_eq!(active_group_mask(8), 0xFF);
    assert_eq!(active_group_mask(9), 0xFF);
    assert_eq!(active_group_mask(usize::MAX), 0xFF);
}

#[test]
fn invalid_mask_tracks_validity_and_active_layout_width() {
    let mut bindings = PassBindings::new();
    let mut keep = Keep::default();
    let mut log = FlushLog::default();
    let valid_a = make_group(false);
    let valid_b = make_group(false);
    let invalid = make_group(true);

    assert_eq!(bindings.invalid_mask(), 0);
    assert!(bindings.stage_group_for_test(&mut keep, 0, Some(&valid_a), &[]));
    assert_eq!(bindings.invalid_mask(), 0);
    assert!(!bindings.stage_group_for_test(&mut keep, 0, Some(&valid_a), &[]));

    // Invalid group in slot 2 is tracked in `invalid_mask`, ignored by a 2-group layout,
    // and rejected before any `apply_group` call when widened to 3 groups.
    assert!(bindings.stage_group_for_test(&mut keep, 2, Some(&invalid), &[]));
    assert_eq!(bindings.invalid_mask(), 0b0100);
    let narrow = make_layout(2, 0);
    assert!(flush_with(&mut bindings, &narrow, &mut keep, &mut log));
    assert_eq!(log.applied, 1);

    let wide = make_layout(3, 0);
    bindings.on_pipeline_change(true, 0);
    log.applied = 0;
    assert!(!flush_with(&mut bindings, &wide, &mut keep, &mut log));
    assert_eq!(log.applied, 0);

    // Replacing with a valid group clears bit 2 and allows flush.
    assert!(bindings.stage_group_for_test(&mut keep, 2, Some(&valid_b), &[]));
    assert_eq!(bindings.invalid_mask(), 0);
    assert!(flush_with(&mut bindings, &wide, &mut keep, &mut log));
    assert_eq!(log.applied, 2);

    // Highest slot bit (7) rejects an 8-group layout, clears on `None`, and is idempotent on repeat.
    assert!(bindings.stage_group_for_test(&mut keep, 7, Some(&invalid), &[]));
    assert_eq!(bindings.invalid_mask(), 0x80);
    let full = make_layout(8, 0);
    assert!(!flush_with(&mut bindings, &full, &mut keep, &mut log));
    assert!(bindings.stage_group_for_test(&mut keep, 7, None, &[]));
    assert_eq!(bindings.invalid_mask(), 0);
    assert!(!bindings.stage_group_for_test(&mut keep, 7, None, &[]));

    // Out-of-range slot is ignored without mutating `invalid_mask`.
    assert!(!bindings.stage_group_for_test(&mut keep, GROUPS as u32, Some(&invalid), &[]));
    assert_eq!(bindings.invalid_mask(), 0);

    // `reset()` wipes `invalid_mask` for pass recycling and bundle boundaries.
    assert!(bindings.stage_group_for_test(&mut keep, 1, Some(&invalid), &[]));
    assert_eq!(bindings.invalid_mask(), 0b0010);
    bindings.reset();
    assert_eq!(bindings.invalid_mask(), 0);
    assert!(flush_with(&mut bindings, &wide, &mut keep, &mut log));
}

#[test]
fn dynamic_offsets_and_immediates_deduplicate_unchanged_writes() {
    let mut bindings = PassBindings::new();
    let mut keep = Keep::default();
    let mut log = FlushLog::default();
    let group = make_group(false);
    let layout = make_layout(1, 4);

    assert!(bindings.stage_group_for_test(&mut keep, 0, Some(&group), &[0]));
    assert!(!bindings.stage_group_for_test(&mut keep, 0, Some(&group), &[0]));
    assert!(bindings.stage_group_for_test(&mut keep, 0, Some(&group), &[256]));
    assert!(flush_with(&mut bindings, &layout, &mut keep, &mut log));
    assert_eq!(log.applied, 1);
    assert_eq!(log.applied_offsets, vec![vec![256]]);

    assert!(bindings.set_immediates(0, &[1, 2, 3, 4]));
    assert!(flush_with(&mut bindings, &layout, &mut keep, &mut log));
    assert_eq!(log.immediates, vec![vec![1, 2, 3, 4]]);

    assert!(!bindings.set_immediates(0, &[1, 2, 3, 4]));
    assert!(flush_with(&mut bindings, &layout, &mut keep, &mut log));
    assert_eq!(log.immediates.len(), 1);

    assert!(bindings.set_immediates(0, &[1, 2, 3, 5]));
    assert!(flush_with(&mut bindings, &layout, &mut keep, &mut log));
    assert_eq!(log.immediates.len(), 2);
    assert_eq!(log.immediates[1], vec![1, 2, 3, 5]);

    // Extending past the layout limit marks dirty; flush clamps to `layout.immediates`.
    assert!(bindings.set_immediates(4, &[9, 9, 9, 9]));
    assert!(flush_with(&mut bindings, &layout, &mut keep, &mut log));
    assert_eq!(log.immediates.len(), 3);
    assert_eq!(log.immediates[2], vec![1, 2, 3, 5]);

    assert!(!bindings.set_immediates(u32::MAX, &[1]));
    assert!(!bindings.set_immediates(MAX_IMMEDIATE_SIZE, &[1]));

    // Relayout zeros immediates and leaves `immediates_dirty` set even if zeros are written again.
    let layout8 = make_layout(1, 8);
    bindings.on_pipeline_change(true, 8);
    assert!(!bindings.set_immediates(0, &[0; 8]));
    assert!(flush_with(&mut bindings, &layout8, &mut keep, &mut log));
    assert_eq!(log.immediates.last(), Some(&vec![0; 8]));
}

#[test]
fn flush_failure_retains_dirty_and_sizes_dirty_for_retry() {
    let mut bindings = PassBindings::new();
    let mut keep = Keep::default();
    let group = make_group(false);
    let layout = make_layout(1, 0);

    assert!(bindings.stage_group_for_test(&mut keep, 0, Some(&group), &[]));
    let mut log = FlushLog { allow_apply: false, ..Default::default() };
    assert!(!flush_with(&mut bindings, &layout, &mut keep, &mut log));
    assert!(!flush_with(&mut bindings, &layout, &mut keep, &mut log));
    assert_eq!(log.applied, 2);
    assert_eq!(log.sizes, 0);

    // `apply_group` succeeds, then `upload_sizes` fails twice without clearing `sizes_dirty`.
    log.allow_apply = true;
    log.allow_sizes = false;
    assert!(!flush_with(&mut bindings, &layout, &mut keep, &mut log));
    assert!(!flush_with(&mut bindings, &layout, &mut keep, &mut log));
    assert_eq!(log.applied, 3);
    assert_eq!(log.sizes, 2);

    log.allow_sizes = true;
    assert!(flush_with(&mut bindings, &layout, &mut keep, &mut log));
    assert_eq!(log.sizes, 3);
    assert!(flush_with(&mut bindings, &layout, &mut keep, &mut log));
    assert_eq!(log.sizes, 3);
}

#[test]
fn dynamic_state_deduplicates_and_resets() {
    let mut state = DynamicState::default();
    assert!(state.set_viewport(0.0, 0.0, 1280.0, 720.0, 0.0, 1.0));
    assert!(!state.set_viewport(0.0, 0.0, 1280.0, 720.0, 0.0, 1.0));
    assert!(state.set_viewport(-0.0, 0.0, 1280.0, 720.0, 0.0, 1.0));
    assert!(state.set_viewport(0.0, 0.0, 800.0, 600.0, 0.0, 1.0));

    assert!(state.set_scissor(0, 0, 100, 50));
    assert!(!state.set_scissor(0, 0, 100, 50));
    assert!(state.set_scissor(0, 0, 100, 60));

    assert!(state.set_blend_color(0.0, 0.0, 0.0, 0.0));
    assert!(!state.set_blend_color(0.0, 0.0, 0.0, 0.0));
    assert!(state.set_blend_color(0.25, 0.5, 0.75, 1.0));

    assert!(state.set_stencil_ref(0));
    assert!(!state.set_stencil_ref(0));
    assert!(state.set_stencil_ref(7));

    state.reset();
    assert!(state.set_viewport(0.0, 0.0, 800.0, 600.0, 0.0, 1.0));
    assert!(state.set_scissor(0, 0, 100, 60));
    assert!(state.set_blend_color(0.25, 0.5, 0.75, 1.0));
    assert!(state.set_stencil_ref(7));
}

#[test]
fn clean_gate_lifecycle_and_invalidations() {
    let mut bindings = PassBindings::new();
    let mut dynamic = DynamicState::default();
    let mut keep = Keep::default();
    let mut log = FlushLog::default();
    let layout = make_layout(1, 4);
    let valid = make_group(false);
    let valid2 = make_group(false);
    let invalid = make_group(true);

    let mut graphics_clean = false;
    let mut checks = 0usize;

    // Validation failure keeps `graphics_clean == false` and re-runs on retry.
    // Invalid vertex slot keeps `graphics_clean == false` without advancing to `true`.
    let vertex_invalid = 1u8;
    assert!(!run_clean_check(&mut graphics_clean, true, || vertex_invalid == 0));
    assert!(!graphics_clean);

    assert!(bindings.stage_group_for_test(&mut keep, 0, Some(&invalid), &[]));
    assert!(!run_clean_check(&mut graphics_clean, bindings.swaps_unchanged(), || {
        checks += 1;
        bindings.sync_swaps();
        flush_with(&mut bindings, &layout, &mut keep, &mut log)
    }));
    assert!(!graphics_clean);
    assert!(!run_clean_check(&mut graphics_clean, bindings.swaps_unchanged(), || {
        checks += 1;
        bindings.sync_swaps();
        flush_with(&mut bindings, &layout, &mut keep, &mut log)
    }));
    assert!(!graphics_clean);
    assert_eq!(checks, 2);

    // Valid state flips `graphics_clean` to `true`; repeated call skips validation.
    assert!(bindings.stage_group_for_test(&mut keep, 0, Some(&valid), &[0]));
    assert!(run_clean_check(&mut graphics_clean, bindings.swaps_unchanged(), || {
        checks += 1;
        bindings.sync_swaps();
        flush_with(&mut bindings, &layout, &mut keep, &mut log)
    }));
    assert!(graphics_clean);
    assert!(run_clean_check(&mut graphics_clean, bindings.swaps_unchanged(), || {
        checks += 1;
        true
    }));
    assert_eq!(checks, 3);

    // A buffer swap bypasses `graphics_clean`; if re-validation fails after `sync_swaps` advances,
    // `graphics_clean` MUST stay `false` so the next draw does not skip validation.
    bindings.bump_swaps_for_test();
    log.allow_apply = false;
    assert!(!run_clean_check(&mut graphics_clean, bindings.swaps_unchanged(), || {
        checks += 1;
        assert!(bindings.sync_swaps());
        flush_with(&mut bindings, &layout, &mut keep, &mut log)
    }));
    assert!(!graphics_clean);
    assert!(bindings.swaps_unchanged());
    assert!(!run_clean_check(&mut graphics_clean, bindings.swaps_unchanged(), || {
        checks += 1;
        flush_with(&mut bindings, &layout, &mut keep, &mut log)
    }));
    assert_eq!(checks, 5);

    log.allow_apply = true;
    assert!(run_clean_check(&mut graphics_clean, bindings.swaps_unchanged(), || {
        checks += 1;
        flush_with(&mut bindings, &layout, &mut keep, &mut log)
    }));
    assert!(graphics_clean);

    // Pipeline change (with or without relayout) invalidates the clean flag.
    bindings.on_pipeline_change(false, 4);
    graphics_clean = false;
    assert!(!graphics_clean);
    assert!(run_clean_check(&mut graphics_clean, bindings.swaps_unchanged(), || {
        flush_with(&mut bindings, &layout, &mut keep, &mut log)
    }));
    assert!(graphics_clean);
    bindings.on_pipeline_change(true, 4);
    graphics_clean = false;
    assert!(!graphics_clean);
    assert!(run_clean_check(&mut graphics_clean, bindings.swaps_unchanged(), || {
        flush_with(&mut bindings, &layout, &mut keep, &mut log)
    }));
    assert!(graphics_clean);

    // Every mutating event resets the clean flag; identical no-op updates preserve it.
    assert!(!bindings.stage_group_for_test(&mut keep, 0, Some(&valid), &[0]));
    assert!(graphics_clean);
    if bindings.stage_group_for_test(&mut keep, 0, Some(&valid2), &[0]) { graphics_clean = false; }
    assert!(!graphics_clean);

    graphics_clean = true;
    if bindings.stage_group_for_test(&mut keep, 0, Some(&valid2), &[16]) { graphics_clean = false; }
    assert!(!graphics_clean);

    graphics_clean = true;
    if bindings.set_immediates(0, &[7, 0, 0, 0]) { graphics_clean = false; }
    assert!(!graphics_clean);
    graphics_clean = true;
    if bindings.set_immediates(0, &[7, 0, 0, 0]) { graphics_clean = false; }
    assert!(graphics_clean);

    if dynamic.set_viewport(0.0, 0.0, 640.0, 480.0, 0.0, 1.0) { graphics_clean = false; }
    assert!(!graphics_clean);
    graphics_clean = true;
    if dynamic.set_scissor(0, 0, 640, 480) { graphics_clean = false; }
    assert!(!graphics_clean);
    graphics_clean = true;
    if dynamic.set_blend_color(1.0, 1.0, 1.0, 1.0) { graphics_clean = false; }
    assert!(!graphics_clean);
    graphics_clean = true;
    if dynamic.set_stencil_ref(1) { graphics_clean = false; }
    assert!(!graphics_clean);

    // Pass/bundle reset wipes cached dynamic and binding state.
    bindings.reset();
    dynamic.reset();
    assert_eq!(bindings.invalid_mask(), 0);
    assert!(dynamic.set_viewport(0.0, 0.0, 640.0, 480.0, 0.0, 1.0));

    // Compute clean flag obeys the identical contract.
    let mut compute_clean = false;
    assert!(!run_clean_check(&mut compute_clean, true, || false));
    assert!(!compute_clean);
    assert!(run_clean_check(&mut compute_clean, true, || true));
    assert!(compute_clean);
    assert!(run_clean_check(&mut compute_clean, true, || false));
    assert!(!run_clean_check(&mut compute_clean, false, || false));
    assert!(!compute_clean);
}

#[test]
fn per_draw_and_dispatch_bounds_checks_still_run_when_clean() {
    let mut graphics_clean = true;
    assert!(run_clean_check(&mut graphics_clean, true, || false));
    assert!(graphics_clean);

    assert_eq!(check_index_range(&(2..4), 0, 8, 2, 8), Ok(4));
    let oob_slice = check_index_range(&(0..5), 0, 8, 2, 8).unwrap_err();
    assert!(oob_slice.contains("0..5") && oob_slice.contains("4 indices"), "{oob_slice}");
    let oob_buf = check_index_range(&(0..4), 4, 8, 2, 10).unwrap_err();
    assert!(oob_buf.contains("0..4"), "{oob_buf}");

    assert!(matches!(
        check_draw_state("RenderPass::draw_indexed_indirect", true, true, false, false, false),
        DrawCheck::Error(msg) if msg.contains("no index buffer"),
    ));
    assert!(matches!(
        check_draw_state("RenderPass::draw_indexed_indirect", true, true, false, false, true),
        DrawCheck::Skip,
    ));
    assert!(matches!(
        check_draw_state("RenderPass::draw_indirect", false, false, false, false, false),
        DrawCheck::Error(msg) if msg.contains("no render pipeline"),
    ));
    assert!(check_vertex_slots("RenderPass::draw", 0b11, 0b01).is_err());

    assert!(validate_draw("RenderPass::draw_indirect", IndirectDrawKind::Draw, BufferUsages::INDIRECT, 4, 1, 16).is_err());
    assert!(validate_draw("RenderPass::draw_indirect", IndirectDrawKind::Draw, BufferUsages::INDIRECT, 2, 1, 32).is_err());
    assert!(validate_draw("RenderPass::draw_indirect", IndirectDrawKind::Draw, BufferUsages::VERTEX, 0, 1, 32).is_err());
    assert!(validate_indirect_index_slice("RenderPass::draw_indexed_indirect", 0, 1, 2, 8).is_err());

    assert!(validate_dispatch(BufferUsages::INDIRECT, 8, 16).is_err());
    assert!(validate_dispatch(BufferUsages::INDIRECT, 2, 32).is_err());
    assert_eq!(validate_dispatch(BufferUsages::INDIRECT, 4, 16), Ok(4));
}

#[test]
fn pass_bindings_flush_enforces_required_groups_and_layout_compatibility() {
    use crate::types::{BindGroupLayoutEntry, BindingType, SamplerBindingType, ShaderStages};

    let sampler_entry = BindGroupLayoutEntry {
        binding: 0,
        visibility: ShaderStages::COMPUTE,
        ty: BindingType::Sampler(SamplerBindingType::Filtering),
        count: None,
    };
    let other_entry = BindGroupLayoutEntry {
        binding: 1,
        visibility: ShaderStages::COMPUTE,
        ty: BindingType::Sampler(SamplerBindingType::Filtering),
        count: None,
    };
    let bgl_a = BindGroupLayout::from_entries_unchecked(&[sampler_entry]);
    let bgl_b = BindGroupLayout::from_entries_unchecked(&[other_entry]);
    let layout = PipelineLayout::try_from_groups(&[Some(&bgl_a), None, Some(&bgl_b)], 0)
        .expect("valid layout")
        .raw;

    let mut group_a = GroupRaw::default();
    group_a.layout_entries = Arc::clone(&bgl_a.entries);
    let group_a = Arc::new(group_a);
    let mut group_b = GroupRaw::default();
    group_b.layout_entries = Arc::clone(&bgl_b.entries);
    let group_b = Arc::new(group_b);

    let mut bindings = PassBindings::new();
    let mut keep = Keep::default();
    let mut log = FlushLog::default();

    // Missing required group 0 fails before calling `apply_group`.
    assert!(!flush_with(&mut bindings, &layout, &mut keep, &mut log));
    assert_eq!(log.applied, 0);

    // Mismatched layout at slot 2 (`group_a` instead of `group_b`) fails before `apply_group`.
    assert!(bindings.stage_group_for_test(&mut keep, 0, Some(&group_a), &[]));
    assert!(bindings.stage_group_for_test(&mut keep, 2, Some(&group_a), &[]));
    assert!(!flush_with(&mut bindings, &layout, &mut keep, &mut log));
    assert_eq!(log.applied, 0);

    // Stale non-empty group in `None` slot 1 is skipped while valid required slots 0 and 2 apply.
    assert!(bindings.stage_group_for_test(&mut keep, 1, Some(&group_a), &[]));
    assert!(bindings.stage_group_for_test(&mut keep, 2, Some(&group_b), &[]));
    assert!(flush_with(&mut bindings, &layout, &mut keep, &mut log));
    assert_eq!(log.applied, 2);
}
