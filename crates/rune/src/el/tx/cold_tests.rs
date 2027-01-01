//! The cold box: what stays out of `Tx` until a handler asks for it.

use super::*;

/// The most a handler's `Tx` may take up: the hot fields inline, the cold ones a pointer away.
/// 376 bytes on 64-bit macOS (680 with the scroll, flight, growth, blend and drop requests
/// inline, 1728 before the box); the slack covers `Instant` and other platform-sized fields.
const MAX_TX_BYTES: usize = 400;

#[test]
fn default_tx_is_small_and_boxes_nothing() {
    let size = std::mem::size_of::<Tx>();
    assert!(size <= MAX_TX_BYTES, "size_of::<Tx>() = {size}, over {MAX_TX_BYTES}");
    assert_eq!(std::mem::size_of::<Option<Box<TxCold>>>(), std::mem::size_of::<usize>());
    assert!(Tx::default().cold.is_none());
}

#[test]
fn hot_requests_and_reads_box_nothing() {
    let mut tx = Tx::default();
    tx.instant();
    tx.animated();
    tx.settle();
    tx.motion(Spring::new(0.3, 0.0));
    tx.color_motion(Spring::new(0.3, 0.0));
    tx.follow_edge();
    tx.live_only();
    tx.local_only();
    tx.wake_after(std::time::Duration::from_millis(5));
    tx.wake_at(1.0);
    tx.request_poll();
    tx.blur();
    tx.trace_event("ignored");
    tx.trace_channel("ignored", "level", 1.0);
    assert_eq!(tx.frame_id(), 0);
    assert!(!tx.tracing());
    assert!(!tx.text_focused());
    assert!(!tx.frame_work());
    assert!(!tx.scroll_asked());
    assert!(tx.reveals_asked().is_empty() && tx.growth_asked().is_empty() && tx.tail_rooms_asked().is_empty());
    assert_eq!(tx.activation_token(), None);
    assert!(tx.text_selection().is_none());
    assert_eq!(tx.link_rect(), None);
    assert_eq!(tx.input_visual_line("field"), None);
    assert_eq!(tx.input_at_visual_edge("field", true), None);
    assert_eq!(tx.input_at_visual_edge("field", false), None);
    assert_eq!(tx.input_caret("field"), None);
    assert_eq!(tx.press_activation(), None);
    assert!(tx.active_app_drag().is_none());
    assert_eq!(tx.take_cold(|cold| &mut cold.title), None);
    assert!(tx.take_cold(|cold| &mut cold.scroll_to).is_empty());
    assert_eq!(tx.take_cold(|cold| &mut cold.drop_op_set), None);
    assert_eq!(tx.take_cold(|cold| &mut cold.wheel_route), None);
    assert_eq!(tx.take_cold(|cold| &mut cold.wheel_forward_event), None);
    assert_eq!(tx.take_cold(|cold| &mut cold.wheel_forward_curve), None);
    assert!(!tx.take_cold(|cold| &mut cold.wheel_forward_keep_handler));
    tx.clear_commit_asks();
    assert!(tx.cold.is_none(), "hot requests and reads must not box the cold requests");
}

#[test]
fn scoped_input_visual_does_not_box_tx_cold() {
    let tx = Tx::default();
    let snap = std::rc::Rc::new(InputVisualSnapshot {
        path: "root/field".to_owned(),
        key: Some("field".to_owned()),
        source: InputVisualSource::Computed(1, 3),
        caret: 0,
        affinity: Default::default(),
        caret_rect: Some([4.0, 8.0, 1.5, 16.0]),
    });
    {
        let _guard = Tx::scope_input_visual(Some(snap));
        assert_eq!(tx.input_visual_line("field"), Some((1, 3)));
        assert_eq!(tx.input_at_visual_edge("field", true), Some(false));
        assert_eq!(tx.input_at_visual_edge("field", false), Some(false));
        assert_eq!(tx.input_caret("field"), Some([4.0, 8.0, 1.5, 16.0]));
        assert!(tx.cold.is_none(), "input_visual scope must not box TxCold");
    }
    assert_eq!(tx.input_visual_line("field"), None);
    assert!(tx.cold.is_none());
}

#[test]
fn drag_context_stays_inline() {
    let tx = Tx {
        drop_point: Some(Box::new({ let mut _v = PointerEvent::default(); _v.x = 1.0; _v.y = 2.0; _v.w = 3.0; _v.h = 4.0; _v.window_x = 1.0; _v.window_y = 2.0; _v })),
        drag_mods: crate::Mods { shift: true, ..crate::Mods::default() },
        drop_operation: Some(crate::DragOperation::Copy),
        ..Tx::default()
    };
    assert_eq!(tx.drop_point().map(|p| p.x), Some(1.0));
    assert!(tx.drag_mods().shift);
    assert_eq!(tx.drop_operation(), Some(crate::DragOperation::Copy));
    assert!(tx.drag_id().is_none());
    assert!(tx.drag_paths().is_none());
    assert!(tx.cold.is_none(), "reading the drag a handler runs under boxes nothing");
}

#[test]
fn scroll_flight_growth_appearance_and_drop_requests_box() {
    type Ask = fn(&mut Tx);
    let frame_work: [(&str, Ask); 20] = [
        ("read_highlights_after_layout", |tx| tx.read_highlights_after_layout("list", ["m0"], |_: &mut (), _, _| {})),
        ("scroll_to_bottom", |tx| tx.scroll_to_bottom("list")),
        ("scroll_into_view", |tx| tx.scroll_into_view("row")),
        ("scroll_center", |tx| tx.scroll_center("row")),
        ("scroll_center_unless_visible_in", |tx| tx.scroll_center_unless_visible_in("list", "row")),
        ("scroll_center_highlight_in", |tx| tx.scroll_center_highlight_in("list", "row", "mark")),
        ("scroll_center_highlight_unless_visible_in_instant", |tx| tx.scroll_center_highlight_unless_visible_in_instant("list", "row", "mark")),
        ("scroll_to", |tx| tx.scroll_to("list", 0.0, 10.0)),
        ("scroll_to_with_hand", |tx| tx.scroll_to_with_hand("list", 0.0, 10.0, crate::WheelCurve::FAST_START_SPRING)),
        ("scroll_to_glide", |tx| tx.scroll_to_glide("list", 0.0, 10.0, crate::ScrollGlide::new().pre_jump(false))),
        ("scroll_page", |tx| tx.scroll_page("list", 1)),
        ("stop_scroll", |tx| tx.stop_scroll("list")),
        ("fling", |tx| tx.fling("list", [0.0, -900.0])),
        ("release_stick_bottom", |tx| tx.release_stick_bottom("list")),
        ("keep_on_screen", |tx| tx.keep_on_screen("row")),
        ("fly_text", |tx| tx.fly_text("a", "b")),
        ("launch", |tx| tx.launch("a", "b")),
        ("scroll_to_y", |tx| tx.scroll_to_y("list", 4.0)),
        ("scroll_to_bottom_instant", |tx| tx.scroll_to_bottom_instant("list")),
        ("scroll_into_view_in", |tx| tx.scroll_into_view_in("list", "row")),
    ];
    for (name, ask) in frame_work {
        let mut tx = Tx::default();
        ask(&mut tx);
        assert!(tx.cold.is_some(), "{name} boxes");
        assert!(tx.frame_work(), "{name} is frame work");
    }
    let others: [(&str, Ask); 23] = [
        ("drag_repeat_after", |tx| tx.drag_repeat_after(std::time::Duration::from_millis(60))),
        ("defer_hover_enter", |tx| tx.defer_hover_enter(std::time::Duration::from_millis(50))),
        ("forward_wheel_to", |tx| tx.forward_wheel_to("list")),
        ("forward_wheel_with", |tx| {
            tx.forward_wheel_with(
                "list",
                crate::WheelForward::new()
                    .curve(crate::WheelCurve::FastStart)
                    .keep_handler(true),
            );
        }),
        ("release_wheel_owner", |tx| tx.release_wheel_owner()),
        ("drag_repeat_next_frame", |tx| tx.drag_repeat_next_frame()),
        ("recheck_held_drag", |tx| tx.recheck_held_drag("track")),
        ("grow_visible_tail", |tx| tx.grow_visible_tail("rows")),
        ("grow_visible_tail_from", |tx| tx.grow_visible_tail_from("rows", "row", "panel")),
        ("unclipped_flights", |tx| tx.unclipped_flights()),
        ("set_srgb_blend", |tx| tx.set_srgb_blend(false)),
        ("set_animated_images_paused", |tx| tx.set_animated_images_paused(true)),
        ("set_font_smoothing", |tx| tx.set_font_smoothing(crate::text::FontSmoothing::default())),
        ("set_text_tuning", |tx| tx.set_text_tuning(crate::text::TextTuning::new().gamma(1.2, 0.7))),
        ("set_wheel_glide", |tx| tx.set_wheel_glide(false)),
        ("set_wheel_curve", |tx| tx.set_wheel_curve(crate::WheelCurve::FastStart)),
        ("set_trackpad_momentum", |tx| tx.set_trackpad_momentum(false)),
        ("set_trackpad_scroll_multiplier", |tx| tx.set_trackpad_scroll_multiplier(2.0)),
        ("set_drop_operation", |tx| tx.set_drop_operation(None)),
        ("set_drop_description", |tx| tx.set_drop_description(None)),
        ("wake_at_key", |tx| tx.wake_at_key(WakeKey::new(1), 5.0)),
        ("wake_after_key", |tx| tx.wake_after_key(WakeKey::new(1), std::time::Duration::from_secs(1))),
        ("cancel_wake", |tx| tx.cancel_wake(WakeKey::new(1))),
    ];
    for (name, ask) in others {
        let mut tx = Tx::default();
        ask(&mut tx);
        assert!(tx.cold.is_some(), "{name} boxes");
        assert!(!tx.frame_work(), "{name} alone is no frame work");
    }
    let mut tx = Tx::default();
    tx.grow_visible_tail_from("rows", "row", "panel");
    tx.unclipped_flights();
    tx.clear_commit_asks();
    assert!(tx.growth_asked().is_empty() && tx.tail_rooms_asked().is_empty());
    assert!(!tx.cold().is_some_and(|cold| cold.unclipped_flights));
}

#[test]
fn a_cold_request_boxes_once_and_takes_back() {
    let mut tx = Tx::default();
    tx.set_title("one");
    tx.send_key(crate::KeyEvent { key: crate::Key::Tab, mods: crate::Mods::default() });
    let cold = tx.cold().expect("a cold request boxes");
    assert_eq!(cold.title.as_deref(), Some("one"));
    assert_eq!(cold.keys.len(), 1);
    assert_eq!(tx.take_cold(|cold| &mut cold.title).as_deref(), Some("one"));
    assert_eq!(tx.take_cold(|cold| &mut cold.title), None, "taken once");
    assert!(!tx.frame_work());
}

#[test]
fn return_focus_keeps_a_focus_already_asked() {
    let mut tx = Tx::default();
    tx.return_focus("trigger", false);
    assert!(tx.cold.is_some());
    tx.focus("picked", true);
    tx.return_focus("trigger", false);
    assert_eq!(tx.cold().and_then(|cold| cold.focus_to.clone()), Some((None, "picked".into(), true, FocusAsk::Focus)));
}

#[test]
fn return_focus_respects_explicit_blur() {
    let mut tx = Tx::default();
    assert!(!tx.keyboard_focus_only());
    tx.blur();
    tx.return_focus("trigger", false);
    assert!(tx.cold().and_then(|cold| cold.focus_to.as_ref()).is_none());
    assert!(tx.blur);
}

#[test]
fn fling_boxes_into_cold_and_merges_in_call_order() {
    assert!(!ScrollFling::new().keeps_under_reduced_motion());
    assert!(!ScrollFling::default().keeps_under_reduced_motion());
    assert!(!ScrollFling::deceleration(1500.0).keeps_under_reduced_motion());
    let kept_default = ScrollFling::new().keep_under_reduced_motion(true);
    assert!(kept_default.keeps_under_reduced_motion());
    assert_eq!(kept_default.constant_deceleration(), None);
    assert_ne!(kept_default, ScrollFling::new());
    assert_eq!(kept_default.keep_under_reduced_motion(false), ScrollFling::new());
    let kept_decel = ScrollFling::deceleration(1500.0).keep_under_reduced_motion(true);
    assert!(kept_decel.keeps_under_reduced_motion());
    assert_eq!(kept_decel.constant_deceleration(), Some(1500.0));
    assert_ne!(kept_decel, ScrollFling::deceleration(1500.0));
    assert_eq!(
        kept_decel.keep_under_reduced_motion(false),
        ScrollFling::deceleration(1500.0)
    );

    let mut base = Tx::default();
    base.fling("list", [120.0, -900.0]);
    base.fling_with("feed", [0.0, -600.0], kept_default);
    assert!(base.cold.is_some());
    assert!(base.scroll_asked());
    assert!(base.frame_work());

    let mut later = Tx::default();
    later.fling_with("board", [-450.0, 300.0], kept_decel);
    base.cold_mut().merge(*later.cold.take().expect("later boxed"));

    let cold = base.cold().expect("boxed");
    assert_eq!(
        cold.scroll_flings,
        [
            ("list".to_owned(), [120.0, -900.0], ScrollFling::new()),
            ("feed".to_owned(), [0.0, -600.0], kept_default),
            ("board".to_owned(), [-450.0, 300.0], kept_decel),
        ]
    );
}

#[test]
fn touch_handle_ops_box_merge_in_order_and_drain() {
    use crate::runtime::selection::touch_ui::TouchHandleOp;
    use crate::TouchSelectionHandle;

    let mut base = Tx::default();
    base.touch_handle_grab(TouchSelectionHandle::End, 24.0, 12.0);
    base.touch_handle_drag(48.0, 12.0);
    assert!(base.cold.is_some());
    assert!(base.frame_work());
    assert!(!base.is_only_instant_vertical_scroll_offsets());
    assert!(base.cold().unwrap().non_reveal_frame_work());

    let mut scroll_and_handle = Tx::default();
    scroll_and_handle.scroll_to_y("list", 10.0);
    assert!(scroll_and_handle.is_only_instant_vertical_scroll_offsets());
    scroll_and_handle.touch_handle_release();
    assert!(!scroll_and_handle.is_only_instant_vertical_scroll_offsets());

    let mut later = Tx::default();
    later.touch_handle_drag(72.0, 12.0);
    later.touch_handle_release();
    base.cold_mut().merge(*later.cold.take().expect("later boxed"));

    let ops = base.take_cold(|cold| &mut cold.touch_handle_ops);
    assert_eq!(
        ops,
        [
            TouchHandleOp::Grab(TouchSelectionHandle::End, 24.0, 12.0),
            TouchHandleOp::Drag(48.0, 12.0),
            TouchHandleOp::Drag(72.0, 12.0),
            TouchHandleOp::Release,
        ]
    );
    assert!(base.take_cold(|cold| &mut cold.touch_handle_ops).is_empty());
    assert!(!base.frame_work());
}

#[test]
fn wheel_forward_event_is_tx_owned_and_cleared_on_override_or_drop() {
    use crate::WheelEvent;

    // Dropped transactions must never leak pending events to subsequent allocations.
    for _ in 0..8 {
        let mut dropped = Tx::default();
        dropped.forward_wheel_event_to("vp", WheelEvent::new(9.0, -4.0));
        assert!(!dropped.is_clean_for_text_coalesce());
    }
    let mut fresh = Tx::default();
    assert!(fresh.is_clean_for_text_coalesce());
    assert_eq!(fresh.take_cold(|c| &mut c.wheel_forward_event), None);

    // Concurrent/nested transactions keep independent pending events.
    let mut outer = Tx::default();
    let mut inner = Tx::default();
    outer.forward_wheel_event_to("a", WheelEvent::new(1.0, 2.0));
    inner.forward_wheel_event_to("b", WheelEvent::new(3.0, 4.0));
    assert_eq!(
        inner.take_cold(|c| &mut c.wheel_forward_event).map(|e| (e.dx, e.dy)),
        Some((3.0, 4.0))
    );
    assert_eq!(
        outer.take_cold(|c| &mut c.wheel_forward_event).map(|e| (e.dx, e.dy)),
        Some((1.0, 2.0))
    );
    drop(outer.take_cold(|c| &mut c.wheel_route));
    assert!(outer.take_cold(|c| &mut c.wheel_forward_keep_handler));
    assert!(outer.is_clean_for_text_coalesce());

    // forward_wheel_to and release_wheel_owner clear any pending transformed event.
    let mut tx = Tx::default();
    tx.forward_wheel_event_to("vp", WheelEvent::new(5.0, 6.0));
    tx.forward_wheel_to("vp2");
    assert_eq!(tx.take_cold(|c| &mut c.wheel_forward_event), None);

    tx.forward_wheel_event_to("vp", WheelEvent::new(7.0, 8.0));
    tx.release_wheel_owner();
    assert_eq!(tx.take_cold(|c| &mut c.wheel_forward_event), None);

    // Merging drops the local field without leaking into the target transaction.
    let mut dst = Tx::default();
    let mut src = Tx::default();
    src.forward_wheel_event_to("vp", WheelEvent::new(11.0, 12.0));
    crate::runtime::input::action::merge(&mut dst, src);
    assert_eq!(dst.take_cold(|c| &mut c.wheel_forward_event), None);
    assert!(dst.is_clean_for_text_coalesce());
}

#[test]
fn wheel_forward_options_builder_and_tx_clearing() {
    use crate::{WheelCurve, WheelEvent, WheelForward};

    fn assert_traits<T: Copy + Clone + Default + PartialEq + std::fmt::Debug>() {}
    assert_traits::<WheelForward>();
    let base = WheelForward::new();
    let copy: WheelForward = base;
    assert_eq!(base, WheelForward::default());
    assert_eq!(copy, base);
    assert!(!format!("{base:?}").is_empty());

    let ev = WheelEvent::new(2.0, -40.0).notch(true);
    let opts = WheelForward::new()
        .curve(WheelCurve::FastStart)
        .event(ev)
        .keep_handler(true);
    assert_ne!(opts, base);
    assert_ne!(base.curve(WheelCurve::FastStart), base);
    assert_ne!(base.event(ev), base);
    assert_ne!(base.keep_handler(true), base);
    assert_eq!(base.keep_handler(true).keep_handler(false), base);

    // forward_wheel_with stores all options in TxCold and marks Tx non-clean for coalescing.
    let mut tx = Tx::default();
    tx.forward_wheel_with("vp", opts);
    assert!(!tx.is_clean_for_text_coalesce());
    assert_eq!(tx.take_cold(|c| &mut c.wheel_forward_curve), Some(WheelCurve::FastStart));
    assert!(tx.take_cold(|c| &mut c.wheel_forward_keep_handler));
    assert_eq!(tx.take_cold(|c| &mut c.wheel_forward_event).map(|e| (e.dx, e.dy)), Some((2.0, -40.0)));
    drop(tx.take_cold(|c| &mut c.wheel_route));
    assert!(tx.is_clean_for_text_coalesce());

    // forward_wheel_to clears curve, event, and keep_handler.
    tx.forward_wheel_with("vp", opts);
    tx.forward_wheel_to("vp2");
    assert_eq!(tx.take_cold(|c| &mut c.wheel_forward_curve), None);
    assert!(!tx.take_cold(|c| &mut c.wheel_forward_keep_handler));
    assert_eq!(tx.take_cold(|c| &mut c.wheel_forward_event), None);

    // forward_wheel_event_to clears curve and retains keep_handler = true.
    tx.forward_wheel_with("vp", opts);
    tx.forward_wheel_event_to("vp3", WheelEvent::new(0.0, -10.0));
    assert_eq!(tx.take_cold(|c| &mut c.wheel_forward_curve), None);
    assert!(tx.take_cold(|c| &mut c.wheel_forward_keep_handler));
    assert_eq!(tx.take_cold(|c| &mut c.wheel_forward_event).map(|e| e.dy), Some(-10.0));

    // release_wheel_owner clears all forward options.
    tx.forward_wheel_with("vp", opts);
    tx.release_wheel_owner();
    assert_eq!(tx.take_cold(|c| &mut c.wheel_forward_curve), None);
    assert!(!tx.take_cold(|c| &mut c.wheel_forward_keep_handler));
    assert_eq!(tx.take_cold(|c| &mut c.wheel_forward_event), None);

    // Merging drops local forward options without leaking into the target transaction.
    let mut dst = Tx::default();
    let mut src = Tx::default();
    src.forward_wheel_with("vp", opts);
    crate::runtime::input::action::merge(&mut dst, src);
    assert_eq!(dst.take_cold(|c| &mut c.wheel_forward_curve), None);
    assert!(!dst.take_cold(|c| &mut c.wheel_forward_keep_handler));
    assert_eq!(dst.take_cold(|c| &mut c.wheel_forward_event), None);
    assert!(dst.is_clean_for_text_coalesce());
}