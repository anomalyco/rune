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
    use windows_sys::Win32::UI::WindowsAndMessaging::{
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
