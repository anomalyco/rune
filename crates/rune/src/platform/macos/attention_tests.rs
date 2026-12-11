use std::collections::VecDeque;

use super::*;
use crate::Attention;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Request(usize),
    Cancel(isize),
}

struct FakeAppKit {
    next_ids: VecDeque<isize>,
    ops: Vec<Op>,
}

impl FakeAppKit {
    fn with_ids(ids: impl IntoIterator<Item = isize>) -> Self {
        Self { next_ids: ids.into_iter().collect(), ops: Vec::new() }
    }

    fn take_ops(&mut self) -> Vec<Op> {
        std::mem::take(&mut self.ops)
    }
}

impl AttentionOps for FakeAppKit {
    fn request_user_attention(&mut self, request_type: usize) -> isize {
        self.ops.push(Op::Request(request_type));
        self.next_ids.pop_front().expect("test must supply a request ID")
    }

    fn cancel_user_attention_request(&mut self, request_id: isize) {
        self.ops.push(Op::Cancel(request_id));
    }
}

#[test]
fn request_type_raw_maps_critical_and_informational() {
    assert_eq!(NS_CRITICAL_REQUEST, 0);
    assert_eq!(NS_INFORMATIONAL_REQUEST, 10);
    assert_eq!(request_type_raw(Attention::Critical), NS_CRITICAL_REQUEST);
    assert_eq!(request_type_raw(Attention::Informational), NS_INFORMATIONAL_REQUEST);
}

#[test]
fn request_replace_cancel_and_noop_cancel_state_machine() {
    let attention = UserAttention::default();
    let mut app = FakeAppKit::with_ids([11, 22, 33]);

    // Idle state: cancel is a no-op.
    assert_eq!(attention.active_request_id(), None);
    attention.apply_with(None, &mut app);
    attention.cancel_with(&mut app);
    assert!(app.take_ops().is_empty());
    assert_eq!(attention.active_request_id(), None);

    // Request: starts NSCriticalRequest (0) and stores its returned NSInteger ID.
    attention.apply_with(Some(Attention::Critical), &mut app);
    assert_eq!(app.take_ops(), vec![Op::Request(NS_CRITICAL_REQUEST)]);
    assert_eq!(attention.active_request_id(), Some(11));

    // Replace: cancels prior request ID first, then issues NSInformationalRequest (10).
    attention.apply_with(Some(Attention::Informational), &mut app);
    assert_eq!(
        app.take_ops(),
        vec![Op::Cancel(11), Op::Request(NS_INFORMATIONAL_REQUEST)],
    );
    assert_eq!(attention.active_request_id(), Some(22));

    // Replace again: cancels prior informational request before issuing critical request.
    attention.apply_with(Some(Attention::Critical), &mut app);
    assert_eq!(app.take_ops(), vec![Op::Cancel(22), Op::Request(NS_CRITICAL_REQUEST)]);
    assert_eq!(attention.active_request_id(), Some(33));

    // Cancel via None (`request_attention(None)` / `flash(false)`): cancels active ID once.
    attention.apply_with(None, &mut app);
    assert_eq!(app.take_ops(), vec![Op::Cancel(33)]);
    assert_eq!(attention.active_request_id(), None);

    // Subsequent cancels are no-ops.
    attention.apply_with(None, &mut app);
    attention.cancel_with(&mut app);
    assert!(app.take_ops().is_empty());
    assert_eq!(attention.active_request_id(), None);
}

#[test]
fn hide_and_close_cancel_cancels_active_request_once_then_is_noop() {
    let attention = UserAttention::default();
    let mut app = FakeAppKit::with_ids([7]);

    attention.apply_with(Some(Attention::Critical), &mut app);
    assert_eq!(app.take_ops(), vec![Op::Request(NS_CRITICAL_REQUEST)]);
    assert_eq!(attention.active_request_id(), Some(7));

    // Window hide cancels the active critical bounce.
    attention.cancel_with(&mut app);
    assert_eq!(app.take_ops(), vec![Op::Cancel(7)]);
    assert_eq!(attention.active_request_id(), None);

    // Subsequent close / drop cancel is a no-op.
    attention.cancel_with(&mut app);
    assert!(app.take_ops().is_empty());
}

#[test]
fn zero_request_id_from_active_app_is_not_tracked_or_cancelled() {
    let attention = UserAttention::default();
    let mut app = FakeAppKit::with_ids([0, 5, 0]);

    // AppKit returns 0 when the application is already active (request ignored).
    attention.apply_with(Some(Attention::Critical), &mut app);
    assert_eq!(app.take_ops(), vec![Op::Request(NS_CRITICAL_REQUEST)]);
    assert_eq!(attention.active_request_id(), None);

    // Clearing after an ignored request does not call cancelUserAttentionRequest(0).
    attention.apply_with(None, &mut app);
    assert!(app.take_ops().is_empty());

    // Replacing a live request when the app became active cancels the old ID and leaves idle.
    attention.apply_with(Some(Attention::Critical), &mut app);
    assert_eq!(app.take_ops(), vec![Op::Request(NS_CRITICAL_REQUEST)]);
    assert_eq!(attention.active_request_id(), Some(5));

    attention.apply_with(Some(Attention::Informational), &mut app);
    assert_eq!(
        app.take_ops(),
        vec![Op::Cancel(5), Op::Request(NS_INFORMATIONAL_REQUEST)],
    );
    assert_eq!(attention.active_request_id(), None);

    attention.cancel_with(&mut app);
    assert!(app.take_ops().is_empty());
}

#[test]
fn independent_windows_track_and_cancel_their_own_request_ids() {
    let win_a = UserAttention::default();
    let win_b = UserAttention::default();
    let mut app = FakeAppKit::with_ids([101, 202]);

    win_a.apply_with(Some(Attention::Critical), &mut app);
    win_b.apply_with(Some(Attention::Informational), &mut app);
    assert_eq!(
        app.take_ops(),
        vec![Op::Request(NS_CRITICAL_REQUEST), Op::Request(NS_INFORMATIONAL_REQUEST)],
    );
    assert_eq!(win_a.active_request_id(), Some(101));
    assert_eq!(win_b.active_request_id(), Some(202));

    // Hiding window A cancels only window A's request ID.
    win_a.cancel_with(&mut app);
    assert_eq!(app.take_ops(), vec![Op::Cancel(101)]);
    assert_eq!(win_a.active_request_id(), None);
    assert_eq!(win_b.active_request_id(), Some(202));

    // Clearing window B cancels window B's request ID.
    win_b.apply_with(None, &mut app);
    assert_eq!(app.take_ops(), vec![Op::Cancel(202)]);
    assert_eq!(win_b.active_request_id(), None);
}
