use std::time::Duration;

use crate::overlay::{Overlay, Presence, frame};
use crate::{
    AppSpec, Key, KeyEvent, KeyPolicy, KeyboardDispatch, Mods, OverlayInput, OverlayOptions,
    OverlaySpec, PointerDispatch, el,
};

fn overlay_gate<S: 'static>(overlay: &Overlay<S>) -> frame::Gate {
    frame::Gate {
        prewarm: false,
        occluded: overlay.presence.occluded(),
        awaiting_frame: false,
        dirty: overlay.dirty || overlay.rt.has_input_waiting(),
        idle: overlay.idle,
        retry: overlay.backoff.deadline(),
        missed_this_turn: overlay.turn_frame.missed(),
        held: overlay.frame_hold.is_holding(),
    }
}

#[test]
fn overlay_immediate_keyboard_hold_gates_turn_arms_wake_deadline_and_releases_on_reply() {
    #[derive(Default)]
    struct State {
        keys: usize,
        reply: bool,
    }

    let app = AppSpec::new("app", (400.0, 200.0), || (), |_, _| el());
    let spec = OverlaySpec::new("ov-kbd-hold", (240.0, 80.0), |_: &State, _| el().size(240.0, 80.0))
        .options(OverlayOptions { keys: KeyPolicy::OnDemand, ..Default::default() })
        .keyboard_dispatch(KeyboardDispatch::Immediate)
        .on_key(|s, ev, tx| {
            if ev.key == Key::Enter {
                s.keys += 1;
                tx.hold_frame(Duration::from_millis(15));
                true
            } else {
                false
            }
        });

    let (mut overlay, _handle) = Overlay::new(spec, State::default(), &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.frame(0.0);
    overlay.idle = true;
    overlay.dirty = false;

    // Immediate key press drains right away and holds the redraw.
    overlay.rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    assert!(overlay.dispatch_immediate_keyboard());
    assert_eq!(overlay.rt.state.keys, 1);
    assert!(overlay.frame_hold.is_holding());
    let due = overlay.wake_deadline().expect("active hold must arm overlay wake_deadline");
    assert_eq!(
        frame::turn(overlay_gate(&overlay), crate::time::now),
        frame::Turn::Rest,
        "about_to_wait must skip drawing while frame hold is active"
    );

    // A quiet update_if returning false must not release the hold prematurely.
    overlay.apply_wake(false, vec![Box::new(|_: &mut State, _| false)]);
    assert!(overlay.frame_hold.is_holding());
    assert_eq!(overlay.wake_deadline(), Some(due));

    // A non-quiet update releases the hold immediately so the next turn draws once with the reply.
    overlay.apply_wake(false, vec![Box::new(|s: &mut State, _| {
        s.reply = true;
        true
    })]);
    assert!(overlay.rt.state.reply);
    assert!(!overlay.frame_hold.is_holding());
    assert_eq!(
        frame::turn(overlay_gate(&overlay), crate::time::now),
        frame::Turn::Draw,
        "non-quiet reply must release hold for immediate draw"
    );

    // Re-arm and verify a plain wake() also releases immediately.
    overlay.idle = true;
    overlay.dirty = false;
    overlay.rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    assert!(overlay.dispatch_immediate_keyboard());
    assert!(overlay.frame_hold.is_holding());
    overlay.apply_wake(true, Vec::new());
    assert!(!overlay.frame_hold.is_holding());
    assert_eq!(frame::turn(overlay_gate(&overlay), crate::time::now), frame::Turn::Draw);
}

#[test]
fn overlay_immediate_pointer_hold_expires_on_wake_due() {
    #[derive(Default)]
    struct State {
        downs: usize,
    }

    let app = AppSpec::new("app", (400.0, 200.0), || (), |_, _| el());
    let spec = OverlaySpec::new("ov-ptr-hold", (200.0, 80.0), |_: &State, _| {
        el().key("btn")
            .size(200.0, 80.0)
            .on_any_press(|s: &mut State, _, _, tx| {
                s.downs += 1;
                tx.hold_frame(Duration::from_millis(10));
            })
    })
    .options(OverlayOptions { input: OverlayInput::All, ..Default::default() })
    .pointer_dispatch(PointerDispatch::Immediate);

    let (mut overlay, _handle) = Overlay::new(spec, State::default(), &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.frame(0.0);
    overlay.idle = true;
    overlay.dirty = false;

    overlay.left_button(true, Some((20.0, 20.0)));
    assert!(overlay.dispatch_immediate_pointer());
    assert_eq!(overlay.rt.state.downs, 1);
    assert!(overlay.frame_hold.is_holding());
    let until = overlay.frame_hold.deadline().expect("hold deadline armed");
    assert_eq!(overlay.wake_deadline(), Some(until));
    assert_eq!(frame::turn(overlay_gate(&overlay), || until - Duration::from_millis(1)), frame::Turn::Rest);

    // Before expiry: still held.
    overlay.wake_due(until - Duration::from_millis(1));
    assert!(overlay.frame_hold.is_holding());

    // At expiry: hold releases and gate switches to Turn::Draw.
    overlay.wake_due(until);
    assert!(!overlay.frame_hold.is_holding());
    assert!(overlay.dirty);
    assert_eq!(frame::turn(overlay_gate(&overlay), || until), frame::Turn::Draw);
}

#[test]
fn overlay_update_hold_releases_on_hover_change_or_hide_and_ignores_noop_move() {
    #[derive(Default)]
    struct State {
        hovered: bool,
    }

    let app = AppSpec::new("app", (400.0, 200.0), || (), |_, _| el());
    let spec = OverlaySpec::new("ov-upd-hold", (200.0, 80.0), |_: &State, _| {
        crate::row().size(200.0, 80.0).child(
            el().key("btn")
                .size(100.0, 80.0)
                .on_hover_change(|s: &mut State, h, _| s.hovered = h),
        )
    })
    .options(OverlayOptions { input: OverlayInput::All, ..Default::default() });

    let (mut overlay, _handle) = Overlay::new(spec, State::default(), &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.frame(0.0);
    // Establish initial cursor position outside the hover target and settle.
    overlay.cursor_moved(150.0, 20.0);
    overlay.rt.frame(0.0);
    overlay.idle = true;
    overlay.dirty = false;

    // Update on an idle overlay arms the hold.
    overlay.apply_wake(false, vec![Box::new(|_: &mut State, tx| {
        tx.hold_frame(Duration::from_millis(12));
        true
    })]);
    assert!(overlay.frame_hold.is_holding());
    assert!(overlay.wake_deadline().is_some());

    // Small pointer jitter outside any hover target (no-op move) preserves the hold.
    overlay.cursor_moved(151.0, 20.0);
    assert!(overlay.frame_hold.is_holding());

    // Pointer move entering the hover target releases the hold immediately.
    overlay.cursor_moved(20.0, 20.0);
    assert!(!overlay.frame_hold.is_holding());
    assert_eq!(frame::turn(overlay_gate(&overlay), crate::time::now), frame::Turn::Draw);

    // Re-arm and verify hide() clears the hold and leaves no dangling deadline.
    overlay.idle = true;
    overlay.dirty = false;
    overlay.apply_wake(false, vec![Box::new(|_: &mut State, tx| {
        tx.hold_frame(Duration::from_millis(12));
        true
    })]);
    assert!(overlay.frame_hold.is_holding());
    overlay.hide();
    assert!(!overlay.frame_hold.is_holding());
    assert_eq!(overlay.wake_deadline(), None);
}

#[test]
fn overlay_zero_duration_active_animation_and_batched_draw_never_hold() {
    #[derive(Default)]
    struct State {
        hold: Duration,
    }

    let app = AppSpec::new("app", (400.0, 200.0), || (), |_, _| el());
    let spec = OverlaySpec::new("ov-no-hold", (200.0, 80.0), |_: &State, _| el().size(200.0, 80.0))
        .options(OverlayOptions { keys: KeyPolicy::OnDemand, ..Default::default() })
        .keyboard_dispatch(KeyboardDispatch::Immediate)
        .on_key(|s, ev, tx| {
            if ev.key == Key::Tab {
                tx.hold_frame(s.hold);
                true
            } else {
                false
            }
        });

    let (mut overlay, _handle) = Overlay::new(spec, State::default(), &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.frame(0.0);

    // 1. Duration::ZERO does not hold.
    overlay.idle = true;
    overlay.dirty = false;
    overlay.rt.state.hold = Duration::ZERO;
    overlay.rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    assert!(overlay.dispatch_immediate_keyboard());
    assert!(!overlay.frame_hold.is_holding());
    assert_eq!(frame::turn(overlay_gate(&overlay), crate::time::now), frame::Turn::Draw);

    // 2. Active animation (non-idle) does not hold.
    overlay.idle = false;
    overlay.dirty = false;
    overlay.rt.state.hold = Duration::from_millis(20);
    overlay.rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    assert!(overlay.dispatch_immediate_keyboard());
    assert!(!overlay.frame_hold.is_holding());
    assert_eq!(frame::turn(overlay_gate(&overlay), crate::time::now), frame::Turn::Draw);
}
