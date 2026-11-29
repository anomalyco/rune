//! The cold box: what stays out of `Tx` until a handler asks for it.

use super::*;

/// The most a handler's `Tx` may take up: the hot fields inline, the cold ones a pointer away.
/// 680 bytes on 64-bit macOS (1728 before the box); the slack covers `Instant` and other
/// platform-sized fields.
const MAX_TX_BYTES: usize = 720;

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
    tx.wake_after(std::time::Duration::from_millis(5));
    tx.wake_at(1.0);
    tx.request_poll();
    tx.blur();
    tx.set_srgb_blend(false);
    tx.set_font_smoothing(crate::text::FontSmoothing::default());
    tx.scroll_to_bottom("list");
    tx.scroll_into_view("row");
    tx.scroll_to("list", 0.0, 10.0);
    tx.keep_on_screen("row");
    tx.trace_event("ignored");
    tx.trace_channel("ignored", "level", 1.0);
    assert!(!tx.tracing());
    assert!(tx.frame_work(), "the scroll requests are frame work");
    assert_eq!(tx.activation_token(), None);
    assert!(tx.text_selection().is_none());
    assert_eq!(tx.take_cold(|cold| &mut cold.title), None);
    assert!(tx.cold.is_none(), "hot requests and reads must not box the cold requests");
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
    assert_eq!(tx.cold().and_then(|cold| cold.focus_to.clone()), Some(("picked".into(), true, FocusAsk::Focus)));
}
