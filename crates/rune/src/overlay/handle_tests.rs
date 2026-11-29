//! Requests sent through an `OverlayHandle`: keys, show and hide, placement, input and urgent
//! updates.

use super::*;
use super::tests::width_overlay;

#[test]
fn the_latest_of_request_keys_and_release_keys_wins() {
    let shared = Arc::new(Shared::<u32>::default());
    let handle = OverlayHandle { shared: shared.clone() };
    handle.request_keys();
    handle.release_keys();
    let q = std::mem::take(&mut *shared.core.requests.lock().unwrap());
    assert_eq!(q.keys, Some(KeyRequest::Release));
    handle.release_keys();
    handle.request_keys();
    let q = std::mem::take(&mut *shared.core.requests.lock().unwrap());
    assert_eq!(q.keys, Some(KeyRequest::Take));
}

#[test]
fn handle_requests_collapse_and_updates_keep_their_order() {
    let shared = Arc::new(Shared::<u32>::default());
    let handle = OverlayHandle { shared: shared.clone() };
    assert_eq!(handle.availability(), Availability::Unknown);
    handle.show();
    handle.update(|n, _| *n += 1);
    handle.place(ScreenEdge::Bottom, 24.0);
    handle.set_align(Align::End, 12.0);
    handle.resize((300.0, 80.0));
    handle.update(|n, _| *n *= 3);
    handle.hide();
    let q = std::mem::take(&mut *shared.core.requests.lock().unwrap());
    let updates = shared.updates.lock().unwrap().take();
    assert_eq!(q.visible(), Some(false), "the latest show/hide wins");
    assert_eq!((q.edge, q.margin), (Some(ScreenEdge::Bottom), Some(24.0)));
    assert_eq!((q.align, q.size), (Some((Align::End, 12.0)), Some((300.0, 80.0))));
    let mut n = 0;
    for f in updates {
        f(&mut n, &mut Tx::default());
    }
    assert_eq!(n, 3);
    shared.core.availability.store(2, Ordering::Release);
    assert_eq!(handle.availability(), Availability::Unavailable);
}

#[test]
fn overlay_input_switch_waits_for_owned_drag_release() {
    fn view(_: &Vec<crate::Phase>, _: &mut Cx<Vec<crate::Phase>>) -> El {
        crate::el().w_full().h_full().hit().on_drag(|phases: &mut Vec<crate::Phase>, drag, _| phases.push(drag.phase))
    }
    let app = AppSpec {
        title: "input switch", size: (100.0, 100.0), min_size: None, init: Vec::new, view,
        scenes: &[], fonts: &[], families: ("sans-serif", "monospace"), setup: None, poll: None, on_key: None,
    };
    let spec = OverlaySpec::new("input switch", app.size, view).options(OverlayOptions { input: OverlayInput::All, ..Default::default() });
    let (mut overlay, handle) = Overlay::new(spec, Vec::new(), &app);
    overlay.rt.frame(0.0);
    overlay.rt.pointer_down(10.0, 10.0);
    handle.set_input(OverlayInput::Regions);
    handle.set_input(OverlayInput::None);
    overlay.core.pending_input = overlay.shared.core.requests.lock().unwrap().input.take();
    overlay.apply_input();
    assert_eq!(overlay.options.input, OverlayInput::All, "an owned gesture retains its old native mode");
    overlay.rt.pointer_move(150.0, 150.0);
    overlay.rt.pointer_up(150.0, 150.0);
    overlay.apply_input();
    overlay.rt.frame(0.0);
    assert_eq!(overlay.options.input, OverlayInput::None);
    assert_eq!(overlay.rt.state.first(), Some(&crate::Phase::Down));
    assert_eq!(overlay.rt.state.last(), Some(&crate::Phase::Up), "release is delivered even outside the canvas");
    assert!(!overlay.rt.pointer_captured());
}

#[test]
fn overlay_update_urgent_latches_and_consumes_urgent_frame() {
    let mut overlay = width_overlay("urgent overlay");
    let handle = OverlayHandle { shared: overlay.shared.clone() };
    handle.update_urgent(|w, _| *w = 42.0);
    let updates = overlay.shared.updates.lock().unwrap().take();
    for f in updates { let _ = overlay.rt.update_if(f); }
    assert_eq!(overlay.rt.state, 42.0);
    assert!(overlay.rt.core_mut().take_urgent_frame());
    assert!(!overlay.rt.core_mut().take_urgent_frame());
}
