//! Tests for the display-free simulated `PopupHost` backend and headless integration (#13729).

use crate::{
    App, AppSpec, Color, Cx, El, Env, Key, KeyEvent, Mods, Tx, el, text,
};

use super::super::{
    PopupAction, PopupActionSender, PopupAnchorRect, PopupDismissReason, PopupGrabPolicy,
    PopupHost, PopupNotification, PopupOutcome, PopupPlacement, PopupSpec,
};

const GREEN: Color = Color { r: 0.0, g: 0.8, b: 0.2, a: 1.0 };
const BLUE: Color = Color { r: 0.1, g: 0.2, b: 0.6, a: 1.0 };

#[test]
fn simulated_host_places_flips_repositions_and_nests_within_bounds() {
    let mut host = PopupHost::simulated((300.0, 200.0));
    assert!(host.is_simulated());
    assert!(host.is_native_supported());
    assert_eq!(host.simulated_bounds(), Some(PopupAnchorRect::new(0.0, 0.0, 300.0, 200.0)));

    // Anchor near bottom edge flips upward inside the 300x200 bounds.
    let anchor = PopupAnchorRect::new(20.0, 170.0, 60.0, 20.0);
    let spec = PopupSpec::new(PopupPlacement::below(anchor, (100.0, 80.0), 4.0));
    let root = host
        .open_with(&spec, |_, _| el().w_full().h_full().fill(GREEN))
        .into_handle()
        .expect("simulated root popup opens");
    let notes = host.poll_events();
    assert!(notes.iter().any(|n| matches!(n, PopupNotification::Placed { id, .. } if *id == root.id())));
    let root_rect = host.configured_rect(root.id()).expect("configured root rect");
    assert_eq!(root_rect, PopupAnchorRect::new(20.0, 86.0, 100.0, 80.0));

    // Nested submenu anchored near the right edge of root flips or stays inside 300x200.
    let sub_anchor = PopupAnchorRect::new(0.0, 10.0, 100.0, 24.0);
    let sub_spec = PopupSpec::nested(root.id(), PopupPlacement::right_of(sub_anchor, (120.0, 60.0), 2.0));
    let sub = host
        .open_with(&sub_spec, |_, _| el().w_full().h_full().fill(BLUE))
        .into_handle()
        .expect("simulated nested popup opens");
    let _ = host.poll_events();
    assert_eq!(
        host.root_relative_rect(sub.id()),
        Some(PopupAnchorRect::new(122.0, 96.0, 120.0, 60.0))
    );

    // Tightening bounds and repositioning clamps/flips the submenu to the left of root or slides.
    assert!(host.set_simulated_bounds(PopupAnchorRect::new(0.0, 0.0, 200.0, 200.0)));
    assert!(!host.set_simulated_bounds(PopupAnchorRect::new(0.0, 0.0, 0.0, 100.0)));
    let token = host
        .reposition(sub.id(), PopupPlacement::right_of(sub_anchor, (120.0, 60.0), 2.0))
        .expect("reposition accepted");
    let repo_notes = host.poll_events();
    assert!(repo_notes.iter().any(|n| matches!(
        n,
        PopupNotification::Repositioned { id, token: t, .. } if *id == sub.id() && *t == token
    )));
    let moved = host.root_relative_rect(sub.id()).expect("repositioned rect");
    assert!(moved.right() <= 200.0 + f32::EPSILON, "submenu stayed in bounds: {moved:?}");

    // Rebinding dismisses prior live popups and updates bounds.
    host.bind_simulated(PopupAnchorRect::new(0.0, 0.0, 500.0, 400.0));
    assert!(!host.has_live_popups());
    assert_eq!(host.simulated_bounds(), Some(PopupAnchorRect::new(0.0, 0.0, 500.0, 400.0)));
}

#[test]
fn simulated_host_routes_input_inspects_tree_and_captures_pixels() {
    struct MenuState {
        clicks: u32,
        sender: PopupActionSender,
    }

    fn menu_view(s: &MenuState, _: &mut Cx<MenuState>) -> El {
        el().key("popup-root")
            .w_full()
            .h_full()
            .fill(if s.clicks == 0 { GREEN } else { BLUE })
            .child(
                el().key("item-save")
                    .role("button")
                    .label("Save")
                    .absolute(10.0, 10.0)
                    .size(100.0, 30.0)
                    .on_press(|s: &mut MenuState, tx: &mut Tx| {
                        s.clicks += 1;
                        s.sender.emit("save");
                        tx.instant();
                    })
                    .child(text("Save")),
            )
    }

    let mut host = PopupHost::simulated((400.0, 300.0));
    let spec = PopupSpec::new(PopupPlacement::at_point(20.0, 30.0, (140.0, 80.0)))
        .grab(PopupGrabPolicy::RequireGrab);
    let handle = host
        .open_stateful(&spec, |sender| MenuState { clicks: 0, sender }, menu_view)
        .into_handle()
        .expect("grabbed simulated popup opens");
    assert!(handle.grab_attached());

    // Capture flushes the initial configure without consuming buffered notifications.
    let before = host.capture_popup(handle.id()).expect("initial CPU capture");
    assert_eq!((before.width, before.height), (140, 80));
    let sample_idx = (65 * 140 + 120) * 4;
    let px = &before.rgba[sample_idx..sample_idx + 4];
    assert!(px[1] > 150 && px[0] < 30 && px[3] == 255, "expected green popup pixel, got {px:?}");
    assert!(before.to_png().is_some_and(|b| b.starts_with(b"\x89PNG\r\n\x1a\n")));

    // Tree inspection finds the button by key and by accessible role/name.
    assert!(!host.popup_elements(handle.id()).is_empty());
    assert!(host.popup_find(handle.id(), "item-save").is_some());
    assert!(host.popup_find_by_role(handle.id(), "button", "Save").is_ok());

    // Clicking by key fires the handler, emits the action, and repaints the popup.
    host.simulate_click_key(handle.id(), "item-save").expect("click item-save");
    let actions = host.drain_actions();
    assert_eq!(actions.len(), 1);
    assert!(matches!(&actions[0], PopupAction { .. }));
    let after = host.capture_popup(handle.id()).expect("post-click CPU capture");
    let px_after = &after.rgba[sample_idx..sample_idx + 4];
    assert!(px_after[2] > px_after[1] && px_after[3] == 255, "expected blue popup pixel, got {px_after:?}");

    // Escape dismisses the popup and keeps Dismissed buffered for poll_events().
    assert!(host.simulate_key(handle.id(), KeyEvent { key: Key::Escape, mods: Mods::default() }));
    assert!(!host.has_live_popups());
    let notes = host.poll_events();
    assert!(notes.iter().any(|n| matches!(
        n,
        PopupNotification::Dismissed { id, reason: PopupDismissReason::Escape } if *id == handle.id()
    )));

    // Outside click dismisses a newly opened popup.
    let second = host
        .open_with(
            &PopupSpec::new(PopupPlacement::at_point(10.0, 10.0, (80.0, 40.0))),
            |_, _| el().w_full().h_full().fill(GREEN),
        )
        .into_handle()
        .expect("second popup opens");
    assert!(host.simulate_outside_click());
    assert!(!host.has_live_popups());
    assert!(host.poll_events().iter().any(|n| matches!(
        n,
        PopupNotification::Dismissed { id, reason: PopupDismissReason::OutsideClick } if *id == second.id()
    )));
}

#[test]
fn headless_runtime_auto_activates_simulated_popup_host() {
    #[derive(Default)]
    struct State {
        host: PopupHost,
        opened: bool,
    }

    fn popup_view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full().h_full().fill(GREEN)
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().fill(BLUE)
    }

    fn poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
        if !s.host.has_live_popups() {
            let spec = PopupSpec::new(PopupPlacement::at_point(20.0, 70.0, (200.0, 100.0)));
            if let PopupOutcome::Native(_) = s.host.open_stateful(&spec, |_| (), popup_view) {
                s.opened = true;
            }
        }
        let _ = s.host.poll_events();
        let _ = s.host.schedule_retry_wake(tx);
        false
    }

    let app = App::new(AppSpec {
        poll: Some(poll),
        ..AppSpec::new("popup headless", (420.0, 260.0), State::default, view)
    });
    let mut rt = app.headless_runtime((420.0, 260.0), Env::default());
    rt.frame(1.0 / 60.0);
    assert!(rt.state.host.is_simulated());
    assert_eq!(
        rt.state.host.simulated_bounds(),
        Some(PopupAnchorRect::new(0.0, 0.0, 420.0, 260.0))
    );
    assert!(rt.state.opened);
    let ids = rt.state.host.live_ids();
    assert_eq!(ids.len(), 1);
    let frame = rt.state.host.capture_popup(ids[0]).expect("capture headless popup");
    assert_eq!((frame.width, frame.height), (200, 100));
    assert!(frame.rgba[1] > 150 && frame.rgba[0] < 30 && frame.rgba[3] == 255);
}

#[test]
fn simulated_host_supports_explicit_clock_clipboard_and_accessibility_json() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::time::Duration;

    struct State {
        clicks: Rc<RefCell<Vec<u32>>>,
        read: Rc<RefCell<Option<String>>>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full()
            .h_full()
            .child(
                el().key("click")
                    .role("button")
                    .label("Click me")
                    .size(80.0, 30.0)
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        s.clicks.borrow_mut().push(tx.press_clicks());
                    }),
            )
            .child(
                el().key("copy")
                    .role("button")
                    .label("Copy")
                    .absolute(0.0, 36.0)
                    .size(80.0, 30.0)
                    .on_press(|_: &mut State, tx: &mut Tx| tx.copy("from-popup")),
            )
            .child(
                el().key("read")
                    .role("button")
                    .label("Read")
                    .absolute(0.0, 72.0)
                    .size(80.0, 30.0)
                    .on_press(|_: &mut State, tx: &mut Tx| {
                        tx.read_clipboard(|s: &mut State, c, _| {
                            *s.read.borrow_mut() = Some(c.text().to_string());
                        });
                    }),
            )
    }

    let mut host = PopupHost::simulated((400.0, 300.0));
    let clock = Rc::new(Cell::new(crate::time::now()));
    host.set_clock(Rc::clone(&clock));
    let clipboard = crate::clipboard::memory();
    host.use_memory_clipboard(&clipboard);

    let clicks: Rc<RefCell<Vec<u32>>> = Rc::default();
    let read: Rc<RefCell<Option<String>>> = Rc::default();
    let (c, r) = (Rc::clone(&clicks), Rc::clone(&read));
    let spec = PopupSpec::new(PopupPlacement::at_point(20.0, 20.0, (180.0, 120.0)));
    let handle = host
        .open_stateful(&spec, move |_| State { clicks: c, read: r }, view)
        .into_handle()
        .expect("open stateful simulated popup");
    let id = handle.id();
    let _ = host.poll_events();

    // Pinned clock controls multi-click timing.
    host.simulate_click_key(id, "click").expect("click 1");
    clock.set(clock.get() + Duration::from_secs(2));
    host.simulate_click_key(id, "click").expect("click 2");
    clock.set(clock.get() + Duration::from_millis(100));
    host.simulate_click_key(id, "click").expect("click 3");
    assert_eq!(*clicks.borrow(), vec![1, 1, 2]);

    // Shared in-memory clipboard handles both copy and read.
    host.simulate_click_key(id, "copy").expect("copy");
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some("from-popup"));
    clipboard.set_text("from-test");
    host.simulate_click_key(id, "read").expect("read");
    let _ = host.poll_events();
    assert_eq!(read.borrow().as_deref(), Some("from-test"));

    // Accessibility JSON exposes the popup's own elements and returns None once dismissed.
    let tree = host.popup_accessibility_json(id).expect("open popup a11y json");
    let json = tree.to_string();
    assert!(json.contains("Click me"), "expected popup button in a11y json: {json}");
    host.dismiss(id, PopupDismissReason::Programmatic);
    assert!(host.popup_accessibility_json(id).is_none());
}

#[test]
fn headless_runtime_shares_clock_and_clipboard_with_app_popup_host() {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Duration;

    #[derive(Default)]
    struct State {
        host: PopupHost,
        popup: Option<super::super::PopupId>,
        clicks: Vec<u32>,
        read: Option<String>,
    }

    fn popup_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full()
            .h_full()
            .child(
                el().key("click-popup")
                    .role("button")
                    .label("click-popup")
                    .size(80.0, 30.0)
                    .on_press(|s: &mut State, tx: &mut Tx| s.clicks.push(tx.press_clicks())),
            )
            .child(
                el().key("copy-popup")
                    .role("button")
                    .label("copy-popup")
                    .absolute(0.0, 40.0)
                    .size(80.0, 30.0)
                    .on_press(|_: &mut State, tx: &mut Tx| tx.copy("copy-popup")),
            )
            .child(
                el().key("read-popup")
                    .role("button")
                    .label("read-popup")
                    .absolute(0.0, 80.0)
                    .size(80.0, 30.0)
                    .on_press(|_: &mut State, tx: &mut Tx| {
                        tx.read_clipboard(|s: &mut State, c, _| {
                            s.read = Some(c.text().to_string());
                        });
                    }),
            )
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full()
    }

    let app = App::new(AppSpec::new("popup-headless-env", (400.0, 300.0), State::default, view))
        .popup_host(|s| &mut s.host);
    let mut rt = app.headless_runtime((400.0, 300.0), Env::default());
    let clipboard = crate::clipboard::memory();
    rt.use_clipboard(&clipboard);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|s, _| {
        let spec = PopupSpec::new(PopupPlacement::at_point(150.0, 50.0, (200.0, 120.0)))
            .dismiss_on_outside_click(false);
        if let PopupOutcome::Native(h) = s.host.open_shared(&spec, popup_view) {
            s.popup = Some(h.id());
        }
    });
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let id = rt.state.popup.expect("shared popup opened");

    // Two clicks separated by rt.frame(2.0) inherit the headless runtime's clock.
    for _ in 0..2 {
        rt.state.host.simulate_click_key(id, "click-popup").expect("click-popup");
        rt.frame(2.0);
    }
    assert_eq!(std::mem::take(&mut rt.state.clicks), vec![1, 1]);

    // Copy and read in the shared popup automatically use rt.use_clipboard's store.
    rt.state.host.simulate_click_key(id, "copy-popup").expect("copy-popup");
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some("copy-popup"));

    clipboard.set_text("from the test");
    rt.state.host.simulate_click_key(id, "read-popup").expect("read-popup");
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.read.take().as_deref(), Some("from the test"));

    // Popup accessibility tree is readable directly from PopupHost.
    let a11y = rt.state.host.popup_accessibility_json(id).expect("shared popup a11y json");
    assert!(a11y.to_string().contains("click-popup"));

    // Explicit host overrides are preserved across subsequent parent-runtime syncs.
    let custom_clock = Rc::new(Cell::new(crate::time::now()));
    let custom_clipboard = crate::clipboard::memory();
    rt.state.host.set_clock(Rc::clone(&custom_clock));
    rt.state.host.use_memory_clipboard(&custom_clipboard);
    rt.state.host.simulate_click_key(id, "copy-popup").expect("copy to custom");
    rt.frame(2.0);
    assert_eq!(custom_clipboard.text().as_deref().map(String::as_str), Some("copy-popup"));
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some("from the test"));

    // With custom_clock frozen across rt.frame(2.0), a second click stays a double click.
    rt.state.host.simulate_click_key(id, "click-popup").expect("pinned click 1");
    rt.frame(2.0);
    custom_clock.set(custom_clock.get() + Duration::from_millis(50));
    rt.state.host.simulate_click_key(id, "click-popup").expect("pinned click 2");
    rt.frame(2.0);
    assert_eq!(rt.state.clicks.last().copied(), Some(2));
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn headless_shared_popup_receives_simulated_drag_leave_and_drop_files() {
    use std::path::PathBuf;

    #[derive(Default)]
    struct State {
        host: PopupHost,
        popup: Option<super::super::PopupId>,
        passive: Option<super::super::PopupId>,
        hovers: Vec<(&'static str, bool)>,
        dropped: Vec<(&'static str, Vec<PathBuf>)>,
    }

    fn zone(name: &'static str) -> El {
        el().key(name)
            .w_full()
            .h_full()
            .on_drop_hover(move |s: &mut State, over, _: &mut Tx| s.hovers.push((name, over)))
            .on_drop_files(move |s: &mut State, files: &[PathBuf], _: &mut Tx| {
                s.dropped.push((name, files.to_vec()));
            })
    }

    fn window_view(_: &State, _: &mut Cx<State>) -> El {
        zone("window")
    }

    fn popup_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full()
            .h_full()
            .child(zone("popup-left").absolute(0.0, 0.0).size(100.0, 100.0))
            .child(zone("popup-right").absolute(100.0, 0.0).size(100.0, 100.0))
    }

    fn passive_view(_: &State, _: &mut Cx<State>) -> El {
        zone("passive")
    }

    let app = App::new(AppSpec::new("popup-sim-drop", (400.0, 300.0), State::default, window_view))
        .popup_host(|s| &mut s.host);
    let mut rt = app.headless_runtime((400.0, 300.0), Env::default());
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|s, _| {
        let spec = PopupSpec::new(PopupPlacement::at_point(20.0, 50.0, (200.0, 100.0)))
            .dismiss_on_outside_click(false);
        if let PopupOutcome::Native(h) = s.host.open_shared(&spec, popup_view) {
            s.popup = Some(h.id());
        }
        let passive_spec = PopupSpec::new(PopupPlacement::at_point(240.0, 50.0, (100.0, 80.0)))
            .passive(true);
        if let PopupOutcome::Native(h) = s.host.open_shared(&passive_spec, passive_view) {
            s.passive = Some(h.id());
        }
    });
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let id = rt.state.popup.expect("shared popup opened");
    let passive_id = rt.state.passive.expect("passive popup opened");
    let file = PathBuf::from("example.txt");

    // Window drop calls continue targeting the window itself.
    rt.drag_files(vec![file.clone()], Some((350.0, 250.0)));
    rt.frame(1.0 / 60.0);
    rt.drop_files(vec![file.clone()], Some((350.0, 250.0)));
    rt.frame(1.0 / 60.0);
    assert_eq!(std::mem::take(&mut rt.state.hovers), vec![("window", true), ("window", false)]);
    assert_eq!(std::mem::take(&mut rt.state.dropped), vec![("window", vec![file.clone()])]);

    // Simulated popup drag targets popup surface-local coordinates, moves between zones, and leaves.
    assert!(rt.state.host.simulate_drag_files(id, vec![file.clone()], Some((40.0, 50.0))));
    rt.frame(1.0 / 60.0);
    assert_eq!(std::mem::take(&mut rt.state.hovers), vec![("popup-left", true)]);
    assert!(rt.state.dropped.is_empty());

    assert!(rt.state.host.simulate_drag_files(id, vec![file.clone()], Some((150.0, 50.0))));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        std::mem::take(&mut rt.state.hovers),
        vec![("popup-left", false), ("popup-right", true)]
    );

    assert!(rt.state.host.simulate_drag_files_leave(id));
    rt.frame(1.0 / 60.0);
    assert_eq!(std::mem::take(&mut rt.state.hovers), vec![("popup-right", false)]);
    assert!(rt.state.dropped.is_empty());

    // Simulated drag + drop delivers files to the popup zone without hitting the window.
    assert!(rt.state.host.simulate_drag_files(id, vec![file.clone()], Some((150.0, 50.0))));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.host.simulate_drop_files(id, vec![file.clone()], Some((150.0, 50.0))));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        std::mem::take(&mut rt.state.hovers),
        vec![("popup-right", true), ("popup-right", false)]
    );
    assert_eq!(std::mem::take(&mut rt.state.dropped), vec![("popup-right", vec![file.clone()])]);

    // Passive popups reject simulated file drags/drops and never fire drop handlers.
    assert!(!rt.state.host.simulate_drag_files(passive_id, vec![file.clone()], Some((20.0, 20.0))));
    assert!(!rt.state.host.simulate_drag_files_leave(passive_id));
    assert!(!rt.state.host.simulate_drop_files(passive_id, vec![file.clone()], Some((20.0, 20.0))));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.hovers.is_empty());
    assert!(rt.state.dropped.is_empty());

    // Dismissed popups return false.
    rt.state.host.dismiss(id, PopupDismissReason::Programmatic);
    assert!(!rt.state.host.simulate_drag_files(id, vec![file.clone()], Some((40.0, 50.0))));
    assert!(!rt.state.host.simulate_drag_files_leave(id));
    assert!(!rt.state.host.simulate_drop_files(id, vec![file], Some((40.0, 50.0))));
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn simulated_stateful_popup_receives_drag_leave_and_drop_files() {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;

    struct Local {
        hovers: Rc<RefCell<Vec<bool>>>,
        dropped: Rc<RefCell<Vec<PathBuf>>>,
    }

    fn view(_: &Local, _: &mut Cx<Local>) -> El {
        el().key("local-zone")
            .w_full()
            .h_full()
            .on_drop_hover(|s: &mut Local, over, _: &mut Tx| s.hovers.borrow_mut().push(over))
            .on_drop_files(|s: &mut Local, files: &[PathBuf], _: &mut Tx| {
                s.dropped.borrow_mut().extend(files.iter().cloned());
            })
    }

    let mut host = PopupHost::simulated((400.0, 300.0));
    let hovers = Rc::new(RefCell::new(Vec::new()));
    let dropped = Rc::new(RefCell::new(Vec::new()));
    let (h_init, d_init) = (Rc::clone(&hovers), Rc::clone(&dropped));
    let spec = PopupSpec::new(PopupPlacement::at_point(20.0, 30.0, (160.0, 90.0)));
    let id = host
        .open_stateful(&spec, move |_| Local { hovers: h_init, dropped: d_init }, view)
        .into_handle()
        .expect("open stateful simulated popup")
        .id();

    let file_a = PathBuf::from("a.txt");
    let file_b = PathBuf::from("b.txt");
    assert!(host.simulate_drag_files(id, vec![file_a.clone()], Some((20.0, 20.0))));
    assert!(host.simulate_drag_files_leave(id));
    assert!(host.simulate_drag_files(id, vec![file_a.clone()], None));
    assert!(host.simulate_drop_files(id, vec![file_a.clone(), file_b.clone()], None));

    assert_eq!(*hovers.borrow(), vec![true, false, true, false]);
    assert_eq!(*dropped.borrow(), vec![file_a, file_b]);

    // Non-simulated hosts return false.
    let mut native = PopupHost::new();
    assert!(!native.simulate_drag_files(id, Vec::new(), None));
    assert!(!native.simulate_drag_files_leave(id));
    assert!(!native.simulate_drop_files(id, Vec::new(), None));
}
