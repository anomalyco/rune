use std::sync::atomic::{AtomicUsize, Ordering};

use super::HostOcclusion;

#[test]
fn default_auto_queries_appkit_on_main_and_reports_not_occluded_on_lease() {
    let occ = HostOcclusion::new();
    let appkit_calls = AtomicUsize::new(0);
    let query = |result: Option<bool>| {
        let calls = &appkit_calls;
        move || {
            calls.fetch_add(1, Ordering::Relaxed);
            result
        }
    };

    assert!(occ.resolve_macos(false, query(Some(true))));
    assert!(!occ.resolve_macos(false, query(Some(false))));
    assert!(!occ.resolve_macos(false, query(None)));
    assert_eq!(appkit_calls.load(Ordering::Relaxed), 3);

    // Off-main lease must never call AppKit and defaults to not occluded.
    assert!(!occ.resolve_macos(true, query(Some(true))));
    assert_eq!(appkit_calls.load(Ordering::Relaxed), 3);
}

#[test]
fn false_override_allows_main_acquire_while_occluded_and_returns_to_auto_once_visible() {
    let occ = HostOcclusion::new();
    let appkit_calls = AtomicUsize::new(0);
    let query = |occluded: bool| {
        let calls = &appkit_calls;
        move || {
            calls.fetch_add(1, Ordering::Relaxed);
            Some(occluded)
        }
    };

    // Unshown window before override: AppKit reports occluded -> Occluded.
    assert!(occ.resolve_macos(false, query(true)));

    // `set_metal_surface_occluded(surface, false)`: acquires while AppKit still reports occluded.
    occ.set(Some(false));
    assert!(!occ.resolve_macos(false, query(true)));
    assert!(!occ.resolve_macos(false, query(true)));

    // Window is ordered in and AppKit reports visible -> acquires and auto-returns to `Auto`.
    assert!(!occ.resolve_macos(false, query(false)));

    // Later the window is genuinely covered again -> back in `Auto`, so AppKit's `true` applies
    // without requiring any manual `None` call.
    assert!(occ.resolve_macos(false, query(true)));
    assert_eq!(appkit_calls.load(Ordering::Relaxed), 5);
}

#[test]
fn covered_resize_and_true_keep_live_appkit_on_main_without_stale_freeze() {
    let occ = HostOcclusion::new();

    // Covered window resized: `Some(false)` permits acquiring while AppKit reports occluded.
    occ.set(Some(false));
    assert!(!occ.resolve_macos(false, || Some(true)));

    // Explicit `None` immediately re-arms AppKit occlusion even while still covered.
    occ.set(None);
    assert!(occ.resolve_macos(false, || Some(true)));

    // `Some(true)` also consults live AppKit on the main thread: occluded while covered,
    // immediately visible once AppKit reports visible (never freezes on a stale `true`).
    occ.set(Some(false));
    assert!(!occ.resolve_macos(false, || Some(true)));
    occ.set(Some(true));
    assert!(occ.resolve_macos(false, || Some(true)));
    assert!(!occ.resolve_macos(false, || Some(false)));

    // Off-main lease still honors explicit `Some(true)` without calling AppKit.
    assert!(occ.resolve_macos(true, || unreachable!("lease must not call AppKit")));
}

#[test]
fn off_main_call_without_lease_does_not_clear_visible_override() {
    let occ = HostOcclusion::new();
    occ.set(Some(false));

    // Off-main call without lease (`occlusion_main_thread()` -> `None`) must not clear `Visible`.
    assert!(!occ.resolve_macos(false, || None));
    assert!(!occ.resolve_macos(false, || Some(true)));

    // Real AppKit visibility still clears back to `Auto`.
    assert!(!occ.resolve_macos(false, || Some(false)));
    assert!(occ.resolve_macos(false, || Some(true)));
}

#[test]
fn off_main_lease_and_reset_relaxed_never_query_appkit_and_restore_auto() {
    let occ = HostOcclusion::new();
    let never = || -> Option<bool> { unreachable!("off-main lease must not touch AppKit") };

    assert!(!occ.resolve_macos(true, never));
    occ.set(Some(false));
    assert!(!occ.resolve_macos(true, never));
    occ.set(Some(true));
    assert!(occ.resolve_macos(true, never));
    occ.set(None);
    assert!(!occ.resolve_macos(true, never));

    occ.set(Some(false));
    occ.reset_relaxed();
    assert!(occ.resolve_macos(false, || Some(true)));
}

#[test]
fn set_metal_surface_occluded_accepts_bool_and_option_without_turbofish() {
    fn exercise(surface: &crate::Surface<'_>) -> [bool; 5] {
        [
            crate::set_metal_surface_occluded(surface, false),
            crate::set_metal_surface_occluded(surface, true),
            crate::set_metal_surface_occluded(surface, None),
            crate::set_metal_surface_occluded(surface, Some(false)),
            crate::set_metal_surface_occluded(surface, Some(true)),
        ]
    }
    let _ = exercise as fn(&crate::Surface<'_>) -> [bool; 5];

    #[cfg(all(feature = "test-gpu-noop", not(target_arch = "wasm32")))]
    {
        use std::num::NonZeroU32;
        use std::ptr::NonNull;
        use raw_window_handle::{
            RawDisplayHandle, RawWindowHandle, XcbDisplayHandle, XcbWindowHandle,
        };

        let instance = crate::Instance::new(crate::InstanceDescriptor::new_without_display_handle());
        let surface = instance
            .create_surface_unsafe(crate::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(RawDisplayHandle::Xcb(XcbDisplayHandle::new(
                    Some(NonNull::dangling()),
                    0,
                ))),
                raw_window_handle: RawWindowHandle::Xcb(XcbWindowHandle::new(
                    NonZeroU32::new(1).unwrap(),
                )),
            })
            .expect("noop surface creation");
        assert_eq!(exercise(&surface), [false; 5]);
    }
}
