use std::time::Duration;

use super::{
    InputSource, MAX_QUEUED, OwnershipEffect, OwnershipEvent, PointerOwnership, PointerQueue,
    button_mask, screen_to_local,
};
use crate::overlay::{KeyPolicy, Overlay, OverlayCore, OverlayOptions, OverlaySpec, Presence};
use crate::tooling::AppSpec;
use crate::{
    Cx, Drag, El, GesturePhase, Haptic, Mods, OverlayInput, PointerButton, PointerInput,
    ScrollSpec, Tx, WheelDelta, col, el,
};

fn step_vec(owner: &mut PointerOwnership, event: OwnershipEvent) -> Vec<OwnershipEffect> {
    owner.step(event).into_iter().collect()
}

#[test]
fn pointer_ownership_interleaving_rules_across_every_phase() {
    let mut o = PointerOwnership::default();
    assert_eq!(o, PointerOwnership::Idle);
    assert!(!o.is_injected());

    // In Idle or Hovering, the latest source takes ownership.
    assert_eq!(step_vec(&mut o, OwnershipEvent::Move(InputSource::Native)), [OwnershipEffect::Dispatch]);
    assert_eq!(o, PointerOwnership::Hovering(InputSource::Native));
    assert_eq!(step_vec(&mut o, OwnershipEvent::Move(InputSource::Injected)), [OwnershipEffect::Dispatch]);
    assert_eq!(o, PointerOwnership::Hovering(InputSource::Injected));
    assert!(o.is_injected());

    // Native Leave while Injected is hovering does not yank injected hover.
    assert!(step_vec(&mut o, OwnershipEvent::Leave(InputSource::Native)).is_empty());
    assert_eq!(o, PointerOwnership::Hovering(InputSource::Injected));

    // Injected Down captures until all injected buttons release; native events are ignored.
    assert_eq!(
        step_vec(&mut o, OwnershipEvent::Down { source: InputSource::Injected, button: PointerButton::Primary }),
        [OwnershipEffect::Dispatch]
    );
    assert_eq!(
        o,
        PointerOwnership::Captured { owner: InputSource::Injected, buttons: button_mask(PointerButton::Primary) }
    );
    assert!(o.captured_by_injected());
    for ignored in [
        OwnershipEvent::Move(InputSource::Native),
        OwnershipEvent::Down { source: InputSource::Native, button: PointerButton::Primary },
        OwnershipEvent::Up { source: InputSource::Native, button: PointerButton::Primary },
        OwnershipEvent::Wheel(InputSource::Native),
        OwnershipEvent::Leave(InputSource::Native),
        OwnershipEvent::Cancel(InputSource::Native),
    ] {
        assert!(step_vec(&mut o, ignored).is_empty(), "native {ignored:?} ignored during injected capture");
    }

    // Multi-button capture stays captured until the last button releases.
    assert_eq!(
        step_vec(&mut o, OwnershipEvent::Down { source: InputSource::Injected, button: PointerButton::Secondary }),
        [OwnershipEffect::Dispatch]
    );
    assert_eq!(
        step_vec(&mut o, OwnershipEvent::Up { source: InputSource::Injected, button: PointerButton::Primary }),
        [OwnershipEffect::Dispatch]
    );
    assert!(o.captured_by_injected());
    assert!(step_vec(&mut o, OwnershipEvent::Move(InputSource::Native)).is_empty());
    assert_eq!(
        step_vec(&mut o, OwnershipEvent::Up { source: InputSource::Injected, button: PointerButton::Secondary }),
        [OwnershipEffect::Dispatch]
    );
    assert_eq!(o, PointerOwnership::Hovering(InputSource::Injected));

    // Once released, native input can take ownership and capture; injected is then ignored.
    assert_eq!(
        step_vec(&mut o, OwnershipEvent::Down { source: InputSource::Native, button: PointerButton::Primary }),
        [OwnershipEffect::Dispatch]
    );
    assert!(!o.is_injected());
    for ignored in [
        OwnershipEvent::Move(InputSource::Injected),
        OwnershipEvent::Down { source: InputSource::Injected, button: PointerButton::Primary },
        OwnershipEvent::Up { source: InputSource::Injected, button: PointerButton::Primary },
        OwnershipEvent::Wheel(InputSource::Injected),
        OwnershipEvent::Leave(InputSource::Injected),
        OwnershipEvent::Cancel(InputSource::Injected),
    ] {
        assert!(step_vec(&mut o, ignored).is_empty(), "injected {ignored:?} ignored during native capture");
    }
    assert_eq!(step_vec(&mut o, OwnershipEvent::Cancel(InputSource::Native)), [OwnershipEffect::CancelCapture]);
    assert_eq!(o, PointerOwnership::Idle);

    // Reset (hide/fade) always returns Idle.
    step_vec(&mut o, OwnershipEvent::Down { source: InputSource::Injected, button: PointerButton::Primary });
    assert!(step_vec(&mut o, OwnershipEvent::Reset).is_empty());
    assert_eq!(o, PointerOwnership::Idle);
}

#[test]
fn pointer_queue_coalesces_moves_rejects_non_finite_and_bounds_overflow() {
    let mut q = PointerQueue::default();
    // Non-finite events are ignored and do not wake.
    for bad in [
        PointerInput::move_to(f32::NAN, 1.0),
        PointerInput::move_to(1.0, f32::INFINITY),
        PointerInput::down(f32::NEG_INFINITY, 0.0, PointerButton::Primary),
        PointerInput::up(0.0, f32::NAN, PointerButton::Primary),
        PointerInput::wheel_lines(0.0, 0.0, f32::NAN, -1.0),
        PointerInput::wheel_points(0.0, 0.0, 0.0, f32::INFINITY),
    ] {
        assert!(!q.push(bad));
    }
    assert_eq!(q.len(), 0);

    // Empty-to-non-empty wakes once; consecutive moves coalesce in place.
    assert!(q.push(PointerInput::move_to(1.0, 2.0)));
    assert!(!q.push(PointerInput::move_to(3.0, 4.0)));
    assert!(!q.push(PointerInput::move_to(5.0, 6.0)));
    assert_eq!(q.len(), 1);
    // Moves never coalesce across Down/Up/Wheel/Leave/Cancel.
    assert!(!q.push(PointerInput::down(5.0, 6.0, PointerButton::Primary)));
    assert!(!q.push(PointerInput::move_to(10.0, 12.0)));
    assert!(!q.push(PointerInput::move_to(14.0, 16.0)));
    assert!(!q.push(PointerInput::up(14.0, 16.0, PointerButton::Primary)));
    let (batch, n) = q.drain_to_array().unwrap();
    assert_eq!(
        &batch[..n],
        &[
            PointerInput::move_to(5.0, 6.0),
            PointerInput::down(5.0, 6.0, PointerButton::Primary),
            PointerInput::move_to(14.0, 16.0),
            PointerInput::up(14.0, 16.0, PointerButton::Primary),
        ]
    );
    assert!(q.drain_to_array().is_none());

    // Overflow prefers dropping the oldest Move so Down/Up pairs survive.
    assert!(q.push(PointerInput::move_to(0.0, 0.0)));
    for i in 0..(MAX_QUEUED - 1) {
        let btn = if i % 2 == 0 { PointerInput::down(1.0, 1.0, PointerButton::Primary) } else { PointerInput::up(1.0, 1.0, PointerButton::Primary) };
        assert!(!q.push(btn));
    }
    assert_eq!(q.len(), MAX_QUEUED);
    assert!(!q.push(PointerInput::Leave));
    assert_eq!(q.len(), MAX_QUEUED);
    let (batch, n) = q.drain_to_array().unwrap();
    assert_eq!(n, MAX_QUEUED);
    assert!(matches!(batch[0], PointerInput::Down { .. }), "oldest Move dropped before Down");
    assert_eq!(batch[n - 1], PointerInput::Leave);

    // When full of non-moves, overflow drops the oldest entry cleanly without panicking.
    for i in 0..(MAX_QUEUED + 10) {
        q.push(PointerInput::wheel_points(i as f32, 0.0, 0.0, -1.0));
    }
    let (batch, n) = q.drain_to_array().unwrap();
    assert_eq!(n, MAX_QUEUED);
    assert_eq!(batch[0], PointerInput::wheel_points(10.0, 0.0, 0.0, -1.0));
    assert_eq!(batch[n - 1], PointerInput::wheel_points((MAX_QUEUED + 9) as f32, 0.0, 0.0, -1.0));
}

#[test]
fn screen_to_local_handles_scales_negative_monitors_and_hidden_none() {
    assert_eq!(screen_to_local(None, (100, 200)), None);
    assert_eq!(screen_to_local(Some(((0, 0), 0.0)), (10, 10)), None);
    assert_eq!(screen_to_local(Some(((0, 0), -1.0)), (10, 10)), None);
    assert_eq!(screen_to_local(Some(((0, 0), f32::NAN)), (10, 10)), None);

    // 1x primary display.
    assert_eq!(screen_to_local(Some(((100, 200), 1.0)), (150, 240)), Some((50.0, 40.0)));
    // 1.5x fractional DPI Windows secondary monitor to the left (negative origin).
    assert_eq!(screen_to_local(Some(((-1920, -1080), 1.5)), (-1890, -1050)), Some((20.0, 20.0)));
    // 2x Retina display with out-of-bounds point (captured drag leaving overlay).
    assert_eq!(screen_to_local(Some(((500, 300), 2.0)), (476, 360)), Some((-12.0, 30.0)));

    // OverlayHandle::screen_to_local returns None while hidden, fading, or uncreated, and
    // stays accurate when content-sized overlays change size.
    fn view(_: &(), _: &mut Cx<()>) -> El { el().size(100.0, 40.0) }
    let app = AppSpec::new("s2l", (100.0, 40.0), || (), view);
    let (mut overlay, handle) = Overlay::new(OverlaySpec::new("s2l", app.size, view).options(Default::default()), (), &app);
    assert_eq!(handle.screen_to_local((100, 100)), None, "uncreated/hidden returns None");

    overlay.presence = Presence::Shown { occluded: false };
    overlay.set_test_screen_transform(Some((-1920, 40)), 1.25);
    assert_eq!(handle.screen_to_local((-1895, 65)), Some((20.0, 20.0)));
    // Content-sized resize does not break origin/scale mapping.
    overlay.at.size = (240.0, 120.0);
    assert_eq!(handle.screen_to_local((-1895, 65)), Some((20.0, 20.0)));

    // Hiding or fading out clears screen_to_local back to None.
    overlay.hide_fading(Duration::from_millis(120));
    assert_eq!(handle.screen_to_local((-1895, 65)), None);
}

struct Trace {
    zoom: f32,
    events: Vec<String>,
    scroll_y: std::rc::Rc<std::cell::Cell<f32>>,
    magnify: f32,
    had_input_time: bool,
}

impl Trace {
    fn new(zoom: f32) -> Self {
        Self { zoom, events: Vec::new(), scroll_y: std::rc::Rc::new(std::cell::Cell::new(0.0)), magnify: 0.0, had_input_time: false }
    }
}

fn parity_view(s: &Trace, cx: &mut Cx<Trace>) -> El {
    cx.zoom(s.zoom);
    let scroll_y = s.scroll_y.clone();
    let target = el()
        .key("target")
        .size(120.0, 220.0)
        .hit()
        .pointer_buttons([PointerButton::Secondary])
        .on_hover(|t: &mut Trace| t.events.push("hover".into()))
        .on_hover_change(|t: &mut Trace, on, _| t.events.push(format!("hover_change:{on}")))
        .on_press(|t: &mut Trace, tx: &mut Tx| {
            t.had_input_time |= tx.input_time().is_some();
            t.events.push("press".into());
        })
        .on_double_press(|t: &mut Trace| t.events.push("double_press".into()))
        .on_secondary_press(|t: &mut Trace, p, _| t.events.push(format!("sec:{:.1},{:.1}", p.x, p.y)))
        .on_button(|t: &mut Trace, btn, _| { t.events.push(format!("btn:{btn:?}")); true })
        .on_drag(|t: &mut Trace, d: &mut Drag, _| {
            t.events.push(format!("drag:{:?}:{:.1},{:.1}:c={}", d.phase, d.x, d.y, d.cancelled()));
        })
        .on_wheel(|t: &mut Trace, w, _| {
            t.events.push(format!("wheel:{:.1},{:.1}:p={}:n={}:ph={:?}", w.dx, w.dy, w.precise, w.notch, w.phase));
            false
        })
        .on_magnify(|t: &mut Trace, m, _| {
            t.magnify += m.delta;
            t.events.push(format!("magnify:{:.2}", m.delta));
            true
        });
    let scroller = col()
        .key("scroll")
        .size(120.0, 80.0)
        .scroll(ScrollSpec::default())
        .on_scroll_offset(move |pos| scroll_y.set(pos.offset[1]))
        .child(target)
        .child(el().size(120.0, 400.0));
    col().size(200.0, 140.0).child(scroller)
}

fn run_parity_sequence(injected: bool, zoom: f32) -> (Vec<String>, f32, f32, bool) {
    let app = AppSpec::new("parity", (200.0, 140.0), || Trace::new(1.0), parity_view);
    let spec = OverlaySpec::new("parity", app.size, parity_view)
        .options(OverlayOptions { input: OverlayInput::All, ..Default::default() });
    let (mut overlay, handle) = Overlay::new(spec, Trace::new(zoom), &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.wall_start = None;
    overlay.rt.set_viewport(app.size, 1.0);
    overlay.rt.frame(0.0);

    let mut send = |ev: PointerInput| {
        if injected {
            handle.send_pointer(ev);
            overlay.drain_injected_pointers();
        } else {
            let _stamp = crate::input::time::arrived_now();
            overlay.dispatch_pointer(InputSource::Native, ev);
        }
        overlay.rt.frame(1.0 / 60.0);
    };

    let pt = (30.0 * zoom, 20.0 * zoom);
    // 1. Hover enter & move.
    send(PointerInput::move_to(pt.0, pt.1));
    send(PointerInput::move_to(pt.0 + 4.0, pt.1 + 2.0));
    // 2. Single click + double click within slop and interval.
    send(PointerInput::down(pt.0, pt.1, PointerButton::Primary));
    send(PointerInput::up(pt.0, pt.1, PointerButton::Primary));
    send(PointerInput::down(pt.0, pt.1, PointerButton::Primary));
    send(PointerInput::up(pt.0, pt.1, PointerButton::Primary));
    // 3. Press, leave overlay bounds, return inside, release.
    send(PointerInput::down(pt.0, pt.1, PointerButton::Primary));
    send(PointerInput::move_to(260.0, 20.0));
    send(PointerInput::move_to(pt.0 + 10.0, pt.1));
    send(PointerInput::up(pt.0 + 10.0, pt.1, PointerButton::Primary));
    // 4. Secondary click & secondary drag.
    send(PointerInput::down(pt.0, pt.1, PointerButton::Secondary));
    send(PointerInput::up(pt.0, pt.1, PointerButton::Secondary));
    send(PointerInput::down(pt.0, pt.1, PointerButton::Secondary));
    send(PointerInput::move_to(pt.0 + 20.0, pt.1 + 10.0));
    send(PointerInput::up(pt.0 + 20.0, pt.1 + 10.0, PointerButton::Secondary));
    // 5. Extra buttons: Middle, Back, Forward.
    for btn in [PointerButton::Middle, PointerButton::Back, PointerButton::Forward] {
        send(PointerInput::down(pt.0, pt.1, btn));
        send(PointerInput::up(pt.0, pt.1, btn));
    }
    // 6. Wheel lines, wheel points, Shift+wheel, Ctrl+wheel (scrolls on macOS, magnifies elsewhere).
    send(PointerInput::wheel_lines(pt.0, pt.1, 0.0, -1.0));
    send(PointerInput::wheel_points(pt.0, pt.1, 0.0, -24.0));
    send(PointerInput::Wheel {
        x: pt.0, y: pt.1,
        delta: WheelDelta::Lines { dx: 0.0, dy: -1.0 },
        mods: Mods { shift: true, ..Default::default() },
        phase: GesturePhase::Moved,
    });
    send(PointerInput::Wheel {
        x: pt.0, y: pt.1,
        delta: WheelDelta::Lines { dx: 0.0, dy: -1.0 },
        mods: Mods { ctrl: true, cmd: !cfg!(target_os = "macos"), ..Default::default() },
        phase: GesturePhase::Moved,
    });
    // 7. Drag cancelled via Cancel, then Leave.
    send(PointerInput::down(pt.0, pt.1, PointerButton::Primary));
    send(PointerInput::move_to(pt.0 + 16.0, pt.1));
    send(PointerInput::Cancel);
    send(PointerInput::Leave);

    let s = &overlay.rt.state;
    (s.events.clone(), s.scroll_y.get(), s.magnify, s.had_input_time)
}

#[test]
fn native_and_injected_pointer_streams_produce_identical_handler_traces() {
    for zoom in [1.0, 1.5] {
        let native = run_parity_sequence(false, zoom);
        let injected = run_parity_sequence(true, zoom);
        assert_eq!(injected.0, native.0, "handler traces must match at zoom={zoom}");
        assert_eq!(injected.1, native.1, "scroll offsets must match at zoom={zoom}");
        assert_eq!(injected.2, native.2, "magnify deltas must match at zoom={zoom}");
        assert!(injected.3, "injected input stamps arrived_now() for Tx::input_time()");
        assert!(injected.0.iter().any(|e| e == "double_press"), "double click paired");
        assert!(injected.0.iter().any(|e| e.starts_with("sec:")), "secondary click fired");
        assert!(injected.0.iter().any(|e| e == "btn:Middle"), "middle button fired");
        assert!(injected.0.iter().any(|e| e.contains("c=true")), "Cancel delivered cancelled drag");
        assert!(injected.1 > 0.0, "wheel scrolled the ScrollSpec container");
        let wheel_calls = injected.0.iter().filter(|e| e.starts_with("wheel:")).count();
        if cfg!(target_os = "macos") {
            assert_eq!(injected.2, 0.0, "macOS Ctrl+wheel scrolls instead of triggering on_magnify");
            assert_eq!(wheel_calls, 3, "macOS Ctrl+WheelDelta::Lines routed through on_wheel/scroll");
        } else {
            assert!(injected.2 != 0.0, "Ctrl+wheel triggered on_magnify");
            assert_eq!(wheel_calls, 2, "off-macOS Ctrl+WheelDelta::Lines routed to on_magnify");
        }
    }
}

#[test]
fn injected_input_bypasses_click_through_and_drops_when_hidden_or_fading() {
    #[derive(Default)]
    struct S { clicks: u32, cancelled: u32 }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("btn").size(80.0, 40.0).hit()
            .on_press(|s: &mut S| s.clicks += 1)
            .on_drag(|s: &mut S, d: &mut Drag, _| { if d.cancelled() { s.cancelled += 1; } })
    }
    for policy in [OverlayInput::None, OverlayInput::Regions] {
        let app = AppSpec::new("policy", (100.0, 60.0), S::default, view);
        let spec = OverlaySpec::new("policy", app.size, view)
            .options(OverlayOptions { input: policy, keys: KeyPolicy::None, ..Default::default() });
        let (mut overlay, handle) = Overlay::new(spec, S::default(), &app);
        overlay.rt.frame(0.0);

        // Hidden: events are dropped and never replay on later show.
        handle.send_pointer(PointerInput::down(20.0, 20.0, PointerButton::Primary));
        handle.send_pointer(PointerInput::up(20.0, 20.0, PointerButton::Primary));
        overlay.drain_injected_pointers();
        overlay.presence = Presence::Shown { occluded: false };
        overlay.drain_injected_pointers();
        overlay.rt.frame(0.0);
        assert_eq!(overlay.rt.state.clicks, 0, "{policy:?}: hidden events must not replay");

        // Shown with OverlayInput::None or Regions: injected click still hits.
        handle.send_pointer(PointerInput::move_to(20.0, 20.0));
        handle.send_pointer(PointerInput::down(20.0, 20.0, PointerButton::Primary));
        handle.send_pointer(PointerInput::up(20.0, 20.0, PointerButton::Primary));
        overlay.drain_injected_pointers();
        overlay.rt.frame(0.0);
        assert_eq!(overlay.rt.state.clicks, 1, "{policy:?}: injected click must bypass OS input policy");

        // Mid-drag hide cancels capture, resets ownership to Idle, and drops queued events.
        handle.send_pointer(PointerInput::down(20.0, 20.0, PointerButton::Primary));
        overlay.drain_injected_pointers();
        overlay.rt.frame(0.0);
        assert!(overlay.core.pointer_owner.captured_by_injected());
        handle.send_pointer(PointerInput::move_to(40.0, 20.0));
        overlay.hide();
        overlay.rt.frame(0.0);
        assert_eq!(overlay.core.pointer_owner, PointerOwnership::Idle);
        assert_eq!(overlay.shared.core.pointers.lock().unwrap().len(), 0);
        assert_eq!(overlay.rt.state.cancelled, 1, "{policy:?}: hide cancels active injected drag");

        // FadingOut also drops injected events.
        overlay.presence = Presence::Shown { occluded: false };
        overlay.hide_fading(Duration::from_millis(150));
        handle.send_pointer(PointerInput::down(20.0, 20.0, PointerButton::Primary));
        handle.send_pointer(PointerInput::up(20.0, 20.0, PointerButton::Primary));
        overlay.drain_injected_pointers();
        overlay.rt.frame(0.0);
        assert_eq!(overlay.rt.state.clicks, 1, "{policy:?}: fading overlay drops injected input");
    }
}

#[test]
fn injected_press_refuses_window_drag_and_drag_out_suppresses_cursor_and_keeps_haptics() {
    #[derive(Default)]
    struct S { pressed: u32 }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(120.0, 80.0)
            .child(el().key("bar").size(120.0, 30.0).hit().window_drag())
            .child(
                el().key("card").size(120.0, 50.0).hit()
                    .drag_out(|_: &S| Some(crate::DragItem::new().text("item")))
                    .on_press(|s: &mut S, tx: &mut Tx| { s.pressed += 1; tx.haptic(Haptic::Selection); }),
            )
    }
    let app = AppSpec::new("refuse", (120.0, 80.0), S::default, view);
    let spec = OverlaySpec::new("refuse", app.size, view)
        .options(OverlayOptions { input: OverlayInput::All, ..Default::default() });
    let (mut overlay, handle) = Overlay::new(spec, S::default(), &app);
    overlay.core.test_window_backing = true;
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.set_viewport(app.size, 1.0);
    overlay.rt.frame(0.0);

    // 1. Injected press + drag on a window_drag region refuses native window drag.
    handle.send_pointer(PointerInput::move_to(20.0, 15.0));
    handle.send_pointer(PointerInput::down(20.0, 15.0, PointerButton::Primary));
    handle.send_pointer(PointerInput::move_to(80.0, 15.0));
    handle.send_pointer(PointerInput::up(80.0, 15.0, PointerButton::Primary));
    overlay.drain_injected_pointers();
    overlay.rt.frame(0.0);
    assert_eq!(overlay.core.test_window_drags, 0, "injected press must never start native window_drag");
    assert_eq!(overlay.core.position_owner, super::super::input::PositionOwner::Managed);

    // 2. Injected press + drag on a drag_out + on_press element refuses OS drag_out,
    // keeps pointer_owner.is_injected() (suppressing apply_cursor), and runs in-app press/haptic.
    handle.send_pointer(PointerInput::move_to(20.0, 50.0));
    handle.send_pointer(PointerInput::down(20.0, 50.0, PointerButton::Primary));
    handle.send_pointer(PointerInput::move_to(80.0, 50.0));
    handle.send_pointer(PointerInput::up(80.0, 50.0, PointerButton::Primary));
    overlay.drain_injected_pointers();
    assert!(overlay.core.pointer_owner.is_injected(), "apply_cursor suppressed while injected owns pointer");
    overlay.rt.frame(0.0);
    assert!(overlay.rt.take_drag_out().is_none(), "injected drag must never start OS drag_out");
    assert_eq!(overlay.rt.state.pressed, 1, "in-app on_press still runs");
    assert_eq!(overlay.rt.take_haptics(), [Haptic::Selection], "handler haptics still work");

    // 3. Control: a native press + drag on the same window_drag bar (outside double-click slop)
    // still starts a native drag.
    overlay.dispatch_pointer(InputSource::Native, PointerInput::move_to(40.0, 15.0));
    overlay.dispatch_pointer(InputSource::Native, PointerInput::down(40.0, 15.0, PointerButton::Primary));
    overlay.dispatch_pointer(InputSource::Native, PointerInput::move_to(90.0, 15.0));
    overlay.dispatch_pointer(InputSource::Native, PointerInput::up(90.0, 15.0, PointerButton::Primary));
    assert_eq!(overlay.core.test_window_drags, 1, "native press still starts window_drag");
    assert!(!overlay.core.pointer_owner.is_injected(), "native input reclaimed pointer ownership");

    // Cross-thread Send + Sync check: another thread can call screen_to_local + send_pointer.
    overlay.set_test_screen_transform(Some((100, 100)), 1.0);
    let bg = handle.clone();
    std::thread::spawn(move || {
        let local = bg.screen_to_local((120, 120)).expect("transform published");
        assert_eq!(local, (20.0, 20.0));
        bg.send_pointer(PointerInput::move_to(local.0, local.1));
    }).join().unwrap();
    overlay.drain_injected_pointers();
}

#[test]
fn steady_state_send_pointer_moves_allocate_zero_heap_memory() {
    fn view(_: &(), _: &mut Cx<()>) -> El { el().key("box").size(100.0, 40.0).hit() }
    let app = AppSpec::new("alloc", (100.0, 40.0), || (), view);
    let (mut overlay, handle) = Overlay::new(OverlaySpec::new("alloc", app.size, view).options(Default::default()), (), &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.frame(0.0);
    // Warm one move/drain first.
    handle.send_pointer(PointerInput::move_to(10.0, 10.0));
    overlay.drain_injected_pointers();
    overlay.rt.frame(0.0);

    let before = crate::tooling::test_alloc::allocs();
    for i in 0..200 {
        handle.send_pointer(PointerInput::move_to((i % 90) as f32, 15.0));
    }
    overlay.drain_injected_pointers();
    assert_eq!(crate::tooling::test_alloc::allocs() - before, 0, "steady-state send_pointer moves must not allocate");
}

#[test]
fn overlay_wheel_line_and_glide_apply_to_notches_while_touchpad_points_stay_exact() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col().key("list").size(200.0, 200.0).scroll(ScrollSpec::default()).child(el().size(200.0, 2000.0)),
        )
    }
    let offset = |overlay: &Overlay<()>| {
        let id = overlay.rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("list")).unwrap().id;
        overlay.rt.core().semantic_view().scroll_state(id).unwrap().offset
    };
    let app = AppSpec::new("ov-wheel", (200.0, 200.0), || (), view);

    // 1. Overlay configured with wheel_line(60.0) and wheel_glide(false) jumps 60 pt immediately.
    let spec = OverlaySpec::new("launcher", app.size, view)
        .options(OverlayOptions { input: OverlayInput::All, ..Default::default() })
        .wheel_line(60.0)
        .wheel_glide(false);
    let (mut overlay, handle) = Overlay::new(spec, (), &app);
    // Exercise wheel_glide independent of the host OS's Reduce Motion preference.
    overlay.rt.set_system_reduced_motion(false);
    overlay.rt.wall_start = None;
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.set_viewport(app.size, 1.0);
    overlay.rt.frame(0.0);

    handle.send_pointer(PointerInput::wheel_lines(100.0, 100.0, 0.0, -1.0));
    overlay.drain_injected_pointers();
    assert!(!overlay.rt.frame(1.0 / 60.0), "overlay with wheel_glide(false) must not start ease frames");
    assert_eq!(offset(&overlay), 60.0);

    // Touchpad / point-precise deltas stay 1:1.
    handle.send_pointer(PointerInput::wheel_points(100.0, 100.0, 0.0, -24.0));
    overlay.drain_injected_pointers();
    assert!(!overlay.rt.frame(1.0 / 60.0));
    assert_eq!(offset(&overlay), 84.0);

    // 2. Overlay configured with wheel_line(90.0) and wheel_glide(true) eases and settles at 90 pt.
    let spec_glide = OverlaySpec::new("smooth", app.size, view)
        .options(OverlayOptions { input: OverlayInput::All, ..Default::default() })
        .wheel_line(90.0)
        .wheel_glide(true);
    let (mut glide_overlay, glide_handle) = Overlay::new(spec_glide, (), &app);
    glide_overlay.rt.set_system_reduced_motion(false);
    glide_overlay.rt.wall_start = None;
    glide_overlay.presence = Presence::Shown { occluded: false };
    glide_overlay.rt.set_viewport(app.size, 1.0);
    glide_overlay.rt.frame(0.0);

    glide_handle.send_pointer(PointerInput::wheel_lines(100.0, 100.0, 0.0, -1.0));
    glide_overlay.drain_injected_pointers();
    assert!(glide_overlay.rt.frame(1.0 / 60.0), "overlay with wheel_glide(true) must ease whole notch");
    let mut settled = false;
    for _ in 0..30 {
        if !glide_overlay.rt.frame(1.0 / 60.0) {
            settled = true;
            break;
        }
    }
    assert!(settled);
    assert!((offset(&glide_overlay) - 90.0).abs() < 1e-3);

    // 3. System Reduce Motion lands whole notches immediately even when wheel_glide(true) is set.
    glide_overlay.rt.set_system_reduced_motion(true);
    glide_overlay.rt.frame(0.0);
    glide_handle.send_pointer(PointerInput::wheel_lines(100.0, 100.0, 0.0, -1.0));
    glide_overlay.drain_injected_pointers();
    assert!(!glide_overlay.rt.frame(1.0 / 60.0), "system reduced motion must land whole notch immediately");
    assert!((offset(&glide_overlay) - 180.0).abs() < 1e-3);
}

#[test]
fn native_cancel_cancels_active_drag_without_press_and_respects_injected_ownership() {
    use crate::{Phase, PointerDispatch};

    #[derive(Default)]
    struct S {
        drag_ups: Vec<bool>,
        presses: u32,
        btn_presses: u32,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 120.0)
            .child(
                el().key("drag").size(200.0, 60.0).hit()
                    .on_press(|s: &mut S| s.presses += 1)
                    .on_drag(|s: &mut S, d: &mut Drag, _| {
                        if d.phase == Phase::Up { s.drag_ups.push(d.cancelled()); }
                    }),
            )
            .child(
                el().key("btn").size(200.0, 60.0).hit()
                    .on_press(|s: &mut S| s.btn_presses += 1),
            )
    }

    // 1. Batched dispatch: native down + move + cancel ends the drag cancelled with no press.
    let app = AppSpec::new("cancel-drag", (200.0, 120.0), S::default, view);
    let spec = OverlaySpec::new("cancel-drag", app.size, view)
        .options(OverlayOptions { input: OverlayInput::All, ..Default::default() });
    let (mut overlay, handle) = Overlay::new(spec, S::default(), &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.set_viewport(app.size, 1.0);
    overlay.rt.frame(0.0);

    overlay.dispatch_pointer(InputSource::Native, PointerInput::move_to(20.0, 20.0));
    overlay.dispatch_pointer(InputSource::Native, PointerInput::down(20.0, 20.0, PointerButton::Primary));
    overlay.dispatch_pointer(InputSource::Native, PointerInput::move_to(80.0, 20.0));
    overlay.rt.frame(0.0);
    overlay.dispatch_pointer(InputSource::Native, PointerInput::Cancel);
    overlay.rt.frame(0.0);

    assert_eq!(overlay.rt.state.drag_ups, [true], "native cancel must deliver cancelled Phase::Up");
    assert_eq!(overlay.rt.state.presses, 0, "native cancel must not fire on_press on drag target");
    assert!(overlay.rt.pointer().is_none(), "cancel leaves the pointer");
    assert!(!overlay.rt.pressing(), "cancel clears active press capture");
    assert_eq!(overlay.core.pointer_owner, PointerOwnership::Idle);

    // 2. Plain button press cancelled before release does not fire on_press.
    overlay.dispatch_pointer(InputSource::Native, PointerInput::move_to(20.0, 90.0));
    overlay.dispatch_pointer(InputSource::Native, PointerInput::down(20.0, 90.0, PointerButton::Primary));
    overlay.rt.frame(0.0);
    assert!(overlay.rt.pressing());
    overlay.dispatch_pointer(InputSource::Native, PointerInput::Cancel);
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.btn_presses, 0, "cancelled button press must not click");
    assert!(!overlay.rt.pressing());
    assert!(overlay.rt.pointer().is_none());

    // 3. Native cancel does not disrupt an active injected drag.
    handle.send_pointer(PointerInput::move_to(20.0, 20.0));
    handle.send_pointer(PointerInput::down(20.0, 20.0, PointerButton::Primary));
    handle.send_pointer(PointerInput::move_to(70.0, 20.0));
    overlay.drain_injected_pointers();
    overlay.rt.frame(0.0);
    assert!(overlay.core.pointer_owner.captured_by_injected());
    overlay.dispatch_pointer(InputSource::Native, PointerInput::Cancel);
    overlay.rt.frame(0.0);
    assert!(overlay.core.pointer_owner.captured_by_injected(), "native cancel must ignore injected capture");
    assert_eq!(overlay.rt.state.drag_ups, [true], "injected drag must remain active");
    handle.send_pointer(PointerInput::up(70.0, 20.0, PointerButton::Primary));
    overlay.drain_injected_pointers();
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.drag_ups, [true, false], "injected drag finishes normally on Up");

    // 4. Immediate pointer dispatch delivers cancelled Phase::Up without waiting for the next frame.
    let imm_spec = OverlaySpec::new("cancel-imm", app.size, view)
        .options(OverlayOptions { input: OverlayInput::All, ..Default::default() })
        .pointer_dispatch(PointerDispatch::Immediate);
    let (mut imm, _) = Overlay::new(imm_spec, S::default(), &app);
    imm.presence = Presence::Shown { occluded: false };
    imm.rt.set_viewport(app.size, 1.0);
    imm.rt.frame(0.0);
    imm.dispatch_pointer(InputSource::Native, PointerInput::move_to(20.0, 20.0));
    imm.dispatch_pointer(InputSource::Native, PointerInput::down(20.0, 20.0, PointerButton::Primary));
    imm.dispatch_pointer(InputSource::Native, PointerInput::move_to(80.0, 20.0));
    imm.rt.frame(0.0);
    imm.dispatch_pointer(InputSource::Native, PointerInput::Cancel);
    assert_eq!(imm.rt.state.drag_ups, [true], "Immediate dispatch must run cancelled Phase::Up right away");
    assert_eq!(imm.rt.state.presses, 0);
}

#[test]
fn blur_and_layer_focus_loss_reset_pointer_ownership_and_flush_deferred_input() {
    use super::super::input::PositionOwner;
    use crate::{KeyModifierState, PhysicalInput};
    use winit::keyboard::ModifiersState;

    #[derive(Default)]
    struct S {
        focus: Vec<bool>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 120.0).child(
            el().key("drag")
                .size(120.0, 60.0)
                .hit()
                .on_drag(|_: &mut S, _: &mut Drag, _| {}),
        )
    }
    let app = AppSpec::new("blur-reset", (200.0, 120.0), S::default, view);
    let spec = OverlaySpec::new("blur-reset", app.size, view)
        .options(OverlayOptions { input: OverlayInput::All, keys: KeyPolicy::OnDemand, ..Default::default() })
        .on_focus(|s: &mut S, focused, _| s.focus.push(focused));
    let (mut overlay, _) = Overlay::new(spec, S::default(), &app);
    overlay.rt.wall_start = None;
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.set_viewport(app.size, 1.0);
    overlay.rt.frame(0.0);

    // 1. CancelCapture clears control_click, resets ownership, and flushes deferred input.
    overlay.dispatch_pointer(InputSource::Native, PointerInput::move_to(20.0, 20.0));
    overlay.dispatch_pointer(InputSource::Native, PointerInput::down(20.0, 20.0, PointerButton::Primary));
    assert!(overlay.rt.pointer_captured());
    overlay.core.control_click = true;
    overlay.core.position_owner = PositionOwner::Dragging;
    overlay.core.pending_input = Some(OverlayInput::Regions);
    overlay.apply_input();
    assert_eq!(overlay.core.options.input, OverlayInput::All);
    overlay.dispatch_pointer(InputSource::Native, PointerInput::Cancel);
    assert!(!overlay.core.control_click && !overlay.rt.pointer_captured());
    assert_eq!((overlay.core.pointer_owner, overlay.core.position_owner), (PointerOwnership::Idle, PositionOwner::Managed));
    assert_eq!((overlay.core.options.input, overlay.core.pending_input), (OverlayInput::Regions, None));
    // While idle (e.g. after begin_window_drag), only native Cancel clears Dragging; User stays pinned.
    overlay.core.position_owner = PositionOwner::Dragging;
    overlay.dispatch_pointer(InputSource::Injected, PointerInput::Cancel);
    assert_eq!(overlay.core.position_owner, PositionOwner::Dragging);
    overlay.dispatch_pointer(InputSource::Native, PointerInput::Cancel);
    assert_eq!(overlay.core.position_owner, PositionOwner::Managed);
    overlay.core.position_owner = PositionOwner::User;
    overlay.dispatch_pointer(InputSource::Native, PointerInput::Cancel);
    assert_eq!(overlay.core.position_owner, PositionOwner::User);
    overlay.core.position_owner = PositionOwner::Managed;

    // 2. Normal focused -> unfocused transition resets ownership/position and flushes pending_input.
    overlay.core.options.input = OverlayInput::All;
    overlay.apply_window_focus(true);
    overlay.dispatch_pointer(InputSource::Native, PointerInput::move_to(20.0, 20.0));
    overlay.dispatch_pointer(InputSource::Native, PointerInput::down(20.0, 20.0, PointerButton::Primary));
    overlay.core.control_click = true;
    overlay.core.position_owner = PositionOwner::Dragging;
    overlay.core.mods = ModifiersState::CONTROL | ModifiersState::SHIFT | ModifiersState::CAPS_LOCK;
    overlay.rt.set_key_modifier_state(KeyModifierState::default().with_alt_graph(true).with_hyper(true).with_xkb_meta(true).with_caps_lock(true));
    overlay.core.pending_input = Some(OverlayInput::None);
    overlay.apply_input();
    assert_eq!(overlay.core.options.input, OverlayInput::All);
    overlay.apply_window_focus(false);
    assert_eq!(overlay.rt.state.focus, [true, false]);
    assert!(!overlay.core.control_click);
    assert_eq!(overlay.core.pointer_owner, PointerOwnership::Idle);
    assert_eq!(overlay.core.position_owner, PositionOwner::Managed);
    assert!(!overlay.rt.pointer_captured());
    assert!(!overlay.rt.core().any_button_down());
    assert_eq!(overlay.core.options.input, OverlayInput::None);
    assert_eq!(overlay.core.pending_input, None);
    assert!(overlay.core.mods == ModifiersState::CAPS_LOCK);
    assert_eq!(overlay.rt.key_modifier_state(), KeyModifierState::default().with_caps_lock(true));

    // 3. Repeat blur while already unfocused clears stale capture, position, mods, and pending input.
    overlay.core.options.input = OverlayInput::All;
    overlay.dispatch_pointer(InputSource::Native, PointerInput::move_to(20.0, 20.0));
    overlay.dispatch_pointer(InputSource::Native, PointerInput::down(20.0, 20.0, PointerButton::Primary));
    assert!(overlay.rt.pointer_captured());
    overlay.core.control_click = true;
    overlay.core.position_owner = PositionOwner::Dragging;
    overlay.core.pending_input = Some(OverlayInput::Regions);
    overlay.rt.core_mut().physical_input(PhysicalInput::Modifiers(Mods { ctrl: true, ..Default::default() }));
    overlay.apply_window_focus(false);
    assert_eq!(overlay.rt.state.focus, [true, false]);
    assert!(!overlay.core.control_click);
    assert_eq!(overlay.core.pointer_owner, PointerOwnership::Idle);
    assert_eq!(overlay.core.position_owner, PositionOwner::Managed);
    assert!(!overlay.rt.pointer_captured());
    assert!(!overlay.rt.core().any_button_down());
    assert_eq!(overlay.rt.held_mods(), Mods::default());
    assert_eq!(overlay.core.options.input, OverlayInput::Regions);
    assert_eq!(overlay.core.pending_input, None);

    // 4. Repeat blur with an uncaptured held button on empty space still releases button and input.
    overlay.core.options.input = OverlayInput::All;
    overlay.dispatch_pointer(InputSource::Native, PointerInput::move_to(180.0, 100.0));
    overlay.dispatch_pointer(InputSource::Native, PointerInput::down(180.0, 100.0, PointerButton::Primary));
    assert!(!overlay.rt.pointer_captured());
    assert!(overlay.rt.core().any_button_down());
    overlay.core.pending_input = Some(OverlayInput::Regions);
    overlay.apply_window_focus(false);
    assert!(!overlay.rt.core().any_button_down());
    assert_eq!(overlay.core.pointer_owner, PointerOwnership::Idle);
    assert_eq!(overlay.core.options.input, OverlayInput::Regions);
    assert_eq!(overlay.core.pending_input, None);

    // 5. Layer-shell Input::Focus(false) runs the same cleanup on focused and repeat-unfocused blurs.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    {
        use crate::platform::layer_shell::Input;

        for (focus_first, next_input) in [(true, OverlayInput::None), (false, OverlayInput::Regions)] {
            overlay.core.options.input = OverlayInput::All;
            if focus_first {
                overlay.surface_input(Input::Focus(true));
            }
            overlay.dispatch_pointer(InputSource::Native, PointerInput::move_to(20.0, 20.0));
            overlay.dispatch_pointer(InputSource::Native, PointerInput::down(20.0, 20.0, PointerButton::Primary));
            overlay.core.control_click = true;
            overlay.core.position_owner = PositionOwner::Dragging;
            overlay.core.pending_input = Some(next_input);
            overlay.surface_input(Input::Focus(false));
            assert!(!overlay.core.control_click);
            assert_eq!(overlay.core.pointer_owner, PointerOwnership::Idle);
            assert_eq!(overlay.core.position_owner, PositionOwner::Managed);
            assert!(!overlay.rt.pointer_captured());
            assert!(!overlay.rt.core().any_button_down());
            assert_eq!(overlay.core.options.input, next_input);
            assert_eq!(overlay.core.pending_input, None);
        }
        assert_eq!(overlay.rt.state.focus, [true, false, true, false]);
    }
}

#[test]
fn begin_window_drag_and_popup_release_clear_pointer_ownership_and_apply_pending_input() {
    use super::super::input::PositionOwner;
    use crate::{PopupItem, PopupMenu};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 120.0)
            .child(el().key("bar").size(200.0, 30.0).hit().window_drag())
            .child(el().key("drag").size(200.0, 90.0).hit().on_drag(|_: &mut (), _: &mut Drag, _| {}))
    }
    let app = AppSpec::new("drag-popup", (200.0, 120.0), || (), view);
    let spec = OverlaySpec::new("drag-popup", app.size, view)
        .options(OverlayOptions { input: OverlayInput::All, ..Default::default() });
    let (mut overlay, _) = Overlay::new(spec, (), &app);
    overlay.core.test_window_backing = true;
    overlay.rt.wall_start = None;
    overlay.presence = Presence::Shown { occluded: false };
    overlay.resume_live();
    overlay.rt.set_viewport(app.size, 1.0);
    overlay.rt.frame(0.0);

    // 1. Immediate window drag clears held button, resets pointer ownership, and applies pending input.
    overlay.rt.core_mut().set_defer_titlebar_drag(false);
    overlay.core.pending_input = Some(OverlayInput::Regions);
    overlay.left_button(true, Some((20.0, 15.0)));
    assert_eq!(overlay.core.test_window_drags, 1);
    assert_eq!(overlay.core.position_owner, PositionOwner::Dragging);
    assert_eq!(overlay.core.pointer_owner, PointerOwnership::Idle);
    assert!(!overlay.rt.pointer_captured());
    assert!(!overlay.rt.core().any_button_down());
    assert_eq!(overlay.core.options.input, OverlayInput::Regions);
    assert_eq!(overlay.core.pending_input, None);

    // 2. Deferred window drag holds capture until threshold, then releases ownership and pending input.
    overlay.rt.core_mut().set_defer_titlebar_drag(true);
    overlay.core.options.input = OverlayInput::All;
    overlay.left_button(true, Some((120.0, 15.0)));
    assert_eq!(overlay.core.test_window_drags, 1);
    assert!(overlay.rt.core().any_button_down());
    let native_primary = PointerOwnership::Captured { owner: InputSource::Native, buttons: button_mask(PointerButton::Primary) };
    assert_eq!(overlay.core.pointer_owner, native_primary);
    overlay.core.pending_input = Some(OverlayInput::None);
    overlay.cursor_moved(140.0, 15.0);
    assert_eq!(overlay.core.test_window_drags, 2);
    assert_eq!(overlay.core.pointer_owner, PointerOwnership::Idle);
    assert!(!overlay.rt.pointer_captured());
    assert!(!overlay.rt.core().any_button_down());
    assert_eq!(overlay.core.options.input, OverlayInput::None);
    assert_eq!(overlay.core.pending_input, None);

    // 3. Opening a popup that releases runtime capture also resets ownership and applies pending input.
    overlay.core.options.input = OverlayInput::All;
    overlay.dispatch_pointer(InputSource::Native, PointerInput::move_to(20.0, 60.0));
    overlay.dispatch_pointer(InputSource::Native, PointerInput::down(20.0, 60.0, PointerButton::Primary));
    assert!(overlay.rt.pointer_captured());
    overlay.core.pending_input = Some(OverlayInput::Regions);
    overlay.apply_input();
    assert_eq!(overlay.core.options.input, OverlayInput::All);
    overlay.rt.update(|_, tx| {
        tx.popup_menu(PopupMenu::new().item(PopupItem::new("a", "A")), (20.0, 60.0), |_: &mut (), _, _| {});
    });
    overlay.core.dirty = false;
    overlay.open_popup();
    assert!(overlay.core.dirty);
    assert!(!overlay.rt.pointer_captured());
    assert!(!overlay.rt.core().any_button_down());
    assert_eq!((overlay.core.pointer_owner, overlay.core.options.input, overlay.core.pending_input), (PointerOwnership::Idle, OverlayInput::Regions, None));

    // 4. Failed drag_window() leaves held capture, ownership, position owner, and pending input untouched.
    overlay.core.test_window_drag_fail = true;
    overlay.core.options.input = OverlayInput::All;
    overlay.core.position_owner = PositionOwner::Managed;
    overlay.core.pending_input = Some(OverlayInput::None);
    overlay.rt.core_mut().set_defer_titlebar_drag(false);
    overlay.rt.frame(1.0);
    overlay.left_button(true, Some((60.0, 15.0)));
    assert_eq!((overlay.core.test_window_drags, overlay.core.position_owner), (2, PositionOwner::Managed));
    assert_eq!(overlay.core.pointer_owner, native_primary);
    assert!(overlay.rt.core().any_button_down());
    assert_eq!((overlay.core.options.input, overlay.core.pending_input), (OverlayInput::All, Some(OverlayInput::None)));
    overlay.left_button(false, Some((60.0, 15.0)));
    assert!(!overlay.rt.core().any_button_down());
    overlay.core.test_window_drag_fail = false;
}

#[test]
fn touch_respects_injected_ownership_flushes_pending_input_on_end_and_hide_clears_non_key_modifiers() {
    use super::super::input::PositionOwner;
    use crate::{KeyModifierState, PhysicalInput};
    use winit::dpi::PhysicalPosition;
    use winit::event::{DeviceId, Touch, TouchPhase};
    use winit::keyboard::ModifiersState;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 120.0)
            .child(el().key("bar").size(200.0, 30.0).hit().window_drag())
            .child(el().key("drag").size(200.0, 90.0).hit().on_drag(|_: &mut (), _: &mut Drag, _| {}))
    }
    let touch = |phase, x, y, id| Touch { device_id: DeviceId::dummy(), phase, location: PhysicalPosition::new(x, y), force: None, id };

    let app = AppSpec::new("touch-hide", (200.0, 120.0), || (), view);
    let spec = OverlaySpec::new("touch-hide", app.size, view)
        .options(OverlayOptions { input: OverlayInput::All, ..Default::default() });
    let (mut overlay, handle) = Overlay::new(spec, (), &app);
    overlay.core.test_window_backing = true;
    overlay.rt.wall_start = None;
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.set_viewport(app.size, 1.0);
    overlay.rt.frame(0.0);

    // 1. Native touch is ignored while injected input owns the pointer (hovering or captured).
    handle.send_pointer(PointerInput::move_to(20.0, 60.0));
    overlay.drain_injected_pointers();
    assert!(overlay.core.pointer_owner.is_injected());
    overlay.touch_event(&touch(TouchPhase::Started, 20.0, 60.0, 1));
    assert!(!overlay.rt.core().touching());
    handle.send_pointer(PointerInput::down(20.0, 60.0, PointerButton::Primary));
    overlay.drain_injected_pointers();
    assert!(overlay.core.pointer_owner.captured_by_injected());
    overlay.touch_event(&touch(TouchPhase::Started, 20.0, 60.0, 2));
    assert!(!overlay.rt.core().touching());
    handle.send_pointer(PointerInput::up(20.0, 60.0, PointerButton::Primary));
    handle.send_pointer(PointerInput::Leave);
    overlay.drain_injected_pointers();
    overlay.rt.frame(0.0);
    assert_eq!(overlay.core.pointer_owner, PointerOwnership::Idle);

    // 2. TouchPhase::Ended and TouchPhase::Cancelled flush deferred OverlayInput updates.
    for (id, end_phase, start_input, next_input) in [
        (3, TouchPhase::Ended, OverlayInput::All, OverlayInput::Regions),
        (4, TouchPhase::Cancelled, OverlayInput::Regions, OverlayInput::None),
    ] {
        overlay.core.options.input = start_input;
        overlay.touch_event(&touch(TouchPhase::Started, 20.0, 60.0, id));
        assert!(overlay.rt.core().touching() && overlay.rt.pointer_captured());
        assert!(matches!(overlay.core.pointer_owner, PointerOwnership::Captured { owner: InputSource::Native, .. }));
        // Mid-contact injected move cannot steal ownership; synthetic Primary Up cannot drop touch bit.
        handle.send_pointer(PointerInput::move_to(100.0, 60.0));
        overlay.drain_injected_pointers();
        assert!(!overlay.core.pointer_owner.is_injected());
        assert!(!step_vec(&mut overlay.core.pointer_owner, OwnershipEvent::Up { source: InputSource::Native, button: PointerButton::Primary }).is_empty());
        assert!(matches!(overlay.core.pointer_owner, PointerOwnership::Captured { owner: InputSource::Native, .. }));
        overlay.core.pending_input = Some(next_input);
        overlay.apply_input();
        assert_eq!(overlay.core.options.input, start_input);
        overlay.touch_event(&touch(end_phase, 20.0, 60.0, id));
        assert!(!overlay.rt.core().touching() && !overlay.rt.pointer_captured());
        assert_eq!((overlay.core.pointer_owner, overlay.core.options.input, overlay.core.pending_input), (PointerOwnership::Idle, next_input, None));
    }

    // 2b. Multi-touch keeps native ownership until the last finger lifts; stranded Cancelled still clears touch.
    overlay.core.options.input = OverlayInput::All;
    overlay.touch_event(&touch(TouchPhase::Started, 20.0, 60.0, 10));
    overlay.touch_event(&touch(TouchPhase::Started, 30.0, 60.0, 11));
    overlay.touch_event(&touch(TouchPhase::Ended, 30.0, 60.0, 11));
    assert!(overlay.rt.core().touching());
    handle.send_pointer(PointerInput::move_to(100.0, 60.0));
    overlay.drain_injected_pointers();
    assert!(!overlay.core.pointer_owner.is_injected());
    overlay.touch_event(&touch(TouchPhase::Ended, 20.0, 60.0, 10));
    assert!(!overlay.rt.core().touching() && overlay.core.pointer_owner == PointerOwnership::Idle);
    overlay.touch_event(&touch(TouchPhase::Started, 20.0, 60.0, 12));
    overlay.core.pointer_owner = PointerOwnership::Hovering(InputSource::Injected);
    overlay.touch_event(&touch(TouchPhase::Cancelled, 20.0, 60.0, 12));
    assert!(!overlay.rt.core().touching() && overlay.core.pointer_owner == PointerOwnership::Hovering(InputSource::Injected));
    overlay.core.pointer_owner = PointerOwnership::Idle;

    // 3. Touch drag past slop starting a native window drag cancels the touch contact and capture.
    overlay.core.options.input = OverlayInput::All;
    overlay.core.pending_input = Some(OverlayInput::Regions);
    overlay.touch_event(&touch(TouchPhase::Started, 20.0, 15.0, 5));
    assert_eq!(overlay.core.test_window_drags, 0);
    assert!(overlay.rt.core().touching());
    overlay.touch_event(&touch(TouchPhase::Moved, 40.0, 15.0, 5));
    assert_eq!(overlay.core.test_window_drags, 1);
    assert_eq!(overlay.core.position_owner, PositionOwner::Dragging);
    assert!(!overlay.rt.core().touching());
    assert!(!overlay.rt.pointer_captured());
    assert!(!overlay.rt.core().any_button_down());
    assert_eq!(overlay.core.pointer_owner, PointerOwnership::Idle);
    assert_eq!(overlay.core.options.input, OverlayInput::Regions);
    assert_eq!(overlay.core.pending_input, None);
    overlay.touch_event(&touch(TouchPhase::Ended, 40.0, 15.0, 5));
    assert_eq!(overlay.core.position_owner, PositionOwner::Managed);
    // Failed touch window drag keeps the touch contact, ownership, and pending input intact until lift.
    overlay.rt.frame(1.0);
    overlay.core.test_window_drag_fail = true;
    overlay.core.pending_input = Some(OverlayInput::None);
    overlay.touch_event(&touch(TouchPhase::Started, 80.0, 15.0, 6));
    overlay.touch_event(&touch(TouchPhase::Moved, 100.0, 15.0, 6));
    assert!(overlay.core.test_window_drags == 1 && overlay.rt.core().touching() && overlay.core.pending_input == Some(OverlayInput::None));
    overlay.touch_event(&touch(TouchPhase::Ended, 100.0, 15.0, 6));
    assert!(!overlay.rt.core().touching() && overlay.core.pointer_owner == PointerOwnership::Idle && overlay.core.pending_input.is_none());
    overlay.core.test_window_drag_fail = false;
    // 3b. Uncaptured touch under mid-contact OverlayInput::None drops Started/Moved and finishes Ended/Cancelled.
    for (id, x, end) in [(13, 150.0, TouchPhase::Ended), (14, 180.0, TouchPhase::Cancelled)] {
        overlay.core.options.input = OverlayInput::All; overlay.touch_event(&touch(TouchPhase::Started, x, 15.0, id)); overlay.core.pending_input = Some(OverlayInput::None); overlay.apply_input(); overlay.core.dirty = false;
        overlay.touch_event(&touch(TouchPhase::Started, 20.0, 60.0, id + 10)); overlay.touch_event(&touch(TouchPhase::Moved, x - 20.0, 15.0, id));
        assert!(!overlay.core.dirty && overlay.rt.core().touching() && !overlay.rt.pointer_captured() && overlay.core.options.input == OverlayInput::None && !OverlayCore::accepts_touch(end, false, false));
        overlay.core.pending_input = Some(OverlayInput::Regions); overlay.touch_event(&touch(end, x, 15.0, id)); assert!(!overlay.rt.core().touching() && !overlay.rt.core().any_button_down() && overlay.core.pointer_owner == PointerOwnership::Idle && overlay.core.options.input == OverlayInput::Regions && overlay.core.pending_input.is_none()); }

    // 4. Hiding a KeyPolicy::None overlay clears held and extended modifiers across repeated hides.
    fn empty_view(_: &(), _: &mut Cx<()>) -> El { el().size(100.0, 40.0) }
    let empty_app = AppSpec::new("non-key-hide", (100.0, 40.0), || (), empty_view);
    let non_key_spec = OverlaySpec::new("non-key-hide", empty_app.size, empty_view)
        .options(OverlayOptions { keys: KeyPolicy::None, ..Default::default() });
    let (mut non_key, _) = Overlay::new(non_key_spec, (), &empty_app);
    non_key.rt.frame(0.0);
    for _ in 0..2 {
        non_key.presence = Presence::Shown { occluded: false };
        non_key.core.mods = ModifiersState::CONTROL | ModifiersState::CAPS_LOCK;
        non_key.rt.core_mut().physical_input(PhysicalInput::Modifiers(Mods { ctrl: true, shift: true, ..Default::default() }));
        non_key.rt.set_key_modifier_state(KeyModifierState::default().with_alt_graph(true).with_hyper(true).with_xkb_meta(true).with_caps_lock(true));
        non_key.hide();
        assert!(non_key.core.mods == ModifiersState::empty());
        assert_eq!(non_key.rt.held_mods(), Mods::default());
        assert_eq!(non_key.rt.key_modifier_state(), KeyModifierState::default());
    }
}
