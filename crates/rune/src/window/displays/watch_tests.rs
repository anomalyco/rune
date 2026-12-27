use super::*;

fn display(name: &str, position: (i32, i32), size: (u32, u32), scale: f64, primary: bool) -> Display {
    Display {
        id: None,
        name: Some(name.into()),
        position,
        size,
        scale,
        primary,
    }
}

#[test]
fn display_changes_are_told_as_removals_then_changes_then_additions() {
    let a = display("DP-1", (0, 0), (2560, 1440), 1.0, true);
    let b = display("HDMI-1", (2560, 0), (1920, 1080), 1.0, false);
    let c_old = display("DP-2", (4480, 0), (3840, 2160), 2.0, false);

    let b_changed = display("HDMI-1", (0, 0), (1080, 1920), 1.5, true);
    let d_added = display("eDP-1", (1080, 0), (2880, 1800), 2.0, false);

    let events = diff_displays(&[a.clone(), b, c_old.clone()], &[d_added.clone(), b_changed.clone()]);
    assert_eq!(
        events,
        vec![
            DisplayEvent::Removed(a),
            DisplayEvent::Removed(c_old),
            DisplayEvent::Changed(b_changed),
            DisplayEvent::Added(d_added),
        ],
    );
}

#[test]
fn diff_displays_emits_nothing_when_unchanged() {
    let list = vec![
        display("DP-1", (0, 0), (2560, 1440), 1.25, true),
        display("DP-2", (2048, 0), (1920, 1080), 1.0, false),
    ];
    assert!(diff_displays(&list, &list).is_empty());
}

#[test]
fn diff_displays_detects_scale_size_position_and_primary_changes() {
    let base = display("DP-1", (0, 0), (2560, 1440), 1.0, true);
    let cases = [
        display("DP-1", (100, 0), (2560, 1440), 1.0, true),
        display("DP-1", (0, 0), (1440, 2560), 1.0, true),
        display("DP-1", (0, 0), (2560, 1440), 1.5, true),
        display("DP-1", (0, 0), (2560, 1440), 1.0, false),
    ];
    for changed in cases {
        assert_eq!(
            diff_displays(std::slice::from_ref(&base), std::slice::from_ref(&changed)),
            vec![DisplayEvent::Changed(changed)],
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn display_watch_updates_remembered_displays_before_invoking_hooks() {
    use std::cell::RefCell;
    use std::rc::Rc;

    crate::window::displays::reset();
    let d1 = display("DP-1", (0, 0), (1920, 1080), 1.0, true);
    let d2 = display("DP-2", (1920, 0), (2560, 1440), 1.5, false);
    crate::window::displays::remember(std::slice::from_ref(&d1));

    #[allow(clippy::type_complexity)]
    let seen: Rc<RefCell<Vec<(DisplayEvent, Vec<Display>, Vec<Display>)>>> = Rc::default();
    let seen_cb = seen.clone();
    let mut watch = DisplayWatch::test_with_hook(vec![d1.clone()], move |event, all| {
        seen_cb.borrow_mut().push((event.clone(), all.to_vec(), crate::displays()));
    });

    // Identical snapshot does not fire the hook.
    watch.apply_snapshot(vec![d1.clone()]);
    assert!(seen.borrow().is_empty());

    // Added display updates rune::displays() before the callback runs.
    watch.apply_snapshot(vec![d1.clone(), d2.clone()]);
    let records = seen.borrow();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].0, DisplayEvent::Added(d2.clone()));
    assert_eq!(records[0].1, vec![d1.clone(), d2.clone()]);
    assert_eq!(records[0].2, vec![d1, d2], "rune::displays() must already reflect the new snapshot");

    drop(records);
    watch.shutdown();
    crate::window::displays::reset();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn startup_first_read_reports_removed_and_added_from_initial_list() {
    use std::cell::RefCell;
    use std::rc::Rc;

    crate::window::displays::reset();
    let a = display("DP-1", (0, 0), (2560, 1440), 1.0, true);
    let b = display("HDMI-1", (2560, 0), (1920, 1080), 1.0, false);
    let c = display("DP-2", (2560, 0), (3840, 2160), 2.0, false);
    crate::window::displays::remember(&[a.clone(), b.clone()]);

    // Unplug B and plug C between factory enumeration and watch registration.
    #[allow(clippy::type_complexity)]
    let seen: Rc<RefCell<Vec<(DisplayEvent, Vec<Display>, Vec<Display>)>>> = Rc::default();
    let seen_cb = seen.clone();
    let mut watch = DisplayWatch::test_with_hook(Vec::new(), move |event, all| {
        seen_cb.borrow_mut().push((event.clone(), all.to_vec(), crate::displays()));
    });
    watch.seed_from_optional_first_read(
        Some(&[a.clone(), b.clone()]),
        vec![a.clone(), c.clone()],
        || panic!("fallback should not run when first_read is non-empty"),
    );

    let records = seen.borrow();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].0, DisplayEvent::Removed(b.clone()));
    assert_eq!(records[0].1, vec![a.clone(), c.clone()]);
    assert_eq!(records[0].2, vec![a.clone(), c.clone()]);
    assert_eq!(records[1].0, DisplayEvent::Added(c.clone()));
    assert_eq!(records[1].1, vec![a.clone(), c.clone()]);
    assert_eq!(records[1].2, vec![a.clone(), c]);
    drop(records);
    watch.shutdown();

    // Unplug B only: hooks still receive Removed(B).
    crate::window::displays::remember(&[a.clone(), b.clone()]);
    let removed_only: Rc<RefCell<Vec<DisplayEvent>>> = Rc::default();
    let removed_cb = removed_only.clone();
    let mut watch = DisplayWatch::test_with_hook(Vec::new(), move |event, _| {
        removed_cb.borrow_mut().push(event.clone());
    });
    watch.seed_from_optional_first_read(
        Some(&[a.clone(), b.clone()]),
        vec![a.clone()],
        || panic!("fallback should not run when first_read is non-empty"),
    );
    assert_eq!(*removed_only.borrow(), vec![DisplayEvent::Removed(b)]);
    assert_eq!(crate::displays(), vec![a]);
    watch.shutdown();
    crate::window::displays::reset();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn startup_first_read_reports_changes_and_sole_output_removal_when_authoritative() {
    use std::cell::RefCell;
    use std::rc::Rc;

    crate::window::displays::reset();
    let a = display("DP-1", (0, 0), (2560, 1440), 1.0, true);
    let a_rescaled = display("DP-1", (0, 0), (2560, 1440), 1.5, true);
    let b = display("HDMI-1", (2560, 0), (1920, 1080), 1.0, false);

    // Unchanged first read stays silent.
    let seen: Rc<RefCell<Vec<DisplayEvent>>> = Rc::default();
    let seen_cb = seen.clone();
    let mut watch = DisplayWatch::test_with_hook(Vec::new(), move |event, _| {
        seen_cb.borrow_mut().push(event.clone());
    });
    watch.seed_from_first_read(Some(&[a.clone(), b.clone()]), vec![a.clone(), b.clone()]);
    assert!(seen.borrow().is_empty());

    // Scale change + removal between factory enumeration and watch registration.
    watch.seed_from_first_read(Some(&[a.clone(), b.clone()]), vec![a_rescaled.clone()]);
    assert_eq!(
        *seen.borrow(),
        vec![DisplayEvent::Removed(b), DisplayEvent::Changed(a_rescaled.clone())],
    );

    // Authoritative empty first read (Windows / macOS / X11) reports sole output removed.
    seen.borrow_mut().clear();
    watch.seed_from_first_read(Some(std::slice::from_ref(&a_rescaled)), Vec::new());
    assert_eq!(*seen.borrow(), vec![DisplayEvent::Removed(a_rescaled)]);
    assert!(crate::displays().is_empty());

    watch.shutdown();
    crate::window::displays::reset();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn startup_empty_optional_first_read_keeps_initial_until_watch_reads() {
    use std::cell::RefCell;
    use std::rc::Rc;

    crate::window::displays::reset();
    let a = display("DP-1", (0, 0), (2560, 1440), 1.0, true);
    let b = display("HDMI-1", (2560, 0), (1920, 1080), 1.0, false);
    crate::window::displays::remember(&[a.clone(), b.clone()]);

    let seen: Rc<RefCell<Vec<DisplayEvent>>> = Rc::default();
    let seen_cb = seen.clone();
    let mut watch = DisplayWatch::test_with_hook(Vec::new(), move |event, _| {
        seen_cb.borrow_mut().push(event.clone());
    });
    watch.seed_from_optional_first_read(
        Some(&[a.clone(), b.clone()]),
        Vec::new(),
        || panic!("fallback should not run when initial is Some"),
    );
    assert!(seen.borrow().is_empty(), "empty watch read must keep initial list without emitting removals");

    // Once the watch later reads [A], B is reported removed.
    watch.apply_snapshot(vec![a.clone()]);
    assert_eq!(*seen.borrow(), vec![DisplayEvent::Removed(b)]);
    assert_eq!(crate::displays(), vec![a]);

    watch.shutdown();
    crate::window::displays::reset();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn startup_without_initial_seeds_snapshot_without_firing_hooks() {
    use std::cell::RefCell;
    use std::rc::Rc;

    crate::window::displays::reset();
    let a = display("DP-1", (0, 0), (2560, 1440), 1.0, true);
    let b = display("HDMI-1", (2560, 0), (1920, 1080), 1.0, false);

    let seen: Rc<RefCell<Vec<DisplayEvent>>> = Rc::default();
    let seen_cb = seen.clone();
    let mut watch = DisplayWatch::test_with_hook(Vec::new(), move |event, _| {
        seen_cb.borrow_mut().push(event.clone());
    });
    watch.seed_from_optional_first_read(
        None,
        vec![a.clone(), b.clone()],
        || panic!("fallback should not run when first_read is non-empty"),
    );
    assert!(seen.borrow().is_empty());
    assert_eq!(crate::displays(), vec![a.clone(), b.clone()]);

    // Empty optional first read with initial == None uses fallback and stays silent.
    let fallback_called = Rc::new(RefCell::new(false));
    let fallback_flag = fallback_called.clone();
    watch.seed_from_optional_first_read(None, Vec::new(), || {
        *fallback_flag.borrow_mut() = true;
        vec![a.clone()]
    });
    assert!(*fallback_called.borrow());
    assert!(seen.borrow().is_empty());

    // Subsequent removal diffs against the fallback snapshot.
    watch.apply_snapshot(Vec::new());
    assert_eq!(*seen.borrow(), vec![DisplayEvent::Removed(a)]);

    watch.shutdown();
    crate::window::displays::reset();
}

#[test]
fn diff_displays_tracks_synthetic_display_ids_independently_of_names() {
    let left = Display {
        id: Some(crate::DisplayId::from_raw(1)),
        name: Some("headless".into()),
        position: (0, 0),
        size: (1920, 1080),
        scale: 1.0,
        primary: true,
    };
    let right = Display {
        id: Some(crate::DisplayId::from_raw(2)),
        name: Some("headless".into()),
        position: (1920, 0),
        size: (2560, 1440),
        scale: 2.0,
        primary: false,
    };
    let right_resized = Display { size: (3840, 2160), ..right.clone() };
    let third = Display {
        id: Some(crate::DisplayId::from_raw(3)),
        name: Some("headless".into()),
        position: (5760, 0),
        size: (1920, 1080),
        scale: 1.0,
        primary: false,
    };

    let events = diff_displays(&[left.clone(), right], &[right_resized.clone(), third.clone()]);
    assert_eq!(
        events,
        vec![
            DisplayEvent::Removed(left),
            DisplayEvent::Changed(right_resized),
            DisplayEvent::Added(third),
        ],
    );
}

#[cfg(target_os = "windows")]
#[test]
#[allow(unsafe_code)]
fn win32_display_watch_receives_wm_displaychange_and_coalesces() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        SPI_SETWORKAREA, SendMessageW, WM_DISPLAYCHANGE, WM_SETTINGCHANGE,
    };

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = wakes.clone();
    let watch = win32::Win32DisplayWatch::new(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    }))
    .expect("create hidden Win32 display watch window");

    // SAFETY: `watch.hwnd()` is a live window owned by this thread.
    unsafe {
        SendMessageW(watch.hwnd(), WM_DISPLAYCHANGE, 32, (1080 << 16) | 1920);
        // Back-to-back broadcasts coalesce into one wake until clear_queued() runs.
        SendMessageW(watch.hwnd(), WM_DISPLAYCHANGE, 32, (1440 << 16) | 2560);
        SendMessageW(watch.hwnd(), WM_SETTINGCHANGE, SPI_SETWORKAREA as usize, 0);
    }
    assert_eq!(wakes.load(Ordering::Relaxed), 1);

    watch.clear_queued();
    // SAFETY: `watch.hwnd()` is still live.
    unsafe {
        SendMessageW(watch.hwnd(), WM_SETTINGCHANGE, SPI_SETWORKAREA as usize, 0);
    }
    assert_eq!(wakes.load(Ordering::Relaxed), 2);
}
#[test]
fn display_safe_area_and_auxiliary_helpers_and_fallbacks() {
    let headless = display("headless", (0, 0), (1512, 982), 2.0, true);
    assert_eq!(headless.safe_area(), [0.0; 4]);
    assert_eq!(headless.auxiliary_top_left_area(), None);
    assert_eq!(headless.auxiliary_top_right_area(), None);

    // NSEdgeInsets (top, left, bottom, right) -> [top, right, bottom, left] matching Cx::safe_area.
    assert_eq!(
        crate::window::spec::macos_safe_area_insets(38.0, 4.0, 12.0, 8.0),
        [38.0, 8.0, 12.0, 4.0],
    );
    assert_eq!(
        crate::window::spec::macos_safe_area_insets(-5.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY),
        [0.0; 4],
    );

    // Primary 1512x982 notched MacBook display: AppKit bottom-up -> top-down global logical points.
    assert_eq!(
        crate::window::spec::macos_appkit_rect_to_top_down_points(982.0, [0.0, 944.0, 650.0, 38.0]),
        Some([0.0, 0.0, 650.0, 38.0]),
    );
    assert_eq!(
        crate::window::spec::macos_appkit_rect_to_top_down_points(982.0, [862.0, 944.0, 650.0, 38.0]),
        Some([862.0, 0.0, 650.0, 38.0]),
    );
    // Secondary notched display positioned directly above the primary screen.
    assert_eq!(
        crate::window::spec::macos_appkit_rect_to_top_down_points(982.0, [100.0, 1926.0, 600.0, 38.0]),
        Some([100.0, -982.0, 600.0, 38.0]),
    );
    // Empty (NSZeroRect on non-notched displays) and non-finite rects return None.
    assert_eq!(crate::window::spec::macos_appkit_rect_to_top_down_points(982.0, [0.0; 4]), None);
    assert_eq!(crate::window::spec::macos_appkit_rect_to_top_down_points(982.0, [0.0, 944.0, 0.0, 38.0]), None);
    assert_eq!(crate::window::spec::macos_appkit_rect_to_top_down_points(982.0, [0.0, 944.0, 650.0, -1.0]), None);
    assert_eq!(crate::window::spec::macos_appkit_rect_to_top_down_points(f64::NAN, [0.0, 944.0, 650.0, 38.0]), None);
    assert_eq!(crate::window::spec::macos_appkit_rect_to_top_down_points(982.0, [f64::INFINITY, 944.0, 650.0, 38.0]), None);
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn diff_displays_with_geometry_detects_work_area_safe_area_and_auxiliary_changes() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let d = display("Built-in", (0, 0), (3024, 1964), 2.0, true);
    let base = DisplayGeometrySnapshot {
        work_area: ((0, 76), (3024, 1748)),
        safe_area: [38.0, 0.0, 0.0, 0.0],
        auxiliary_top_left: Some([0.0, 0.0, 650.0, 38.0]),
        auxiliary_top_right: Some([862.0, 0.0, 650.0, 38.0]),
    };
    assert!(diff_displays_with_geometry(
        std::slice::from_ref(&d),
        &[base],
        std::slice::from_ref(&d),
        &[base],
    ).is_empty());

    let variants = [
        DisplayGeometrySnapshot { work_area: ((0, 76), (3024, 1888)), ..base },
        DisplayGeometrySnapshot { safe_area: [0.0; 4], ..base },
        DisplayGeometrySnapshot { auxiliary_top_left: Some([0.0, 0.0, 640.0, 38.0]), ..base },
        DisplayGeometrySnapshot { auxiliary_top_right: None, ..base },
    ];
    for next in variants {
        assert_eq!(
            diff_displays_with_geometry(
                std::slice::from_ref(&d),
                &[base],
                std::slice::from_ref(&d),
                &[next],
            ),
            vec![DisplayEvent::Changed(d.clone())],
        );
    }

    crate::window::displays::reset();
    let seen: Rc<RefCell<Vec<DisplayEvent>>> = Rc::default();
    let seen_cb = seen.clone();
    let mut watch = DisplayWatch::test_with_hook(vec![d.clone()], move |event, _| {
        seen_cb.borrow_mut().push(event.clone());
    });
    watch.last_geometry = vec![base];
    assert!(watch.apply_snapshot_with_geometry(vec![d.clone()], vec![base]).is_empty());
    assert!(seen.borrow().is_empty());

    let dock_hidden = variants[0];
    let emitted = watch.apply_snapshot_with_geometry(vec![d.clone()], vec![dock_hidden]);
    assert_eq!(emitted, vec![DisplayEvent::Changed(d.clone())]);
    assert_eq!(*seen.borrow(), vec![DisplayEvent::Changed(d)]);
    assert_eq!(watch.last_geometry, vec![dock_hidden]);
    watch.shutdown();
    crate::window::displays::reset();
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn active_space_watch_and_overlay_display_hooks_wire_and_deliver() {
    use std::sync::Arc;

    use crate::overlay::OverlayHandle;
    use crate::overlay::app::host::build_parts;
    use crate::overlay::app::{AppOverlayDefaults, OverlayApp, OverlayDefaults, OverlayHost};
    use crate::window::{AnyHost, TypedWindowApp, WindowApp};

    let make_spec = || crate::AppSpec::new("hud-host", (320.0, 200.0), || 0usize, |_, _| crate::el());
    let mut plain_app = TypedWindowApp::from_app(crate::App::new(make_spec()), Arc::new(|| {}));
    assert!(!plain_app.has_active_space());
    assert!(!plain_app.queue_on_active_space());

    let mut space_app = TypedWindowApp::from_app(
        crate::App::new(make_spec()).on_active_space(|count, _| *count += 1),
        Arc::new(|| {}),
    );
    assert!(space_app.has_active_space());
    assert!(space_app.queue_on_active_space());

    #[derive(Default)]
    struct OvState {
        display_events: usize,
        last_display_count: usize,
        space_changes: usize,
    }
    fn ov_view(_: &OvState, _: &mut crate::Cx<OvState>) -> crate::El {
        crate::el()
    }
    let app_spec = make_spec();
    let defaults = OverlayDefaults::bare_from_spec(&app_spec, AppOverlayDefaults::default());
    let d = display("Built-in", (0, 0), (3024, 1964), 2.0, true);
    let ev = DisplayEvent::Changed(d.clone());
    let all = [d];

    let (shared_plain, _hp) = OverlayHandle::<OvState>::pending();
    let (_, mut plain_typed, _) = build_parts(
        crate::OverlaySpec::new("plain", (120.0, 32.0), ov_view),
        OvState::default(),
        &defaults,
        shared_plain,
    );
    assert!(!plain_typed.has_on_displays());
    assert!(!plain_typed.notify_displays(&ev, &all));
    assert!(!plain_typed.has_on_active_space());
    assert!(!plain_typed.notify_active_space());

    let make_watched_ov = || {
        crate::OverlaySpec::new("hud", (320.0, 38.0), ov_view)
            .on_displays(|s, _ev, displays, _tx| {
                s.display_events += 1;
                s.last_display_count = displays.len();
            })
            .on_active_space(|s, _tx| s.space_changes += 1)
    };
    let (shared_watched, _hw) = OverlayHandle::<OvState>::pending();
    let (_, mut watched_typed, _) =
        build_parts(make_watched_ov(), OvState::default(), &defaults, shared_watched);
    assert!(watched_typed.has_on_displays());
    assert!(watched_typed.has_on_active_space());
    assert!(watched_typed.notify_displays(&ev, &all));
    assert!(watched_typed.notify_active_space());
    assert_eq!(watched_typed.rt.state.display_events, 1);
    assert_eq!(watched_typed.rt.state.last_display_count, 1);
    assert_eq!(watched_typed.rt.state.space_changes, 1);

    let (plain_host, _h0) = OverlayHost::new(
        crate::OverlaySpec::new("plain-host", (120.0, 32.0), ov_view),
        OvState::default(),
        &app_spec,
        AppOverlayDefaults::default(),
    );
    let (watched_host, _h1) = OverlayHost::new(
        make_watched_ov(),
        OvState::default(),
        &app_spec,
        AppOverlayDefaults::default(),
    );
    // Windows overlays always watch display changes so idle overlays rescale and re-place (#11882).
    assert_eq!(plain_host.wants_display_watch(), cfg!(target_os = "windows"));
    assert!(!plain_host.wants_active_space_watch());
    assert!(watched_host.wants_display_watch());
    assert!(watched_host.wants_active_space_watch());

    let mut space_watch = ActiveSpaceWatch::default();
    let mut starts = 0usize;
    let plain_hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(plain_host))];
    space_watch.sync_with(&plain_hosts, |_| {
        starts += 1;
        true
    });
    assert_eq!(starts, 0);
    assert!(!space_watch.started);

    let watched_hosts: Vec<Option<Box<dyn AnyHost>>> = vec![Some(Box::new(watched_host))];
    space_watch.sync_with(&watched_hosts, |_| {
        starts += 1;
        true
    });
    assert_eq!(starts, 1);
    assert!(space_watch.started);
    space_watch.sync_with(&watched_hosts, |_| {
        starts += 1;
        true
    });
    assert_eq!(starts, 1);
    space_watch.sync_with(&[], |_| {
        starts += 1;
        true
    });
    assert!(!space_watch.started);
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn macos_active_space_watch_coalesces_and_removes_observer_on_drop() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rune_objc::foundation::NSNotificationCenter;
    use rune_objc::{AnyObject, NSString};

    let center = NSNotificationCenter::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let watch = macos::MacActiveSpaceWatch::from_center(
        center.clone(),
        Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        }),
    );
    let post = || {
        let name = NSString::from_str("NSWorkspaceActiveSpaceDidChangeNotification");
        let obj: Option<&AnyObject> = None;
        // SAFETY: `center` is a live local `NSNotificationCenter` owned by this test.
        unsafe { center.post_notification_name(&name, obj, None) };
    };

    post();
    post();
    assert_eq!(wakes.load(Ordering::SeqCst), 1, "burst must coalesce until clear_queued");

    watch.clear_queued();
    post();
    assert_eq!(wakes.load(Ordering::SeqCst), 2);

    drop(watch);
    post();
    assert_eq!(wakes.load(Ordering::SeqCst), 2, "observer must unregister on drop");
}
