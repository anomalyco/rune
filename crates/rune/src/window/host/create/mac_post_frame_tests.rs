use super::*;

#[test]
fn defaults_to_done_and_ignores_about_to_wait() {
    let mut state = MacPostFrameChores::default();
    assert_eq!(state, MacPostFrameChores::Done);
    assert!(step_mac_post_frame_chores(&mut state, MacPostFrameEvent::AboutToWait).is_empty());
    assert_eq!(state, MacPostFrameChores::Done);
}

#[test]
fn schedule_then_about_to_wait_runs_once_and_is_idempotent() {
    let mut state = MacPostFrameChores::default();

    assert!(step_mac_post_frame_chores(&mut state, MacPostFrameEvent::Schedule).is_empty());
    assert_eq!(state, MacPostFrameChores::Pending);

    let fx: Vec<_> = step_mac_post_frame_chores(&mut state, MacPostFrameEvent::AboutToWait)
        .into_iter()
        .collect();
    assert_eq!(fx, vec![MacPostFrameEffect::RunChores]);
    assert_eq!(state, MacPostFrameChores::Done);

    // Subsequent AboutToWait turns never run chores a second time.
    assert!(step_mac_post_frame_chores(&mut state, MacPostFrameEvent::AboutToWait).is_empty());
    assert!(step_mac_post_frame_chores(&mut state, MacPostFrameEvent::AboutToWait).is_empty());
    assert_eq!(state, MacPostFrameChores::Done);
}

#[test]
fn cancel_clears_pending_chores_so_closed_window_skips_install() {
    let mut state = MacPostFrameChores::default();
    assert!(step_mac_post_frame_chores(&mut state, MacPostFrameEvent::Schedule).is_empty());
    assert!(step_mac_post_frame_chores(&mut state, MacPostFrameEvent::Cancel).is_empty());
    assert_eq!(state, MacPostFrameChores::Done);
    assert!(step_mac_post_frame_chores(&mut state, MacPostFrameEvent::AboutToWait).is_empty());
}

#[test]
fn reschedule_after_recreate_arms_fresh_one_shot_run() {
    let mut state = MacPostFrameChores::default();
    assert!(step_mac_post_frame_chores(&mut state, MacPostFrameEvent::Schedule).is_empty());
    let first: Vec<_> = step_mac_post_frame_chores(&mut state, MacPostFrameEvent::AboutToWait)
        .into_iter()
        .collect();
    assert_eq!(first, vec![MacPostFrameEffect::RunChores]);

    // Window hidden/released and later recreated: rescheduling runs once for the new window.
    assert!(step_mac_post_frame_chores(&mut state, MacPostFrameEvent::Schedule).is_empty());
    let second: Vec<_> = step_mac_post_frame_chores(&mut state, MacPostFrameEvent::AboutToWait)
        .into_iter()
        .collect();
    assert_eq!(second, vec![MacPostFrameEffect::RunChores]);
    assert!(step_mac_post_frame_chores(&mut state, MacPostFrameEvent::AboutToWait).is_empty());
}
