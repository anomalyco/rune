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
fn simulated_popup_scene_exposes_painted_frame_and_clears_on_dismiss() {
    #[derive(Default)]
    struct State {
        host: PopupHost,
        popup: Option<super::super::PopupId>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().fill(Color::BLACK)
    }

    fn popup_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full()
            .h_full()
            .fill(GREEN)
            .child(el().absolute(10.0, 12.0).size(40.0, 20.0).fill(BLUE))
    }

    let app = App::new(AppSpec::new("popup-scene", (400.0, 300.0), State::default, view))
        .popup_host(|s| &mut s.host);
    let mut rt = app.headless_runtime((400.0, 300.0), Env::new(false, 2.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|s, _| {
        let spec = PopupSpec::new(PopupPlacement::at_point(20.0, 50.0, (200.0, 100.0)))
            .dismiss_on_outside_click(false);
        if let PopupOutcome::Native(h) = s.host.open_shared(&spec, popup_view) {
            s.popup = Some(h.id());
        }
    });
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let id = rt.state.popup.expect("shared popup opened");

    let (expected_instances, expected_spatial, expected_clear, expected_srgb) = {
        let core = rt.state.host.content_core_mut(id).expect("popup core");
        (
            core.instances().len(),
            core.spatial_nodes().to_vec(),
            core.clear_color(),
            core.srgb_blend(),
        )
    };
    let scene: crate::PopupScene<'_> = rt.state.host.popup_scene(id).expect("open popup scene");
    assert!(scene.instances.len() >= 2, "expected root and child instances, got {}", scene.instances.len());
    assert_eq!(scene.instances.len(), expected_instances);
    assert_eq!(scene.spatial_nodes, expected_spatial.as_slice());
    assert_eq!(scene.scale, 2.0);
    assert_eq!(scene.clear_color, expected_clear);
    assert_eq!(scene.clear_color, [0.0; 4]);
    assert_eq!(scene.srgb_blend, expected_srgb);

    // Updating blend mode and scale propagates into subsequent popup_scene reads.
    let flipped_srgb = !expected_srgb;
    rt.state.host.set_srgb_blend(flipped_srgb);
    rt.state.host.set_scale_factor(1.5);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let updated = rt.state.host.popup_scene(id).expect("updated popup scene");
    assert_eq!(updated.srgb_blend, flipped_srgb);
    assert_eq!(updated.scale, 1.5);

    // Dismissed popups return None.
    rt.state.host.dismiss(id, PopupDismissReason::Programmatic);
    assert!(rt.state.host.popup_scene(id).is_none());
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
fn simulated_shared_popup_receives_drag_leave_and_drop_files() {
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
            .on_drop_hover(move |s: &mut State, over, _: &mut Tx| s.hovers.push((name, over)))
            .on_drop_files(move |s: &mut State, files: &[PathBuf], _: &mut Tx| {
                s.dropped.push((name, files.to_vec()));
            })
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        zone("window").w_full().h_full().fill(BLUE)
    }

    fn popup_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full()
            .h_full()
            .child(zone("left").absolute(0.0, 0.0).size(100.0, 100.0).fill(GREEN))
            .child(zone("right").absolute(100.0, 0.0).size(100.0, 100.0).fill(BLUE))
    }

    fn passive_view(_: &State, _: &mut Cx<State>) -> El {
        zone("passive").w_full().h_full()
    }

    fn settle(rt: &mut crate::Runtime<State>) {
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
    }

    let app = App::new(AppSpec::new("popup-file-drop", (400.0, 300.0), State::default, view))
        .popup_host(|s| &mut s.host);
    let mut rt = app.headless_runtime((400.0, 300.0), Env::default());
    rt.state
        .host
        .bind_simulated(PopupAnchorRect::new(0.0, 0.0, 400.0, 300.0));
    settle(&mut rt);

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
    settle(&mut rt);

    let id = rt.state.popup.expect("shared popup opened");
    let passive_id = rt.state.passive.expect("passive popup opened");
    let file = PathBuf::from("fixture-a.txt");

    // Drag enter uses popup surface-local coordinates and does not leak to the parent window.
    assert!(rt.state.host.simulate_drag_files(id, vec![file.clone()], Some((150.0, 50.0))));
    settle(&mut rt);
    assert_eq!(std::mem::take(&mut rt.state.hovers), vec![("right", true)]);
    assert!(rt.state.dropped.is_empty());

    // Drag leave clears hover on the popup target.
    assert!(rt.state.host.simulate_drag_files_leave(id));
    settle(&mut rt);
    assert_eq!(std::mem::take(&mut rt.state.hovers), vec![("right", false)]);

    // Re-enter and drop on the popup delivers files to the popup's handler only.
    assert!(rt.state.host.simulate_drag_files(id, vec![file.clone()], Some((40.0, 50.0))));
    settle(&mut rt);
    assert!(rt.state.host.simulate_drop_files(id, vec![file.clone()], Some((40.0, 50.0))));
    settle(&mut rt);
    assert_eq!(
        std::mem::take(&mut rt.state.hovers),
        vec![("left", true), ("left", false)]
    );
    assert_eq!(
        std::mem::take(&mut rt.state.dropped),
        vec![("left", vec![file.clone()])]
    );

    // Passive popups reject simulated file drags and drops.
    assert!(!rt.state.host.simulate_drag_files(passive_id, vec![file.clone()], Some((10.0, 10.0))));
    assert!(!rt.state.host.simulate_drag_files_leave(passive_id));
    assert!(!rt.state.host.simulate_drop_files(passive_id, vec![file.clone()], Some((10.0, 10.0))));
    settle(&mut rt);
    assert!(rt.state.dropped.is_empty());

    // Dismissed popups and non-simulated hosts return false.
    rt.state.host.dismiss(id, PopupDismissReason::Programmatic);
    assert!(!rt.state.host.simulate_drag_files(id, vec![file.clone()], Some((40.0, 50.0))));
    assert!(!rt.state.host.simulate_drag_files_leave(id));
    assert!(!rt.state.host.simulate_drop_files(id, vec![file.clone()], Some((40.0, 50.0))));

    let (mut mock_host, _shared) = super::host_with_mock();
    assert!(!mock_host.is_simulated());
    let mock_id = mock_host
        .open_with(
            &PopupSpec::new(PopupPlacement::at_point(10.0, 10.0, (80.0, 40.0))),
            |_, _| el().w_full().h_full(),
        )
        .into_handle()
        .expect("mock popup opened")
        .id();
    assert!(!mock_host.simulate_drag_files(mock_id, vec![file.clone()], Some((10.0, 10.0))));
    assert!(!mock_host.simulate_drag_files_leave(mock_id));
    assert!(!mock_host.simulate_drop_files(mock_id, vec![file], Some((10.0, 10.0))));
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn simulated_stateful_popup_receives_drop_files_immediately() {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;

    struct State {
        dropped: Rc<RefCell<Vec<PathBuf>>>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().key("drop")
            .w_full()
            .h_full()
            .on_drop_files(|s: &mut State, files: &[PathBuf], _: &mut Tx| {
                s.dropped.borrow_mut().extend(files.iter().cloned());
            })
    }

    let mut host = PopupHost::simulated((300.0, 200.0));
    let dropped: Rc<RefCell<Vec<PathBuf>>> = Rc::default();
    let d = Rc::clone(&dropped);
    let spec = PopupSpec::new(PopupPlacement::at_point(20.0, 20.0, (160.0, 100.0)));
    let handle = host
        .open_stateful(&spec, move |_| State { dropped: d }, view)
        .into_handle()
        .expect("open stateful popup");
    let id = handle.id();
    let _ = host.poll_events();

    let file = PathBuf::from("fixture-b.txt");
    assert!(host.simulate_drag_files(id, vec![file.clone()], Some((50.0, 40.0))));
    assert!(host.simulate_drop_files(id, vec![file.clone()], Some((50.0, 40.0))));
    assert_eq!(*dropped.borrow(), vec![file]);
}

#[test]
fn popup_host_inherits_and_syncs_trackpad_scroll_multiplier() {
    #[derive(Default)]
    struct State {
        host: PopupHost,
        popup: Option<super::super::PopupId>,
    }

    fn popup_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full()
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full()
    }

    let app = App::new(AppSpec::new("popup-tp-mult", (400.0, 300.0), State::default, view))
        .trackpad_scroll_multiplier(2.5)
        .popup_host(|s| &mut s.host);
    let mut rt = app.headless_runtime((400.0, 300.0), Env::default());
    for _ in 0..2 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.host.trackpad_scroll_multiplier(), 2.5);

    rt.update(|s, _| {
        let spec = PopupSpec::new(PopupPlacement::at_point(100.0, 40.0, (180.0, 100.0)))
            .dismiss_on_outside_click(false);
        if let PopupOutcome::Native(h) = s.host.open_shared(&spec, popup_view) {
            s.popup = Some(h.id());
        }
    });
    for _ in 0..2 {
        rt.frame(1.0 / 60.0);
    }
    let id = rt.state.popup.expect("shared popup opened");
    assert_eq!(
        rt.state.host.content_core_mut(id).expect("popup core").trackpad_scroll_multiplier(),
        2.5
    );

    // Live Tx update propagates to the host and already-open popup; non-positive resets to 1.0.
    rt.update(|_, tx| tx.set_trackpad_scroll_multiplier(4.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.host.trackpad_scroll_multiplier(), 4.0);
    assert_eq!(
        rt.state.host.content_core_mut(id).expect("popup core").trackpad_scroll_multiplier(),
        4.0
    );

    rt.update(|_, tx| tx.set_trackpad_scroll_multiplier(0.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.host.trackpad_scroll_multiplier(), 1.0);
    assert_eq!(
        rt.state.host.content_core_mut(id).expect("popup core").trackpad_scroll_multiplier(),
        1.0
    );
}

#[test]
fn simulated_shared_popup_a11y_audit_matches_window_and_honors_options() {
    use crate::{A11yAuditOptions, A11yAuditRule, col};

    #[derive(Default)]
    struct State {
        host: PopupHost,
        popup: Option<super::super::PopupId>,
    }

    fn audited_tree(place: &str) -> El {
        col()
            .w_full()
            .h_full()
            .fill(Color::WHITE)
            .child(
                el().key(format!("{place} unnamed"))
                    .role("button")
                    .w(30.0)
                    .h(30.0)
                    .on_press(|_: &mut State, _: &mut Tx| {}),
            )
            .child(el().key(format!("{place} image")).role("image").w(30.0).h(30.0))
            .child(
                el().key(format!("{place} label"))
                    .role("button")
                    .label("Close")
                    .w(60.0)
                    .h(30.0)
                    .on_press(|_: &mut State, _: &mut Tx| {})
                    .child(text("Save").color(Color::BLACK)),
            )
            .child(
                text("Muted")
                    .key(format!("{place} low-contrast"))
                    .color(Color::srgb(0xE0E0E0)),
            )
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        audited_tree("window")
    }

    fn popup_view(_: &State, _: &mut Cx<State>) -> El {
        audited_tree("popup")
    }

    fn settle(rt: &mut crate::Runtime<State>) {
        for _ in 0..6 {
            rt.frame(1.0 / 60.0);
        }
    }

    let app = App::new(AppSpec::new("popup-a11y-audit", (400.0, 300.0), State::default, view))
        .popup_host(|s| &mut s.host);
    let mut rt = app.headless_runtime((400.0, 300.0), Env::default());
    rt.state
        .host
        .bind_simulated(PopupAnchorRect::new(0.0, 0.0, 400.0, 300.0));
    settle(&mut rt);

    rt.update(|s, _| {
        let spec = PopupSpec::new(PopupPlacement::at_point(150.0, 50.0, (200.0, 140.0)))
            .dismiss_on_outside_click(false);
        if let PopupOutcome::Native(h) = s.host.open_shared(&spec, popup_view) {
            s.popup = Some(h.id());
        }
    });
    settle(&mut rt);
    let id = rt.state.popup.expect("shared popup opened");

    let window_issues = rt.a11y_audit();
    let popup_issues = rt
        .state
        .host
        .popup_a11y_audit(id)
        .expect("open shared popup audit");

    let summary = |issues: &[crate::A11yIssue]| -> Vec<(Option<String>, A11yAuditRule)> {
        issues.iter().map(|i| (i.key.clone(), i.rule)).collect()
    };
    assert_eq!(
        summary(&window_issues),
        vec![
            (Some("window unnamed".into()), A11yAuditRule::UnnamedControl),
            (Some("window image".into()), A11yAuditRule::UnnamedImage),
            (Some("window label".into()), A11yAuditRule::LabelInNameMismatch),
        ]
    );
    assert_eq!(
        summary(&popup_issues),
        vec![
            (Some("popup unnamed".into()), A11yAuditRule::UnnamedControl),
            (Some("popup image".into()), A11yAuditRule::UnnamedImage),
            (Some("popup label".into()), A11yAuditRule::LabelInNameMismatch),
        ]
    );
    let mismatch = popup_issues
        .iter()
        .find(|i| i.rule == A11yAuditRule::LabelInNameMismatch)
        .expect("label-in-name-mismatch issue");
    assert!(
        mismatch.detail.contains("Close") && mismatch.detail.contains("Save"),
        "expected visible text and label in detail, got: {}",
        mismatch.detail
    );

    // Explicit options filter keys, disable rules, and enable opt-in contrast checks.
    let opts = A11yAuditOptions::new()
        .allow_key("popup unnamed")
        .disable(A11yAuditRule::UnnamedImage)
        .with_contrast(true);
    let filtered = rt
        .state
        .host
        .popup_a11y_audit_with(id, &opts)
        .expect("open shared popup audit_with");
    assert_eq!(
        summary(&filtered),
        vec![
            (Some("popup label".into()), A11yAuditRule::LabelInNameMismatch),
            (Some("popup low-contrast".into()), A11yAuditRule::LowTextContrast),
        ]
    );

    // Dismissing the popup makes both audit calls return None instead of silently empty.
    rt.state.host.dismiss(id, PopupDismissReason::Programmatic);
    assert!(rt.state.host.popup_a11y_audit(id).is_none());
    assert!(rt.state.host.popup_a11y_audit_with(id, &opts).is_none());
}

#[test]
fn simulated_standalone_popup_a11y_audit_handles_contentless_clean_and_stateful_popups() {
    use crate::{A11yAuditOptions, A11yAuditRule};

    fn clean_view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full().h_full().child(
            el().key("ok")
                .role("button")
                .label("Save")
                .size(60.0, 30.0)
                .on_press(|_: &mut (), _: &mut Tx| {})
                .child(text("Save")),
        )
    }

    let mut host = PopupHost::simulated((400.0, 300.0));
    let spec = PopupSpec::new(PopupPlacement::at_point(20.0, 20.0, (160.0, 80.0)))
        .dismiss_on_outside_click(false);

    // A bare popup has no retained content before its first frame, then audits as empty once
    // polled, and returns None again once dismissed.
    let bare = host.open(&spec).into_handle().expect("bare popup opened");
    assert!(host.popup_a11y_audit(bare.id()).is_none());
    assert!(host.popup_a11y_audit_with(bare.id(), &A11yAuditOptions::new()).is_none());
    let _ = host.poll_events();
    assert_eq!(host.popup_a11y_audit(bare.id()), Some(Vec::new()));
    host.dismiss(bare.id(), PopupDismissReason::Programmatic);
    assert!(host.popup_a11y_audit(bare.id()).is_none());

    // A clean stateful popup returns Some(vec![]).
    let clean = host
        .open_stateful(&spec, |_| (), clean_view)
        .into_handle()
        .expect("clean popup opened");
    let _ = host.poll_events();
    assert_eq!(host.popup_a11y_audit(clean.id()), Some(Vec::new()));

    // A popup opened with open_with reports issues on its retained tree.
    let bad = host
        .open_with(&spec, |_, _| {
            el().w_full()
                .h_full()
                .child(el().key("anon-img").role("image").size(30.0, 30.0))
        })
        .into_handle()
        .expect("bad popup opened");
    let _ = host.poll_events();
    let issues = host.popup_a11y_audit(bad.id()).expect("bad popup audit");
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].key.as_deref(), Some("anon-img"));
    assert_eq!(issues[0].rule, A11yAuditRule::UnnamedImage);
}
