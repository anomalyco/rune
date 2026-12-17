//! Unit tests for `LoopUnitsState` buffer recycling, 2×-hysteresis soft trimming, and
//! `rune.render.damage` heap gauge accounting.

#![forbid(unsafe_code)]

use std::sync::Arc;

use bytemuck::Zeroable;

use super::*;
use crate::{KIND_RECT, NO_CLIP};

fn rect_inst(rect: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill: [0.3, 0.5, 0.7, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

#[test]
fn recycles_units_capacity_across_on_prepare_false_and_sync_for_loop() {
    let size = (1280u32, 720u32);
    let mut insts: Vec<Instance> = (0..256usize)
        .map(|i| rect_inst([(i % 16) as f32 * 40.0, (i / 16) as f32 * 30.0, 20.0, 16.0]))
        .collect();
    let mut state = LoopUnitsState::default();
    assert_eq!(state.heap_bytes(), 0);

    let (vec_ptr, vec_cap, arc_ptr) = {
        let u1 = state
            .sync_for_loop((1, size), &insts, &[0], false, false)
            .expect("initial build");
        assert_eq!(**u1, units(&insts, size).unwrap());
        (u1.as_ptr(), u1.capacity(), Arc::as_ptr(u1))
    };
    let bytes = state.heap_bytes();
    assert!(bytes >= 256 * std::mem::size_of::<(std::ops::Range<u32>, [i32; 4])>());
    state.on_prepare(true);

    // Non-arm_loop upload invalidates sync state while keeping the buffer in `Recycled`.
    insts[10].rect = [500.0, 300.0, 32.0, 24.0];
    state.on_prepare(false);
    assert!(state.is_none());
    assert!(matches!(state, LoopUnitsState::Recycled(_)));
    assert_eq!(
        state.heap_bytes(),
        bytes,
        "recycled capacity stays accounted"
    );

    // Next arm_loop rebuilds with fresh bounds into the exact same buffer and Arc (0 allocs).
    insts[20].rect = [600.0, 320.0, 28.0, 18.0];
    {
        let u2 = state
            .sync_for_loop((2, size), &insts, &[20], true, false)
            .expect("recycled rebuild");
        assert_eq!(**u2, units(&insts, size).unwrap());
        assert_eq!(u2.as_ptr(), vec_ptr, "Units Vec buffer must not reallocate");
        assert_eq!(u2.capacity(), vec_cap);
        assert_eq!(Arc::as_ptr(u2), arc_ptr, "unique Arc wrapper reused");
    }
    state.on_prepare(true);

    // Same-key non-arm_loop upload + subsequent arm_loop also reuses without reallocating.
    insts[30].rect = [700.0, 340.0, 24.0, 20.0];
    state.on_prepare(false);
    let u3 = state
        .sync_for_loop((2, size), &insts, &[20], false, false)
        .expect("second recycled rebuild");
    assert_eq!(**u3, units(&insts, size).unwrap());
    assert_eq!(u3.as_ptr(), vec_ptr);
    assert_eq!(u3.capacity(), vec_cap);
    assert_eq!(Arc::as_ptr(u3), arc_ptr);
}

#[test]
fn recycles_on_rejection_and_frame_end_and_releases_on_trim_invalidate_and_shared_arc() {
    let size = (640u32, 480u32);
    let insts: Vec<Instance> = (0..128usize)
        .map(|i| rect_inst([(i % 16) as f32 * 30.0, (i / 16) as f32 * 24.0, 16.0, 12.0]))
        .collect();
    let mut state = LoopUnitsState::default();
    let vec_ptr = {
        let u = state
            .sync_for_loop((1, size), &insts, &[0], false, false)
            .unwrap();
        u.as_ptr()
    };
    let bytes = state.heap_bytes();
    state.on_prepare(true);

    // Rejected arm_loop (`recycle`) invalidates sync state while keeping capacity warm.
    state.recycle();
    assert!(state.is_none());
    assert_eq!(state.heap_bytes(), bytes);
    let u = state
        .sync_for_loop((1, size), &insts, &[0], false, false)
        .unwrap();
    assert_eq!(u.as_ptr(), vec_ptr);

    // Abandoned `PendingUpload` on frame end also recycles capacity.
    state.on_frame_ended();
    assert!(state.is_none());
    assert_eq!(state.heap_bytes(), bytes);
    let u = state
        .sync_for_loop((1, size), &insts, &[0], false, false)
        .unwrap();
    assert_eq!(u.as_ptr(), vec_ptr);
    state.on_prepare(true);

    // `trim_unused` keeps modest `Synced` state and frees parked `Recycled` to 0 B.
    state.trim_unused();
    assert!(state.is_some());
    assert_eq!(state.heap_bytes(), bytes);
    state.on_prepare(false);
    assert_eq!(state.heap_bytes(), bytes);
    state.trim_unused();
    assert!(matches!(state, LoopUnitsState::Unsynced));
    assert_eq!(state.heap_bytes(), 0);

    // `invalidate` drops recycled or live allocations to 0 B.
    let _ = state
        .sync_for_loop((2, size), &insts, &[0], false, false)
        .unwrap();
    state.on_prepare(false);
    assert!(state.heap_bytes() > 0);
    state.invalidate();
    assert_eq!(state.heap_bytes(), 0);

    // Shared `Arc` is never mutated or recycled while another handle exists.
    let _ = state
        .sync_for_loop((4, size), &insts, &[0], false, false)
        .unwrap();
    state.on_prepare(true);
    let shared = match &state {
        LoopUnitsState::Synced { units: arc, .. } => Arc::clone(arc),
        _ => panic!("expected Synced"),
    };
    let snapshot = (*shared).clone();
    state.on_prepare(false);
    assert!(matches!(state, LoopUnitsState::Unsynced));
    assert_eq!(state.heap_bytes(), 0);
    assert_eq!(*shared, snapshot);
}

#[test]
fn trim_unused_applies_2x_hysteresis_shrink_to_synced_and_pending_upload() {
    let size = (1280u32, 720u32);
    let burst: Vec<Instance> = (0..4096usize)
        .map(|i| rect_inst([(i % 64) as f32 * 16.0, (i / 64) as f32 * 10.0, 12.0, 8.0]))
        .collect();
    let small: Vec<Instance> = burst[..100].to_vec();
    let mut state = LoopUnitsState::default();

    // Burst to 4096 entries, then rebuild for 100 entries reusing the 4096+ capacity.
    let _ = state
        .sync_for_loop((1, size), &burst, &[0], false, false)
        .unwrap();
    state.on_prepare(true);
    state.on_prepare(false);
    let _ = state
        .sync_for_loop((2, size), &small, &[0], false, false)
        .unwrap();
    state.on_prepare(true);
    let spiked_bytes = state.heap_bytes();
    assert!(spiked_bytes >= 4096 * std::mem::size_of::<(std::ops::Range<u32>, [i32; 4])>());

    // First `trim_unused` shrinks >2× oversized `Synced` capacity down to floor 1024 while keeping entries.
    state.trim_unused();
    let trimmed_bytes = state.heap_bytes();
    assert!(
        trimmed_bytes < spiked_bytes,
        "oversized Synced buffer must shrink"
    );
    assert!(trimmed_bytes >= 1024 * std::mem::size_of::<(std::ops::Range<u32>, [i32; 4])>());
    match &state {
        LoopUnitsState::Synced { units: arc, .. } => {
            assert_eq!(**arc, units(&small, size).unwrap())
        }
        _ => panic!("expected Synced after trim_unused"),
    }

    // Second `trim_unused` does not thrash (2× hysteresis).
    state.trim_unused();
    assert_eq!(state.heap_bytes(), trimmed_bytes);

    // Same 2× hysteresis applies to uniquely owned `PendingUpload`.
    let _ = state
        .sync_for_loop((3, size), &burst, &[0], false, false)
        .unwrap();
    let _ = state
        .sync_for_loop((4, size), &small, &[0], false, false)
        .unwrap();
    let pending_spiked = state.heap_bytes();
    assert!(pending_spiked >= 4096 * std::mem::size_of::<(std::ops::Range<u32>, [i32; 4])>());
    state.trim_unused();
    assert!(state.heap_bytes() < pending_spiked);
    match &state {
        LoopUnitsState::PendingUpload { units: arc, .. } => {
            assert_eq!(**arc, units(&small, size).unwrap());
        }
        _ => panic!("expected PendingUpload after trim_unused"),
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn damage_state_accounts_recycled_loop_units_and_releases_on_trim_and_clear() {
    let size = (640u32, 480u32);
    let insts: Vec<Instance> = (0..128usize)
        .map(|i| rect_inst([(i % 16) as f32 * 30.0, (i / 16) as f32 * 24.0, 16.0, 12.0]))
        .collect();
    let mut d = crate::damaged::DamageState::default();
    let _ = d
        .loop_units
        .sync_for_loop((1, size), &insts, &[0], false, false)
        .unwrap();
    d.loop_units.on_prepare(true);
    d.loop_units.on_prepare(false);
    d.sync_gauge();

    let recycled_bytes = d.loop_units.heap_bytes();
    assert!(recycled_bytes > 0);
    assert_eq!(d.heap_bytes(), recycled_bytes);
    if procwatch::gauges_enabled() {
        assert_eq!(d.gauge_bytes(), recycled_bytes);
    }

    // Periodic soft trim drops recycled buffer to 0 B and syncs `rune.render.damage`.
    d.trim_unused();
    assert_eq!(d.loop_units.heap_bytes(), 0);
    assert_eq!(d.heap_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(d.gauge_bytes(), 0);
    }

    // `clear_retained` (idle rest) also releases recycled loop units to 0 B.
    let _ = d
        .loop_units
        .sync_for_loop((2, size), &insts, &[0], false, false)
        .unwrap();
    d.loop_units.on_prepare(false);
    d.sync_gauge();
    assert!(d.heap_bytes() > 0);
    drop(d.clear_retained());
    assert_eq!(d.loop_units.heap_bytes(), 0);
    assert_eq!(d.heap_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(d.gauge_bytes(), 0);
    }
}
