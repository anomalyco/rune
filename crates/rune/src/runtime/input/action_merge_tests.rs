//! `merge` with the cold box: Txs that asked nothing cold stay unboxed, and each cold request
//! keeps its own folding rule.

use super::merge;
use crate::Tx;
use crate::el::{FocusAsk, Shell};

#[test]
fn merging_txs_without_cold_requests_boxes_nothing() {
    let mut base = Tx::default();
    let mut later = Tx::default();
    later.instant();
    later.wake_after(std::time::Duration::ZERO);
    later.request_poll();
    merge(&mut base, later);
    assert!(base.cold.is_none());
    assert!(base.commit.snaps());
    assert_eq!(base.wakes.len(), 1);
    assert!(base.request_poll);
}

#[test]
fn merging_scroll_flight_growth_and_appearance_requests_keeps_their_rules() {
    let mut base = Tx::default();
    base.scroll_into_view("a");
    base.scroll_to_bottom("list");
    base.set_srgb_blend(true);
    base.set_font_smoothing(crate::text::FontSmoothing::Off);
    base.set_wheel_glide(true);
    base.set_wheel_curve(crate::WheelCurve::FastStart);
    base.set_trackpad_momentum(true);
    base.set_trackpad_scroll_multiplier(1.5);
    base.fly_text("from", "to");
    base.grow_visible_tail("rows");
    base.set_drop_operation(Some(crate::DragOperation::Copy));

    let mut later = Tx::default();
    later.scroll_into_view("b");
    later.keep_on_screen("held");
    later.stop_scroll("list");
    later.release_stick_bottom("chat");
    later.set_srgb_blend(false);
    later.set_wheel_glide(false);
    later.set_trackpad_momentum(false);
    later.set_trackpad_scroll_multiplier(3.0);
    later.launch("composer", "message");
    later.unclipped_flights();
    later.grow_visible_tail_with_ink("rows");
    later.grow_visible_tail_from("other", "row", "panel");
    later.set_drop_description(None);
    merge(&mut base, later);

    let cold = base.cold().expect("boxed");
    assert_eq!(cold.scroll_to.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["a", "b"], "reveals keep their order");
    assert_eq!(cold.scroll_bottom, [("list".to_owned(), true)]);
    assert_eq!(cold.keep_on_screen, ["held"]);
    assert_eq!(cold.scroll_stops, ["list"]);
    assert_eq!(cold.scroll_releases, ["chat"]);
    assert_eq!(cold.srgb_blend, Some(false), "the later blend wins");
    assert_eq!(cold.font_smoothing, Some(crate::text::FontSmoothing::Off), "an unset mode keeps the earlier one");
    assert_eq!(cold.wheel_glide, Some(false), "the later wheel_glide wins");
    assert_eq!(cold.wheel_curve, Some(crate::WheelCurve::FastStart), "an unset wheel_curve keeps the earlier one");
    assert_eq!(cold.trackpad_momentum, Some(false), "the later trackpad_momentum wins");
    assert_eq!(cold.trackpad_scroll_multiplier, Some(3.0), "the later trackpad_scroll_multiplier wins");
    assert_eq!(cold.text_flights, [("from".to_owned(), "to".to_owned())]);
    assert_eq!(cold.launches.len(), 1);
    assert_eq!((cold.launches[0].source.as_str(), cold.launches[0].target.as_str()), ("composer", "message"));
    assert!(cold.unclipped_flights);
    assert_eq!(base.growth_asked(), [("rows".to_owned(), true), ("other".to_owned(), false)], "one entry per stack, the ink added up");
    assert_eq!(base.tail_rooms_asked(), [("other".to_owned(), "row".to_owned(), "panel".to_owned())]);
    let cold = base.cold().expect("boxed");
    assert_eq!(cold.drop_op_set, Some(Some(crate::DragOperation::Copy)), "a drop override stays with the handler that set it");
    assert_eq!(cold.drop_desc_set, None, "a later handler's drop override isn't folded in");
}

#[test]
fn merging_keeps_each_cold_request_rule() {
    let mut base = Tx::default();
    base.set_title("first");
    base.close_window();
    base.send_key(crate::KeyEvent { key: crate::Key::Tab, mods: crate::Mods::default() });
    base.focus("a", false);
    let _ = base.copy_secret("secret text", std::time::Duration::from_secs(30));

    let mut later = Tx::default();
    later.quit();
    later.send_key(crate::KeyEvent { key: crate::Key::Escape, mods: crate::Mods::default() });
    later.return_focus("b", true);
    later.clear_secret_clipboard();
    merge(&mut base, later);

    let cold = base.cold().expect("boxed");
    assert_eq!(cold.title.as_deref(), Some("first"), "an unset title keeps the earlier one");
    assert_eq!(cold.shell, Some(Shell::Quit), "the later shell variant wins");
    assert_eq!(cold.keys.iter().map(|k| k.key.clone()).collect::<Vec<_>>(), [crate::Key::Tab, crate::Key::Escape]);
    assert_eq!(cold.focus_to, Some((None, "b".into(), true, FocusAsk::Return)), "a later focus ask replaces the earlier one");
    assert!(cold.copy.is_none(), "a later secret clear drops the earlier secret copy");
    assert!(cold.clear_secret);

    // Into a base with nothing cold, a later handler's requests arrive whole.
    let mut empty = Tx::default();
    let mut one = Tx::default();
    one.set_title("only");
    one.quit();
    merge(&mut empty, one);
    let cold = empty.cold().expect("boxed by the merge");
    assert_eq!((cold.title.as_deref(), cold.shell), (Some("only"), Some(Shell::Quit)));
}

#[test]
fn merging_keyed_wakes_keeps_last_op_per_key() {
    use crate::WakeKey;
    use crate::el::{KeyedWake, KeyedWakeOp};

    const A: WakeKey = WakeKey::new(1);
    const B: WakeKey = WakeKey::new(2);
    const C: WakeKey = WakeKey::new(3);
    const D: WakeKey = WakeKey::new(4);

    let mut base = Tx::default();
    base.wake_at_key(A, 5.0);
    base.cancel_wake(B);
    base.wake_at_key(C, 2.0);

    let mut later = Tx::default();
    later.cancel_wake(A);
    later.wake_at_key(B, 9.0);
    later.wake_after_key(C, std::time::Duration::from_millis(500));
    later.wake_at_key(D, 7.0);

    merge(&mut base, later);
    let cold = base.cold().expect("boxed");
    assert_eq!(
        cold.keyed_wakes,
        [
            KeyedWake { key: A, op: KeyedWakeOp::Cancel },
            KeyedWake { key: B, op: KeyedWakeOp::At(9.0) },
            KeyedWake { key: C, op: KeyedWakeOp::After(std::time::Duration::from_millis(500)) },
            KeyedWake { key: D, op: KeyedWakeOp::At(7.0) },
        ],
    );
}

#[test]
fn order_drag_ends_empty_ended_updates_open_and_reuses_vec_buffer() {
    use super::{Action, ActionQueue, order_drag_ends};
    use crate::DragOutcome;

    let mut q = ActionQueue::default();
    q.push(Action::DragStart("a".into()));
    q.push(Action::DragStart("b".into()));
    q.push(Action::DragEnd("a".into(), DragOutcome::Cancelled));
    let ptr = q.items_ptr();
    let mut open = 0;
    let out = order_drag_ends(q, Vec::new(), &mut open);
    assert_eq!(open, 1);
    assert_eq!(out.len(), 3);
    assert_eq!(out.items_ptr(), ptr, "empty ended must return queue without reallocating");

    let mut q2 = ActionQueue::default();
    q2.push(Action::DragEnd("b".into(), DragOutcome::Copied));
    q2.push(Action::DragEnd("c".into(), DragOutcome::Cancelled));
    let ptr2 = q2.items_ptr();
    let out2 = order_drag_ends(q2, Vec::new(), &mut open);
    assert_eq!(open, 0, "open count must saturate at zero");
    assert_eq!(out2.len(), 2);
    assert_eq!(out2.items_ptr(), ptr2);
}

#[test]
fn action_queue_recycle_preserves_capacity_and_caps_at_64() {
    use super::Action;
    use crate::{Cx, El, Env, Runtime, el};

    fn view(_: &(), _: &mut Cx<()>) -> El { el().size(40.0, 40.0) }
    let mut rt = Runtime::new((), view, (40.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.core_mut().frame.queue.push(Action::Blur);
    let cap0 = rt.core().frame.queue.capacity();
    assert!(cap0 > 0);
    rt.frame(0.0);
    assert!(rt.core().frame.queue.is_empty());
    let cap1 = rt.core().frame.queue.capacity();
    assert!(cap1 >= cap0, "draining must retain queue capacity");

    for _ in 0..100 {
        rt.core_mut().frame.queue.push(Action::Blur);
    }
    assert!(rt.core().frame.queue.capacity() >= 100);
    rt.frame(0.0);
    assert!(rt.core().frame.queue.is_empty());
    assert!(rt.core().frame.queue.capacity() <= 64, "recycled queue capacity must cap at 64");
}

#[test]
fn action_queue_preserves_capacity_across_timer_catch_up_and_prequeued_input() {
    use super::Action;
    use crate::{Cx, El, Env, Runtime, el};

    fn view(_: &(), _: &mut Cx<()>) -> El { el().size(40.0, 40.0) }
    let mut rt = Runtime::new((), view, (40.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.core_mut().frame.queue.push(Action::Blur);
    let cap0 = rt.core().frame.queue.capacity();
    assert!(cap0 > 0);
    rt.frame(0.0);
    assert_eq!(rt.core().frame.queue.capacity(), cap0);

    // Schedule an intermediate timer wake and pre-queue input before advancing past it.
    rt.update(|_, tx| tx.wake_after(std::time::Duration::from_millis(5)));
    rt.core_mut().frame.queue.push(Action::Blur);
    rt.frame(0.02);
    assert!(rt.core().frame.queue.is_empty());
    assert!(
        rt.core().frame.queue.capacity() >= cap0,
        "timer catch-up must retain pre-queued ActionQueue capacity",
    );
}
