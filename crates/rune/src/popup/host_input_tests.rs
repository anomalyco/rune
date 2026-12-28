//! Phase 1c interactive `PopupHost` input routing, callback bridge, bounded retry backoff,
//! same-batch fractional-scale ordering, and reposition rollback unit tests.

use std::cell::Cell;

use crate::input::host_events::{CompactOptF32, WheelInput};
use crate::platform::layer_shell_machine::pointer::{self as ls_pointer, Axis, AxisSource};
use crate::{
    Color, Cx, El, GesturePhase, Key, KeyEvent, KeyModifierState, Mods, PhysicalKeyCode,
    PointerButton, ScrollSpec, col, el, oklch, text,
};

use super::super::{
    FrameRetryState, INITIAL_FRAME_RETRY_SECS, MAX_ACTIONS_PER_HOST, MAX_FRAME_RETRY_ATTEMPTS,
    MAX_FRAME_RETRY_SECS, PopupAction, PopupActionSender, PopupContext, PriorCommitOrigin,
    PriorReposition,
};
use crate::popup::host::BackendKeyEvent;
use super::*;

fn key_ev(
    id: PopupId,
    serial: u32,
    physical: Option<PhysicalKeyCode>,
    key: Key,
    mods: Mods,
    pressed: bool,
    repeat: bool,
) -> BackendEvent {
    BackendEvent::KeyboardKey(Box::new(BackendKeyEvent {
        id,
        seat: 1,
        serial,
        physical,
        logical: Some(KeyEvent { key, mods }),
        text: None,
        consumed_mods: Mods::default(),
        logical_modifier: None,
        mods,
        modifier_state: KeyModifierState::default(),
        pressed,
        repeat,
    }))
}

fn key_down(id: PopupId, serial: u32, physical: PhysicalKeyCode, key: Key) -> BackendEvent {
    key_ev(id, serial, Some(physical), key, Mods::default(), true, false)
}

fn push_ev(shared: &Rc<RefCell<MockShared>>, ev: BackendEvent) {
    shared.borrow_mut().pending_events.push_back(ev);
}

fn push_click(
    shared: &Rc<RefCell<MockShared>>,
    id: PopupId,
    button: PointerButton,
    serial: u32,
    x: f32,
    y: f32,
) {
    let mut s = shared.borrow_mut();
    s.pending_events.push_back(BackendEvent::PointerButton {
        id,
        seat: 1,
        serial,
        button,
        pressed: true,
        x,
        y,
    });
    s.pending_events.push_back(BackendEvent::PointerButton {
        id,
        seat: 1,
        serial: serial + 1,
        button,
        pressed: false,
        x,
        y,
    });
}

#[test]
fn pointer_hover_and_buttons_route_in_logical_coords_at_fractional_125x_scale() {
    let (mut host, shared) = host_with_mock();
    assert!(
        !host.content_has_action_queue(),
        "idle host allocates no action queue"
    );
    assert!(host.drain_actions().is_empty());

    let hover_log: Rc<RefCell<Vec<(&'static str, bool)>>> = Rc::default();
    let h_a = Rc::clone(&hover_log);
    let h_b = Rc::clone(&hover_log);
    let secondary_hits = Rc::new(Cell::new(0u32));
    let sec_cb = Rc::clone(&secondary_hits);
    let middle_hits = Rc::new(Cell::new(0u32));
    let mid_cb = Rc::clone(&middle_hits);

    let popup = host
        .open_interactive(&PopupSpec::new(sample_placement()), move |ctx| {
            let sender = ctx.sender();
            let ha = Rc::clone(&h_a);
            let hb = Rc::clone(&h_b);
            let sc = Rc::clone(&sec_cb);
            let mc = Rc::clone(&mid_cb);
            col()
                .size(ctx.rect().width(), ctx.rect().height())
                .child(
                    el().key("row-a")
                        .size(180.0, 40.0)
                        .fill(oklch(0.24, 0.02, 255.0))
                        .hover_fill(oklch(0.38, 0.06, 255.0))
                        .on_hover_change(move |_: &mut PopupContext, over, _| {
                            ha.borrow_mut().push(("a", over));
                        })
                        .on_press(sender.on_press("copy"))
                        .on_secondary_press(move |_: &mut PopupContext, _, _| {
                            sc.set(sc.get() + 1);
                        })
                        .on_middle_press(move |_: &mut PopupContext| {
                            mc.set(mc.get() + 1);
                        }),
                )
                .child(
                    el().key("row-b")
                        .size(180.0, 40.0)
                        .fill(oklch(0.24, 0.02, 255.0))
                        .hover_fill(oklch(0.38, 0.06, 150.0))
                        .on_hover_change(move |_: &mut PopupContext, over, _| {
                            hb.borrow_mut().push(("b", over));
                        })
                        .on_press(sender.on_press_with_dismiss("export", "png")),
                )
        })
        .into_handle()
        .expect("open_interactive");

    // Initial configure paired with 1.25x fractional scale -> 180x120 logical = 225x150 buffer.
    push_ev(
        &shared,
        BackendEvent::Configured {
            id: popup.id(),
            serial: 1,
            rect: PopupAnchorRect::new(0.0, 0.0, 180.0, 120.0),
        },
    );
    push_ev(
        &shared,
        BackendEvent::PreferredFractionalScale {
            id: popup.id(),
            scale_factor: 1.25,
        },
    );
    let _ = host.poll_events();
    assert_eq!(shared.borrow().last_env_scale, Some(1.25));
    assert_eq!(
        shared.borrow().last_first_rect.map(|r| (r[2], r[3])),
        Some((225.0, 50.0)),
        "first 180x40 logical row rasterizes to 225x50 physical pixels at 1.25x"
    );

    // Move in logical coordinates (row-a is y in [0, 40), row-b is y in [40, 80)).
    // Note: if logical y=60 were wrongly divided by 1.25 -> 48 or multiplied -> 75, check edges:
    // y=36 hits row-a ONLY in logical coords (36 * 1.25 = 45 would wrongly hit row-b!).
    shared.borrow_mut().ops.clear();
    push_ev(
        &shared,
        BackendEvent::PointerEnter {
            id: popup.id(),
            x: 50.0,
            y: 36.0,
        },
    );
    let _ = host.poll_events();
    assert_eq!(hover_log.borrow().as_slice(), &[("a", true)]);
    assert_eq!(host.content_pointer(popup.id()), Some((50.0, 36.0)));

    // Primary, secondary, and middle button clicks at logical (50, 36) hit row-a.
    push_click(&shared, popup.id(), PointerButton::Primary, 10, 50.0, 36.0);
    push_click(
        &shared,
        popup.id(),
        PointerButton::Secondary,
        12,
        50.0,
        36.0,
    );
    push_click(&shared, popup.id(), PointerButton::Middle, 14, 50.0, 36.0);
    let _ = host.poll_events();
    assert_eq!(
        host.drain_actions(),
        vec![PopupAction::new(popup.id(), "copy")]
    );
    assert_eq!(secondary_hits.get(), 1);
    assert_eq!(middle_hits.get(), 1);

    // Move to empty background below both rows, then idle poll triggers zero extra repaints.
    push_ev(
        &shared,
        BackendEvent::PointerMotion {
            id: popup.id(),
            x: 50.0,
            y: 100.0,
        },
    );
    let _ = host.poll_events();
    assert_eq!(hover_log.borrow().last(), Some(&("a", false)));
    shared.borrow_mut().ops.clear();
    assert!(host.poll_events().is_empty());
    assert!(
        shared.borrow().ops.is_empty(),
        "clean idle poll must emit zero GPU presents"
    );

    // Moving to row-b (y=44: 44 / 1.25 = 35.2 would wrongly hit row-a!) and leaving clears hover.
    push_ev(
        &shared,
        BackendEvent::PointerMotion {
            id: popup.id(),
            x: 40.0,
            y: 44.0,
        },
    );
    push_ev(&shared, BackendEvent::PointerLeave { id: popup.id() });
    let _ = host.poll_events();
    assert_eq!(
        &hover_log.borrow()[hover_log.borrow().len() - 2..],
        &[("b", true), ("b", false)]
    );

    // Clicking row-b emits payload action AND dismisses programmatically (`on_press_with_dismiss`).
    push_click(&shared, popup.id(), PointerButton::Primary, 20, 40.0, 44.0);
    let notes = host.poll_events();
    assert_eq!(
        host.drain_actions(),
        vec![PopupAction::with_payload(popup.id(), "export", "png")]
    );
    assert!(notes.contains(&PopupNotification::Dismissed {
        id: popup.id(),
        reason: PopupDismissReason::Programmatic,
    }));
    assert!(!host.has_live_popups());
}

#[test]
fn scroll_wheel_discrete_and_continuous_scrolls_popup_list_without_idle_loop() {
    let (mut host, shared, clock) = host_with_mock_and_clock();
    let popup = host
        .open_with(&PopupSpec::new(sample_placement()), |rect, _| {
            let mut list = col().w_full();
            for i in 0..20 {
                list = list.child(el().key(format!("item-{i}")).size(rect.width(), 24.0));
            }
            col()
                .key("menu-scroll")
                .size(rect.width(), rect.height())
                .scroll(ScrollSpec::default())
                .child(list)
        })
        .into_handle()
        .expect("open_with");
    map_popup(
        &mut host,
        &shared,
        popup.id(),
        PopupAnchorRect::new(0.0, 0.0, 180.0, 120.0),
        1,
    );
    assert_eq!(
        host.content_scroll_offset_f64(popup.id(), "menu-scroll"),
        Some((0.0, 0.0))
    );

    // Discrete `axis_value120` scroll through `layer_shell_machine::pointer`.
    let mut axis = ls_pointer::State::default();
    let _ = ls_pointer::step(&mut axis, ls_pointer::Event::AxisSource(AxisSource::Wheel));
    let _ = ls_pointer::step(
        &mut axis,
        ls_pointer::Event::AxisValue120 {
            axis: Axis::Vertical,
            value120: 120,
        },
    );
    let ls_pointer::Effect::Wheel(discrete_wheel) = ls_pointer::step(
        &mut axis,
        ls_pointer::Event::Frame {
            mods: Mods::default(),
            framed: true,
        },
    )
    .into_iter()
    .next()
    .expect("wheel effect");

    push_ev(
        &shared,
        BackendEvent::PointerEnter {
            id: popup.id(),
            x: 60.0,
            y: 60.0,
        },
    );
    push_ev(
        &shared,
        BackendEvent::PointerWheel {
            id: popup.id(),
            x: 60.0,
            y: 60.0,
            wheel: discrete_wheel,
        },
    );
    let _ = host.poll_events();
    for _ in 0..30 {
        if host.next_motion_delay().is_none() { break; }
        clock.set(clock.get() + std::time::Duration::from_millis(16));
        let _ = host.poll_events();
    }
    let after_discrete = host
        .content_scroll_offset_f64(popup.id(), "menu-scroll")
        .expect("scroll offset")
        .1;
    assert!(
        after_discrete > 0.0 && host.next_motion_delay().is_none(),
        "discrete wheel scroll down must glide and settle idle, got {after_discrete}"
    );

    // Continuous touchpad wheel delta advances further in the same viewport.
    let continuous = WheelInput {
        dx: 0.0,
        dy: -36.0,
        ticks: CompactOptF32::NONE, ticks_x: CompactOptF32::NONE,
        unrouted_dy: None,
        page: false,
        mods: Mods::default(),
        phase: GesturePhase::Moved,
        cancelled: false,
        precise: true,
        notch: false,
        pinch: false, source: crate::input::host_events::WheelSourceKind::Unknown,
    };
    push_ev(
        &shared,
        BackendEvent::PointerWheel {
            id: popup.id(),
            x: 60.0,
            y: 60.0,
            wheel: continuous,
        },
    );
    let _ = host.poll_events();
    let after_cont = host
        .content_scroll_offset_f64(popup.id(), "menu-scroll")
        .expect("scroll offset")
        .1;
    assert!(
        after_cont > after_discrete,
        "continuous wheel scroll must advance past {after_discrete}, got {after_cont}"
    );
}

struct MenuState {
    selected: usize,
    swallow_escape: bool,
    sender: PopupActionSender,
}

fn menu_view(s: &MenuState, _: &mut Cx<MenuState>) -> El {
    const LABELS: [&str; 3] = ["cut", "copy", "paste"];
    let mut root = col()
        .key("menu-root")
        .size(180.0, 120.0)
        .focusable(true)
        .autofocus()
        .on_key(|st: &mut MenuState, ev, tx| match &ev.key {
            Key::Down => {
                st.selected = (st.selected + 1) % LABELS.len();
                true
            }
            Key::Up => {
                st.selected = (st.selected + LABELS.len() - 1) % LABELS.len();
                true
            }
            Key::Enter => {
                st.sender.emit_and_dismiss(LABELS[st.selected], tx);
                true
            }
            Key::Text(t) if t == " " => {
                st.sender.emit_with("space", LABELS[st.selected]);
                true
            }
            Key::Escape if st.swallow_escape => {
                st.swallow_escape = false;
                st.sender.emit("escape-cleared-filter");
                true
            }
            _ => false,
        });
    for (idx, label) in LABELS.iter().enumerate() {
        let active = idx == s.selected;
        root = root.child(
            el().key(*label)
                .size(180.0, 32.0)
                .fill(if active {
                    oklch(0.42, 0.08, 255.0)
                } else {
                    oklch(0.24, 0.02, 255.0)
                })
                .child(text(*label)),
        );
    }
    root
}

#[test]
fn stateful_keyboard_navigation_escape_consumption_and_checked_update() {
    let (mut host, shared) = host_with_mock();
    let popup = host
        .open_stateful(
            &PopupSpec::new(sample_placement()),
            |sender| MenuState {
                selected: 0,
                swallow_escape: true,
                sender,
            },
            menu_view,
        )
        .into_handle()
        .expect("open_stateful");
    map_popup(
        &mut host,
        &shared,
        popup.id(),
        PopupAnchorRect::new(0.0, 0.0, 180.0, 120.0),
        1,
    );

    // Checked downcast with the wrong state type returns false and NEVER panics.
    assert!(!host.update_popup_state::<u32>(popup.id(), |_| {}));
    assert!(host.update_popup_state::<MenuState>(popup.id(), |s| s.selected = 1));

    // Focus popup surface, then send ArrowDown (1 -> 2), Space, and consumed Escape.
    {
        let mut s = shared.borrow_mut();
        s.pending_events.push_back(BackendEvent::KeyboardFocus {
            id: popup.id(),
            focused: true,
        });
        s.pending_events.push_back(key_down(
            popup.id(),
            101,
            PhysicalKeyCode::ArrowDown,
            Key::Down,
        ));
        s.pending_events.push_back(key_down(
            popup.id(),
            102,
            PhysicalKeyCode::Space,
            Key::Text(" ".into()),
        ));
        s.pending_events.push_back(key_down(
            popup.id(),
            103,
            PhysicalKeyCode::Escape,
            Key::Escape,
        ));
    }
    let notes = host.poll_events();
    assert!(host.content_window_focused(popup.id()));
    assert!(host.content_has_focus(popup.id()));
    assert!(
        host.has_live_popups(),
        "consumed Escape inside popup handler must NOT dismiss popup"
    );
    assert!(
        !notes
            .iter()
            .any(|n| matches!(n, PopupNotification::Dismissed { .. }))
    );
    assert_eq!(
        host.drain_actions(),
        vec![
            PopupAction::with_payload(popup.id(), "space", "paste"),
            PopupAction::new(popup.id(), "escape-cleared-filter"),
        ]
    );
    // Keyboard press recorded a fresh serial for keyboard-triggered nested submenus.
    assert_eq!(host.latest_serial().map(PopupSerial::serial), Some(103));

    // Second Escape is unconsumed -> Unhandled::Close dismisses with PopupDismissReason::Escape.
    push_ev(
        &shared,
        key_down(popup.id(), 104, PhysicalKeyCode::Escape, Key::Escape),
    );
    let notes = host.poll_events();
    assert!(notes.contains(&PopupNotification::Dismissed {
        id: popup.id(),
        reason: PopupDismissReason::Escape,
    }));
    assert!(!host.has_live_popups());

    // Enter activates selected row and dismisses cleanly; bounded action queue caps cleanly.
    let p2 = host
        .open_stateful(
            &PopupSpec::new(sample_placement()),
            |sender| MenuState {
                selected: 0,
                swallow_escape: false,
                sender,
            },
            menu_view,
        )
        .into_handle()
        .expect("p2");
    map_popup(
        &mut host,
        &shared,
        p2.id(),
        PopupAnchorRect::new(0.0, 0.0, 180.0, 120.0),
        2,
    );
    let sender = host.action_sender(p2.id()).expect("sender");
    for i in 0..(MAX_ACTIONS_PER_HOST + 10) {
        sender.emit(format!("a-{i}"));
    }
    assert!(host.has_pending_actions());
    let drained = host.drain_actions();
    assert_eq!(drained.len(), MAX_ACTIONS_PER_HOST);
    assert_eq!(drained.first().map(PopupAction::id), Some("a-10"));

    push_ev(
        &shared,
        key_down(p2.id(), 200, PhysicalKeyCode::ArrowDown, Key::Down),
    );
    push_ev(
        &shared,
        key_down(p2.id(), 201, PhysicalKeyCode::Enter, Key::Enter),
    );
    let notes = host.poll_events();
    assert_eq!(
        host.drain_actions(),
        vec![PopupAction::new(p2.id(), "copy")]
    );
    assert!(notes.contains(&PopupNotification::Dismissed {
        id: p2.id(),
        reason: PopupDismissReason::Programmatic,
    }));
}

#[test]
fn nested_submenu_hover_parent_row_click_and_outside_click_unwind_topmost_first() {
    let (mut host, shared) = host_with_mock();
    let s1 = host.record_input_serial(1, 50, PopupInputKind::Pointer);
    let hover_log: Rc<RefCell<Vec<(&'static str, bool)>>> = Rc::default();
    let hp = Rc::clone(&hover_log);
    let hc = Rc::clone(&hover_log);

    let root = host
        .open_interactive(
            &PopupSpec::new(sample_placement())
                .grab(PopupGrabPolicy::RequireGrab)
                .trigger_serial(s1),
            move |ctx| {
                let hp = Rc::clone(&hp);
                el().size(180.0, 80.0)
                    .fill(oklch(0.24, 0.02, 255.0))
                    .on_hover_change(move |_: &mut PopupContext, over, _| {
                        hp.borrow_mut().push(("root", over));
                    })
                    .on_press(ctx.sender().on_press("root-row"))
            },
        )
        .into_handle()
        .expect("root");
    map_popup(
        &mut host,
        &shared,
        root.id(),
        PopupAnchorRect::new(0.0, 0.0, 180.0, 80.0),
        1,
    );

    let s2 = host.record_input_serial(1, 51, PopupInputKind::Pointer);
    let child = host
        .open_interactive(
            &PopupSpec::nested(root.id(), sample_placement())
                .grab(PopupGrabPolicy::RequireGrab)
                .trigger_serial(s2),
            move |ctx| {
                let hc = Rc::clone(&hc);
                el().size(140.0, 60.0)
                    .fill(oklch(0.28, 0.02, 255.0))
                    .on_hover_change(move |_: &mut PopupContext, over, _| {
                        hc.borrow_mut().push(("child", over));
                    })
                    .on_press(ctx.sender().on_press("child-row"))
            },
        )
        .into_handle()
        .expect("child");
    map_popup(
        &mut host,
        &shared,
        child.id(),
        PopupAnchorRect::new(180.0, 0.0, 140.0, 60.0),
        2,
    );

    // Moving pointer from root directly into child clears hover on root first.
    {
        let mut s = shared.borrow_mut();
        s.pending_events.push_back(BackendEvent::PointerEnter {
            id: root.id(),
            x: 20.0,
            y: 20.0,
        });
        s.pending_events.push_back(BackendEvent::PointerEnter {
            id: child.id(),
            x: 20.0,
            y: 20.0,
        });
    }
    let _ = host.poll_events();
    assert_eq!(
        hover_log.borrow().as_slice(),
        &[("root", true), ("root", false), ("child", true)]
    );

    // Clicking a row on child delivers to child without dismissing root or child.
    push_click(&shared, child.id(), PointerButton::Primary, 60, 20.0, 20.0);
    let _ = host.poll_events();
    assert_eq!(
        host.drain_actions(),
        vec![PopupAction::new(child.id(), "child-row")]
    );
    assert_eq!(host.live_ids(), vec![root.id(), child.id()]);

    // Clicking a row on parent `root` while grabbed `child` is open unwinds `child` first
    // (preserving grab-stack order), keeps `root` open, fires `root`'s `.on_press`, and records a
    // fresh grab serial so opening a replacement grabbed sibling submenu succeeds cleanly!
    shared.borrow_mut().destroyed.clear();
    push_click(&shared, root.id(), PointerButton::Primary, 70, 20.0, 20.0);
    let notes = host.poll_events();
    assert_eq!(shared.borrow().destroyed, vec![child.id()]);
    assert_eq!(host.live_ids(), vec![root.id()]);
    assert_eq!(
        host.drain_actions(),
        vec![PopupAction::new(root.id(), "root-row")]
    );
    assert!(notes.contains(&PopupNotification::Dismissed {
        id: child.id(),
        reason: PopupDismissReason::OutsideClick,
    }));

    let sibling = host
        .open(&PopupSpec::nested(root.id(), sample_placement()).grab(PopupGrabPolicy::RequireGrab))
        .into_handle()
        .expect("sibling grabbed submenu after unwinding prior child");
    map_popup(
        &mut host,
        &shared,
        sibling.id(),
        PopupAnchorRect::new(180.0, 20.0, 140.0, 60.0),
        3,
    );

    // Outside click during nested grab dismisses topmost-first (sibling BEFORE root).
    shared.borrow_mut().destroyed.clear();
    push_ev(&shared, BackendEvent::OutsidePointerPress);
    let _ = host.poll_events();
    assert_eq!(shared.borrow().destroyed, vec![sibling.id(), root.id()]);
    assert!(!host.has_live_popups());
}

#[test]
fn retry_deadline_backs_off_for_acquire_miss_and_skips_frame_callback_wait() {
    let (mut host, shared) = host_with_mock();
    assert_eq!(host.next_retry_deadline(1.0), None);
    assert_eq!(host.frame_retry_state(), FrameRetryState::Idle);

    let popup = host
        .open(&PopupSpec::new(sample_placement()))
        .into_handle()
        .expect("open");
    shared.borrow_mut().defer_commit = true;
    shared.borrow_mut().defer_for_frame_cb = true;
    push_ev(
        &shared,
        BackendEvent::Configured {
            id: popup.id(),
            serial: 1,
            rect: PopupAnchorRect::new(0.0, 0.0, 120.0, 80.0),
        },
    );
    let _ = host.poll_events();
    assert!(host.has_pending_frames());
    assert!(!host.has_retryable_frames());
    assert_eq!(
        host.next_retry_deadline(10.0),
        None,
        "wl_surface.frame-gated popup wakes on wl_callback.done and schedules no retry timer"
    );

    // FrameReady fires, then retry hits a transient acquire miss (no frame callback armed).
    shared.borrow_mut().defer_for_frame_cb = false;
    push_ev(&shared, BackendEvent::FrameReady { id: popup.id() });
    let _ = host.poll_events();
    assert!(host.has_pending_frames());
    assert!(host.has_retryable_frames());
    assert_eq!(
        (
            host.next_retry_deadline(f64::NAN),
            host.next_retry_deadline(-1.0)
        ),
        (None, None)
    );

    let mut now = 10.0;
    let first = host.next_retry_deadline(now).expect("attempt 1");
    assert!((first - (now + INITIAL_FRAME_RETRY_SECS)).abs() < 1e-9);
    // Calling again before `due` preserves the exact deadline without pushing it out.
    assert_eq!(host.next_retry_deadline(now + 0.001), Some(first));
    assert_eq!(host.frame_retry_state().attempt(), Some(1));

    let mut last_delay = first - now;
    now = first;
    for attempt in 2..=MAX_FRAME_RETRY_ATTEMPTS {
        let next = host.next_retry_deadline(now).expect("scheduled retry");
        let delay = next - now;
        assert!(delay >= last_delay - 1e-9 && delay <= MAX_FRAME_RETRY_SECS + 1e-9);
        assert_eq!(host.frame_retry_state().attempt(), Some(attempt));
        last_delay = delay;
        now = next;
    }
    // Past max attempts transitions to Exhausted and stops waking.
    assert_eq!(host.next_retry_deadline(now), None);
    assert_eq!(host.frame_retry_state(), FrameRetryState::Exhausted);

    // Successful present resets retry back to Idle.
    shared.borrow_mut().defer_commit = false;
    let _ = host.poll_events();
    assert!(!host.has_pending_frames());
    assert_eq!(host.frame_retry_state(), FrameRetryState::Idle);
    assert_eq!(host.next_retry_deadline(now + 1.0), None);
}

#[test]
fn same_batch_configured_then_fractional_scale_commits_once_at_latest_scale() {
    let (mut host, shared) = host_with_mock();
    let calls = Rc::new(Cell::new(0u32));
    let seen = Rc::new(RefCell::new(Vec::new()));
    let c = Rc::clone(&calls);
    let s_ref = Rc::clone(&seen);

    let popup = host
        .open_with(&PopupSpec::new(sample_placement()), move |rect, scale| {
            c.set(c.get() + 1);
            s_ref.borrow_mut().push(scale);
            el().size(rect.width(), rect.height()).fill(Color::WHITE)
        })
        .into_handle()
        .expect("open_with");

    {
        let mut s = shared.borrow_mut();
        s.pending_events.push_back(BackendEvent::Configured {
            id: popup.id(),
            serial: 1,
            rect: PopupAnchorRect::new(0.0, 0.0, 180.0, 120.0),
        });
        s.pending_events
            .push_back(BackendEvent::PreferredFractionalScale {
                id: popup.id(),
                scale_factor: 1.25,
            });
        s.pending_events
            .push_back(BackendEvent::PreferredFractionalScale {
                id: popup.id(),
                scale_factor: 1.5,
            });
    }
    let _ = host.poll_events();
    assert_eq!(seen.borrow().as_slice(), &[1.5]);
    assert_eq!(calls.get(), 1, "initial layout must run once at 1.5x");
    assert_eq!(shared.borrow().last_env_scale, Some(1.5));
    assert_eq!(
        shared.borrow().last_first_rect.map(|r| (r[2], r[3])),
        Some((270.0, 180.0))
    );
    let commits = shared
        .borrow()
        .ops
        .iter()
        .filter(
            |o| matches!(o, MockOp::CommitConfigured { scale, .. } if (*scale - 1.5).abs() < 1e-5),
        )
        .count();
    let presents = shared
        .borrow()
        .ops
        .iter()
        .filter(|o| matches!(o, MockOp::PresentFrame { .. }))
        .count();
    assert_eq!((commits, presents), (1, 0));
}

#[test]
fn reposition_rejected_preserves_earlier_in_flight_token_across_reactive_and_paired_states() {
    let r1 = PopupAnchorRect::new(0.0, 0.0, 180.0, 120.0);
    let r2 = PopupAnchorRect::new(4.0, 8.0, 180.0, 120.0);
    let p1 = PopupPlacement::at_point(20.0, 30.0, (180.0, 120.0));
    let p2 = PopupPlacement::at_point(60.0, 70.0, (200.0, 100.0));

    // 1. Repositioning(t1) -> RepositionRequested(t2) -> RepositionRejected restores Repositioning(t1).
    let mut st = PopupState::Closed;
    let _ = step(
        &mut st,
        PopupEvent::Open {
            parent: PopupParent::RootWindow,
            requested: sample_placement(),
            scale_factor: 1.0,
            grab_attached: false,
            trigger_serial: None,
            return_focus_on_dismiss: true,
        },
    );
    let _ = step(
        &mut st,
        PopupEvent::Configured {
            rect: r1,
            serial: 1,
            scale_factor: None,
        },
    );
    let _ = step(
        &mut st,
        PopupEvent::FrameCommitted {
            configure_serial: 1,
        },
    );
    let _ = step(
        &mut st,
        PopupEvent::RepositionRequested {
            placement: p1,
            token: 11,
        },
    );
    let _ = step(
        &mut st,
        PopupEvent::RepositionRequested {
            placement: p2,
            token: 12,
        },
    );
    assert!(matches!(
        st,
        PopupState::Repositioning {
            token: 12,
            prior: PriorReposition::InFlight { token: 11, .. },
            ..
        }
    ));
    let _ = step(&mut st, PopupEvent::RepositionRejected);
    assert!(matches!(
        st,
        PopupState::Repositioning {
            token: 11,
            phase: RepositionPhase::AwaitingToken,
            prior: PriorReposition::None,
            ..
        }
    ));

    // 2. Reactive configure arrives while awaiting token 11 -> PendingCommit(RepositionReactive(11)).
    //    Superseding token 13 rejected MUST preserve RepositionReactive(11)!
    let _ = step(
        &mut st,
        PopupEvent::Configured {
            rect: r2,
            serial: 2,
            scale_factor: None,
        },
    );
    let _ = step(
        &mut st,
        PopupEvent::RepositionRequested {
            placement: p2,
            token: 13,
        },
    );
    assert!(matches!(
        st,
        PopupState::PendingCommit {
            origin: CommitOrigin::RepositionSuperseding {
                token: 13,
                prior: PriorCommitOrigin::RepositionReactive { token: 11, .. },
                ..
            },
            ..
        }
    ));
    let _ = step(&mut st, PopupEvent::RepositionRejected);
    assert!(matches!(
        st,
        PopupState::PendingCommit {
            origin: CommitOrigin::RepositionReactive { token: 11, .. },
            ..
        }
    ));

    // 3. Token 11 acked -> RepositionReactiveAcked(11); superseding token 14 rejected preserves it!
    let _ = step(&mut st, PopupEvent::Repositioned { token: 11 });
    let _ = step(
        &mut st,
        PopupEvent::RepositionRequested {
            placement: p2,
            token: 14,
        },
    );
    let _ = step(&mut st, PopupEvent::RepositionRejected);
    assert!(matches!(
        st,
        PopupState::PendingCommit {
            origin: CommitOrigin::RepositionReactiveAcked { token: 11, .. },
            ..
        }
    ));
    // Stray RepositionRejected must not discard already-acknowledged token 11 either.
    let _ = step(&mut st, PopupEvent::RepositionRejected);
    assert!(matches!(
        st,
        PopupState::PendingCommit {
            origin: CommitOrigin::RepositionReactiveAcked { token: 11, .. },
            ..
        }
    ));

    // Committing reactive serial 2 returns to Repositioning(11, TokenAcked), and paired configure
    // completes token 11 with NotifyRepositioned!
    let _ = step(
        &mut st,
        PopupEvent::FrameCommitted {
            configure_serial: 2,
        },
    );
    // Stray RepositionRejected on TokenAcked Repositioning preserves the acked token.
    let _ = step(&mut st, PopupEvent::RepositionRejected);
    assert!(matches!(
        st,
        PopupState::Repositioning {
            token: 11,
            phase: RepositionPhase::TokenAcked,
            ..
        }
    ));
    let r3 = PopupAnchorRect::new(20.0, 30.0, 180.0, 120.0);
    let _ = step(
        &mut st,
        PopupEvent::Configured {
            rect: r3,
            serial: 3,
            scale_factor: None,
        },
    );
    // Rejecting a superseding token 15 during CommitOrigin::Reposition(11) also preserves token 11.
    let _ = step(
        &mut st,
        PopupEvent::RepositionRequested {
            placement: p2,
            token: 15,
        },
    );
    let _ = step(&mut st, PopupEvent::RepositionRejected);
    let effects = step(
        &mut st,
        PopupEvent::FrameCommitted {
            configure_serial: 3,
        },
    );
    assert!(effects.into_iter().any(|e| matches!(
        e,
        PopupEffect::NotifyRepositioned {
            token: 11,
            configure_serial: 3,
            ..
        }
    )));
}
