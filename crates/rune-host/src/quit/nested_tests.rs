use super::QuitReason;
use super::nested::{TERMINATE_CANCEL, TERMINATE_LATER, nested_loop, nested_terminate_reply};

#[test]
fn nested_terminate_reply_holds_session_end_and_cancels_user_quit() {
    assert_eq!(nested_terminate_reply(QuitReason::User), (TERMINATE_CANCEL, false));
    assert_eq!(nested_terminate_reply(QuitReason::SessionEnd), (TERMINATE_LATER, true));
}

#[test]
fn nested_loop_runs_closure_and_returns_when_not_quitting() {
    let mut ran = 0;
    nested_loop(|| {
        ran += 1;
        nested_loop(|| {
            ran += 1;
        });
    });
    assert_eq!(ran, 2);
}
