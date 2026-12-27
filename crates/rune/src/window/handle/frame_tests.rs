//! Residency publication on [`WindowHandle`]: owner totals and the `LayerSurfaces` breakdown are
//! published and read as one pair.

use super::*;
use crate::render::residency::{LayerSurfaceClass, LayerTally, ResourceOwner};

/// A synthetic publication whose `owners.layer_surfaces` and breakdown come from one tally.
fn walk(window_id: u64, bytes: u64) -> (WindowResidency, LayerSurfacePools) {
    let mut snap = WindowResidency::new(7, window_id);
    let mut pools = LayerSurfacePools::ZERO;
    {
        let owner = snap.owner_mut(ResourceOwner::LayerSurfaces);
        let mut tally = LayerTally::new(owner, Some(&mut pools));
        tally.add_pinned(LayerSurfaceClass::ActiveMonolithic, bytes, bytes, 1);
        tally.add_evictable(LayerSurfaceClass::Spare, bytes / 2, 0, 1);
    }
    snap.owner_mut(ResourceOwner::GpuGlyphAtlas)
        .add_pinned(4096, 1024, 1);
    (snap, pools)
}

fn detailed(window_id: u64, bytes: u64) -> ResidencySample {
    let (snap, pools) = walk(window_id, bytes);
    ResidencySample::new(snap, Some(pools))
}

#[test]
fn residency_sample_is_absent_until_published_and_after_clear() {
    let handle = WindowHandle::new("residency-empty");
    assert_eq!(
        handle.residency_detail(),
        ResidencyDetail::Owners,
        "owner totals by default"
    );
    assert_eq!(handle.residency_sample(), None);
    assert_eq!(
        (handle.residency(), handle.gpu_resource_usage()),
        (None, None)
    );

    let sample = detailed(1, 8192);
    handle.sync_gpu_snapshots(Some(sample), Some(GpuResourceUsage::default()));
    assert_eq!(handle.residency_sample(), Some(sample));
    assert_eq!(handle.residency(), Some(sample.residency()));

    // GPU release, loss, or close: residency, breakdown, and usage clear together.
    handle.sync_gpu_snapshots(None, None);
    assert_eq!(handle.residency_sample(), None);
    assert_eq!(
        (handle.residency(), handle.gpu_resource_usage()),
        (None, None)
    );
}

#[test]
fn a_publication_replaces_owners_and_breakdown_together() {
    let handle = WindowHandle::new("residency-pair");
    let usage = Some(GpuResourceUsage::default());
    let (a, b) = (detailed(1, 8192), detailed(1, 65536));

    handle.sync_gpu_snapshots(Some(a), usage);
    let read = handle.residency_sample().expect("published");
    assert_eq!(read, a);
    assert!(read.reconciles());

    handle.sync_gpu_snapshots(Some(b), usage);
    let read = handle.residency_sample().expect("published");
    assert_eq!(
        (read.residency(), read.layer_pools()),
        (b.residency(), b.layer_pools())
    );
    assert!(read.reconciles());

    // A usage-only update keeps the pair as it is.
    handle.set_gpu_resource_usage(None);
    assert_eq!(handle.residency_sample(), Some(b));

    // An owner-only publication has no breakdown; B's is not carried over onto it.
    let owners = ResidencySample::owners(walk(1, 1024).0);
    handle.sync_gpu_snapshots(Some(owners), usage);
    let read = handle.residency_sample().expect("published");
    assert_eq!(
        read.layer_pools(),
        None,
        "no backfill from an earlier publication"
    );
    assert_eq!(read.residency(), owners.residency());

    // A later detailed publication brings a breakdown back.
    handle.sync_gpu_snapshots(Some(a), usage);
    assert_eq!(handle.residency_sample(), Some(a));
}

#[test]
fn owners_detail_drops_the_stored_breakdown_at_once() {
    let handle = WindowHandle::new("residency-detail");
    handle.set_residency_detail(ResidencyDetail::LayerPools);
    assert_eq!(handle.residency_detail(), ResidencyDetail::LayerPools);
    let sample = detailed(3, 4096);
    handle.sync_gpu_snapshots(Some(sample), None);
    assert_eq!(handle.residency_sample(), Some(sample));

    handle.set_residency_detail(ResidencyDetail::Owners);
    assert_eq!(handle.residency_detail(), ResidencyDetail::Owners);
    let read = handle.residency_sample().expect("owner totals stay");
    assert_eq!(
        (read.residency(), read.layer_pools()),
        (sample.residency(), None)
    );

    // Detail is per window: another handle keeps its own setting.
    let other = WindowHandle::new("residency-other");
    handle.set_residency_detail(ResidencyDetail::LayerPools);
    assert_eq!(other.residency_detail(), ResidencyDetail::Owners);
}

/// A reader racing a publisher always sees owners and breakdown from one publication.
#[test]
fn concurrent_reads_never_mix_two_publications() {
    let handle = WindowHandle::new("residency-race");
    let (a, b) = (detailed(9, 8192), detailed(9, 1 << 20));
    handle.sync_gpu_snapshots(Some(a), None);
    std::thread::scope(|s| {
        s.spawn(|| {
            for i in 0..20_000 {
                handle.sync_gpu_snapshots(Some(if i % 2 == 0 { b } else { a }), None);
            }
        });
        for _ in 0..20_000 {
            let read = handle.residency_sample().expect("published");
            assert!(read == a || read == b, "mixed publication: {read:?}");
            assert!(read.reconciles());
        }
    });
}

fn vanish_snapshot(placement: Option<crate::windows::WindowPlacement>) -> VanishSnapshot {
    VanishSnapshot {
        placement,
        #[cfg(target_os = "macos")]
        restorable_state: None,
    }
}

#[test]
fn vanish_snapshot_preserves_first_placement_until_cleared() {
    use std::cell::Cell;
    use crate::windows::WindowPlacement;

    let handle = WindowHandle::new("vanish-placement");
    let full_screen = WindowPlacement {
        position: (0, 0),
        content_position: (0, 0),
        content_size: (2880, 1800),
        scale: 2.0,
        full_screen: true,
        ..WindowPlacement::default()
    };
    let exiting = WindowPlacement {
        full_screen: false,
        ..full_screen
    };

    assert!(!handle.is_vanished());
    let live_calls = Cell::new(0);
    assert_eq!(
        handle.resolve_live_placement(|| {
            live_calls.set(live_calls.get() + 1);
            Some(full_screen)
        }),
        Some(full_screen),
    );
    assert_eq!(live_calls.get(), 1);

    // First vanish captures the pre-hide full-screen placement before hiding triggers exit.
    handle.capture_vanish_snapshot(|| vanish_snapshot(Some(full_screen)));
    assert!(handle.is_vanished());
    assert_eq!(
        handle.resolve_live_placement(|| {
            live_calls.set(live_calls.get() + 1);
            Some(exiting)
        }),
        Some(full_screen),
    );
    assert_eq!(live_calls.get(), 1, "vanished placement must bypass the exiting live window");

    // Repeated vanish calls during the same quit keep the original snapshot without resampling.
    let resampled = Cell::new(false);
    handle.capture_vanish_snapshot(|| {
        resampled.set(true);
        vanish_snapshot(Some(exiting))
    });
    assert!(!resampled.get());

    // `Host::publish` (`set_shown(true)`) and `terminate_in_turn` (`mark_closed`) must not wipe it
    // before `on_quit` / `on_close` finish reading placement.
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    handle.set_shown(true);
    handle.mark_closed(None);
    assert_eq!(handle.resolve_live_placement(|| Some(exiting)), Some(full_screen));
    // A handle with no live native window still reports `None` as closed.
    assert_eq!(handle.placement(), None);

    // Re-showing, recreating, or detaching clears the snapshot so live sampling resumes.
    handle.clear_vanish_snapshot();
    assert!(!handle.is_vanished());
    assert_eq!(handle.resolve_live_placement(|| Some(exiting)), Some(exiting));

    // A `None` placement snapshot (e.g. Wayland) still marks the handle vanished and falls back.
    handle.capture_vanish_snapshot(|| vanish_snapshot(None));
    assert!(handle.is_vanished());
    assert_eq!(handle.resolve_live_placement(|| None), None);
    assert_eq!(handle.resolve_live_placement(|| Some(exiting)), Some(exiting));
}

#[test]
fn vanish_snapshot_wiring_captures_before_hide_and_guards_idle_placement() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune-host/src/window");
    let any_host = std::fs::read_to_string(root.join("host/any_host.rs")).expect("read any_host.rs");
    let vanish_fn = any_host
        .split("fn vanish(&mut self)")
        .nth(1)
        .and_then(|s| s.split("fn release_window_hook").next())
        .expect("locate Host::vanish");
    let capture_pos = vanish_fn.find("capture_vanish_snapshot").expect("vanish captures snapshot");
    let hide_pos = vanish_fn.find("w.hide();").expect("vanish hides window");
    assert!(capture_pos < hide_pos, "Host::vanish must capture placement before w.hide()");

    let placement = std::fs::read_to_string(root.join("placement.rs")).expect("read placement.rs");
    let idle_fn = placement
        .split("pub fn idle_placement(")
        .nth(1)
        .and_then(|s| s.split("pub fn placement_to_reopen_state(").next())
        .expect("locate Host::idle_placement");
    assert!(idle_fn.contains("self.native_handle.is_vanished()"));

    let show = std::fs::read_to_string(root.join("host/lifecycle/show.rs")).expect("read show.rs");
    assert!(show.contains("self.native_handle.clear_vanish_snapshot();"));
    let close = std::fs::read_to_string(root.join("host/lifecycle/close.rs")).expect("read close.rs");
    assert!(close.contains("self.native_handle.clear_vanish_snapshot();"));
}
