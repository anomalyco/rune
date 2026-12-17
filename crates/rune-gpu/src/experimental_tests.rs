//! Unit tests for `crate::experimental` feature filtering, resolution, and process-wide state.

use std::sync::Mutex;

use super::{choose, clear, current, filter, filter_with, is_enabled, resolve, resolve_with};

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
    // GPU operations are executed here.
    unsafe { crate::ExperimentalFeatures::enabled() }
}

#[test]
fn choose_tracks_effective_changes_and_clear_resets_to_disabled() {
    let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = ResetGuard(current());

    clear();
    assert!(!current().is_enabled());
    assert!(!is_enabled());
    assert!(!choose(crate::ExperimentalFeatures::disabled()));

    assert!(choose(enabled_token()));
    assert!(current().is_enabled());
    assert!(is_enabled());
    assert!(!choose(enabled_token()));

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
        all_exp.contains(crate::Features::EXPERIMENTAL_MESH_SHADER),
        "sanity check: EXPERIMENTAL_MESH_SHADER is part of all_experimental_mask",
    );

    let stable = crate::Features::TIMESTAMP_QUERY
        | crate::Features::IMMEDIATES
        | crate::Features::POLYGON_MODE_LINE;
    let mixed = stable | all_exp;

    assert_eq!(filter_with(mixed, crate::ExperimentalFeatures::disabled()), stable);
    assert_eq!(filter_with(all_exp, crate::ExperimentalFeatures::disabled()), crate::Features::empty());
    assert_eq!(filter_with(mixed, enabled_token()), mixed);
}

#[test]
fn resolve_with_matrix_covers_opt_out_opt_in_and_least_privilege() {
    let all_exp = crate::Features::all_experimental_mask();
    let stable = crate::Features::TIMESTAMP_QUERY | crate::Features::DUAL_SOURCE_BLENDING;
    let mesh = crate::Features::EXPERIMENTAL_MESH_SHADER;

    let (req, tok) = resolve_with(stable | mesh, stable | mesh, crate::ExperimentalFeatures::disabled());
    assert_eq!(req, stable);
    assert!(!tok.is_enabled());

    let (req, tok) = resolve_with(stable | mesh, stable | mesh, enabled_token());
    assert_eq!(req, stable | mesh);
    assert!(tok.is_enabled());

    let (req, tok) = resolve_with(stable | all_exp, all_exp, enabled_token());
    assert_eq!(req, all_exp);
    assert!(tok.is_enabled());

    let (req, tok) = resolve_with(stable, stable | mesh, enabled_token());
    assert_eq!(req, stable);
    assert!(!tok.is_enabled());

    let (req, tok) = resolve_with(stable | mesh, stable, enabled_token());
    assert_eq!(req, stable);
    assert!(!tok.is_enabled());
}

#[test]
fn resolve_and_filter_follow_process_wide_state() {
    let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = ResetGuard(current());

    let mesh = crate::Features::EXPERIMENTAL_MESH_SHADER;
    let stable = crate::Features::TIMESTAMP_QUERY;

    clear();
    assert_eq!(filter(stable | mesh), stable);
    let (req_off, tok_off) = resolve(stable | mesh, stable | mesh);
    assert_eq!(req_off, stable);
    assert!(!tok_off.is_enabled());

    assert!(choose(enabled_token()));
    assert_eq!(filter(stable | mesh), stable | mesh);
    let (req_on, tok_on) = resolve(stable | mesh, stable | mesh);
    assert_eq!(req_on, stable | mesh);
    assert!(tok_on.is_enabled());
}
