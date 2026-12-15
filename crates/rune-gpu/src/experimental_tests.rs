//! Unit tests for `crate::experimental` feature filtering, resolution, and process-wide state.

use std::sync::Mutex;

use super::{choose, clear, current, filter, filter_with, is_enabled, resolve, resolve_with};

/// Serializes tests that touch the process-wide experimental token static.
static TEST_LOCK: Mutex<()> = Mutex::new(());

struct ResetGuard(crate::ExperimentalFeatures);

impl Drop for ResetGuard {
    fn drop(&mut self) {
        let _changed = choose(self.0);
    }
}

#[allow(unsafe_code)]
fn enabled_token() -> crate::ExperimentalFeatures {
    // SAFETY: Pure unit test verifying token propagation and bitmask filtering; no experimental
    // GPU operations with UB bugs are executed here.
    unsafe { crate::ExperimentalFeatures::enabled() }
}

#[test]
fn choose_tracks_effective_changes_and_clear_resets_to_disabled() {
    let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = ResetGuard(current());

    clear();
    assert!(!current().is_enabled());
    assert!(!is_enabled());
    assert!(
        !choose(crate::ExperimentalFeatures::disabled()),
        "repeating disabled is a no-op",
    );

    assert!(choose(enabled_token()));
    assert!(current().is_enabled());
    assert!(is_enabled());
    assert!(
        !choose(enabled_token()),
        "repeating enabled is a no-op",
    );

    assert!(choose(crate::ExperimentalFeatures::disabled()));
    assert!(!current().is_enabled());
    assert!(!is_enabled());
    assert!(!choose(crate::ExperimentalFeatures::disabled()));

    assert!(choose(enabled_token()));
    clear();
    assert!(!is_enabled());
}

#[test]
fn filter_with_strips_all_experimental_bits_only_when_disabled() {
    let all_exp = crate::Features::all_experimental_mask();
    assert!(
        all_exp.contains(crate::Features::EXPERIMENTAL_RAY_QUERY),
        "sanity check: EXPERIMENTAL_RAY_QUERY is part of all_experimental_mask",
    );
    assert!(
        all_exp.contains(crate::Features::EXPERIMENTAL_MESH_SHADER),
        "sanity check: EXPERIMENTAL_MESH_SHADER is part of all_experimental_mask",
    );

    let stable = crate::Features::TIMESTAMP_QUERY
        | crate::Features::IMMEDIATES
        | crate::Features::POLYGON_MODE_LINE;
    let mixed = stable | all_exp;

    assert_eq!(
        filter_with(mixed, crate::ExperimentalFeatures::disabled()),
        stable,
        "disabled must drop every experimental bit while preserving stable bits",
    );
    assert_eq!(
        filter_with(all_exp, crate::ExperimentalFeatures::disabled()),
        crate::Features::empty(),
    );
    assert_eq!(
        filter_with(mixed, enabled_token()),
        mixed,
        "enabled must keep every requested experimental bit",
    );
}

#[test]
fn resolve_with_matrix_covers_opt_out_opt_in_and_least_privilege() {
    let all_exp = crate::Features::all_experimental_mask();
    let stable = crate::Features::TIMESTAMP_QUERY | crate::Features::DUAL_SOURCE_BLENDING;
    let ray = crate::Features::EXPERIMENTAL_RAY_QUERY;
    let mesh = crate::Features::EXPERIMENTAL_MESH_SHADER;

    // 1. Default (disabled): adapter supports ray + mesh, compositor asks for both.
    let (req, tok) = resolve_with(
        stable | ray | mesh,
        stable | ray | mesh,
        crate::ExperimentalFeatures::disabled(),
    );
    assert_eq!(req, stable);
    assert!(!tok.is_enabled());

    // 2. Enabled: adapter supports ray, compositor asks for ray + mesh.
    let (req, tok) = resolve_with(stable | ray, stable | ray | mesh, enabled_token());
    assert_eq!(req, stable | ray);
    assert!(tok.is_enabled());

    // 3. Enabled: adapter supports all experimental bits, compositor asks for all.
    let (req, tok) = resolve_with(stable | all_exp, all_exp, enabled_token());
    assert_eq!(req, all_exp);
    assert!(tok.is_enabled());

    // 4. Enabled, adapter lacks requested experimental bit: least privilege keeps token disabled.
    let (req, tok) = resolve_with(stable, stable | ray, enabled_token());
    assert_eq!(req, stable);
    assert!(!tok.is_enabled());

    // 5. Enabled, adapter has ray, compositor asks only for stable bits: token stays disabled.
    let (req, tok) = resolve_with(stable | ray, stable, enabled_token());
    assert_eq!(req, stable);
    assert!(!tok.is_enabled());
}

#[test]
fn resolve_and_filter_follow_process_wide_state_and_gate_limits() {
    let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = ResetGuard(current());

    let ray = crate::Features::EXPERIMENTAL_RAY_QUERY;
    let mesh = crate::Features::EXPERIMENTAL_MESH_SHADER;
    let stable = crate::Features::TIMESTAMP_QUERY;
    let mut adapter_limits = crate::Limits::default();
    adapter_limits.max_blas_primitive_count = 1024;
    adapter_limits.max_blas_geometry_count = 64;
    adapter_limits.max_tlas_instance_count = 256;
    adapter_limits.max_acceleration_structures_per_shader_stage = 8;
    adapter_limits.max_task_workgroup_total_count = 512;

    clear();
    assert_eq!(filter(stable | ray), stable);
    let (req_off, tok_off) = resolve(stable | ray | mesh, stable | ray | mesh);
    assert_eq!(req_off, stable);
    assert!(!tok_off.is_enabled());
    let limits_off = crate::limits::apply_with(
        crate::Limits::default(),
        &adapter_limits,
        req_off,
        |adapter, limits| *limits = adapter.clone(),
    );
    assert_eq!(limits_off.max_blas_primitive_count, 0);
    assert_eq!(limits_off.max_blas_geometry_count, 0);
    assert_eq!(limits_off.max_tlas_instance_count, 0);
    assert_eq!(limits_off.max_acceleration_structures_per_shader_stage, 0);
    assert_eq!(limits_off.max_task_workgroup_total_count, 0);

    assert!(choose(enabled_token()));
    assert_eq!(filter(stable | ray), stable | ray);
    let (req_on, tok_on) = resolve(stable | ray, stable | ray | mesh);
    assert_eq!(req_on, stable | ray);
    assert!(tok_on.is_enabled());
    let limits_on = crate::limits::apply_with(
        crate::Limits::default(),
        &adapter_limits,
        req_on,
        |adapter, limits| *limits = adapter.clone(),
    );
    assert_eq!(limits_on.max_blas_primitive_count, 1024);
    assert_eq!(limits_on.max_blas_geometry_count, 64);
    assert_eq!(limits_on.max_tlas_instance_count, 256);
    assert_eq!(limits_on.max_acceleration_structures_per_shader_stage, 8);
    assert_eq!(
        limits_on.max_task_workgroup_total_count, 0,
        "unsupported mesh shader limit stays gated to 0",
    );
}
