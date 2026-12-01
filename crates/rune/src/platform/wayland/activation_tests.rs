use std::time::Duration;

use crate::machine::{Attempt, Seq};

use super::{
    Effect, Event, InputContext, StartFlush, State, TOKEN_TIMEOUT, Wire, begin_token_request, step,
};

fn input(seat: u32, serial: u32, source_surface: Option<u32>) -> InputContext {
    InputContext { seat, serial, source_surface }
}

#[test]
fn token_request_then_done_activates_with_token() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let t0 = crate::time::now();
    let ctx = input(3, 42, Some(15));

    let effects: Vec<_> = step(
        &mut seq,
        &mut state,
        Event::Activate {
            token: None,
            input: Some(ctx),
            can_request_token: true,
            now: t0,
        },
    )
    .into_iter()
    .collect();

    assert_eq!(state, State::Pending { attempt: Attempt(1), deadline: t0 + TOKEN_TIMEOUT });
    assert!(state.is_pending());
    assert_eq!(state.deadline(), Some(t0 + TOKEN_TIMEOUT));
    assert_eq!(state.attempt(), Some(Attempt(1)));
    assert_eq!(effects, vec![Effect::RequestToken { attempt: Attempt(1), input: ctx }]);

    // Ticks before deadline leave the request pending.
    let early: Vec<_> = step(
        &mut seq,
        &mut state,
        Event::Tick { now: t0 + TOKEN_TIMEOUT - Duration::from_millis(1) },
    )
    .into_iter()
    .collect();
    assert!(early.is_empty());
    assert!(state.is_pending());

    // Compositor sends `done` -> destroy token proxy, activate target surface, return to Idle.
    let done: Vec<_> = step(
        &mut seq,
        &mut state,
        Event::TokenDone { attempt: Attempt(1), token: "tok-abc".into() },
    )
    .into_iter()
    .collect();
    assert_eq!(state, State::Idle);
    assert!(!state.is_pending());
    assert_eq!(state.deadline(), None);
    assert_eq!(
        done,
        vec![
            Effect::DestroyToken { attempt: Attempt(1) },
            Effect::Activate { token: "tok-abc".into() },
        ]
    );
}

#[test]
fn no_serial_or_unavailable_protocol_falls_back_to_request_user_attention() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let t0 = crate::time::now();

    // No input serial (e.g., timer/background wake).
    let no_serial: Vec<_> = step(
        &mut seq,
        &mut state,
        Event::Activate {
            token: None,
            input: None,
            can_request_token: true,
            now: t0,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(state, State::Idle);
    assert_eq!(no_serial, vec![Effect::RequestAttention]);

    // Input serial present, but compositor lacks `xdg_activation_v1`.
    let no_proto: Vec<_> = step(
        &mut seq,
        &mut state,
        Event::Activate {
            token: None,
            input: Some(input(1, 9, Some(20))),
            can_request_token: false,
            now: t0,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(state, State::Idle);
    assert_eq!(no_proto, vec![Effect::RequestAttention]);
}

#[test]
fn timeout_error_and_empty_token_fall_back_to_request_user_attention() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let t0 = crate::time::now();

    // 1. Timeout.
    let _ = step(
        &mut seq,
        &mut state,
        Event::Activate {
            token: None,
            input: Some(input(1, 10, Some(7))),
            can_request_token: true,
            now: t0,
        },
    );
    let timed_out: Vec<_> = step(&mut seq, &mut state, Event::Tick { now: t0 + TOKEN_TIMEOUT })
        .into_iter()
        .collect();
    assert_eq!(state, State::Idle);
    assert_eq!(
        timed_out,
        vec![Effect::DestroyToken { attempt: Attempt(1) }, Effect::RequestAttention]
    );

    // Late `done` after timeout is ignored.
    let late: Vec<_> = step(
        &mut seq,
        &mut state,
        Event::TokenDone { attempt: Attempt(1), token: "late".into() },
    )
    .into_iter()
    .collect();
    assert!(late.is_empty());

    // 2. Wire / seat failure.
    let _ = step(
        &mut seq,
        &mut state,
        Event::Activate {
            token: None,
            input: Some(input(1, 11, Some(7))),
            can_request_token: true,
            now: t0,
        },
    );
    let failed: Vec<_> = step(&mut seq, &mut state, Event::TokenFailed { attempt: Attempt(2) })
        .into_iter()
        .collect();
    assert_eq!(state, State::Idle);
    assert_eq!(
        failed,
        vec![Effect::DestroyToken { attempt: Attempt(2) }, Effect::RequestAttention]
    );

    // 3. Compositor delivers an empty token string.
    let _ = step(
        &mut seq,
        &mut state,
        Event::Activate {
            token: None,
            input: Some(input(1, 12, Some(7))),
            can_request_token: true,
            now: t0,
        },
    );
    let empty: Vec<_> = step(
        &mut seq,
        &mut state,
        Event::TokenDone { attempt: Attempt(3), token: String::new() },
    )
    .into_iter()
    .collect();
    assert_eq!(state, State::Idle);
    assert_eq!(
        empty,
        vec![Effect::DestroyToken { attempt: Attempt(3) }, Effect::RequestAttention]
    );
}

#[test]
fn superseded_and_closed_window_requests_drop_stale_answers() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let t0 = crate::time::now();
    let t1 = t0 + Duration::from_millis(25);

    // Start attempt 1.
    let _ = step(
        &mut seq,
        &mut state,
        Event::Activate {
            token: None,
            input: Some(input(1, 100, Some(10))),
            can_request_token: true,
            now: t0,
        },
    );

    // Superseded by a newer self-activation request (attempt 2).
    let superseded: Vec<_> = step(
        &mut seq,
        &mut state,
        Event::Activate {
            token: None,
            input: Some(input(1, 101, Some(11))),
            can_request_token: true,
            now: t1,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(state, State::Pending { attempt: Attempt(2), deadline: t1 + TOKEN_TIMEOUT });
    assert_eq!(
        superseded,
        vec![
            Effect::DestroyToken { attempt: Attempt(1) },
            Effect::RequestToken { attempt: Attempt(2), input: input(1, 101, Some(11)) },
        ]
    );

    // Stale answer or failure for attempt 1 changes nothing.
    assert!(
        step(&mut seq, &mut state, Event::TokenDone { attempt: Attempt(1), token: "stale".into() })
            .is_empty()
    );
    assert!(step(&mut seq, &mut state, Event::TokenFailed { attempt: Attempt(1) }).is_empty());
    assert_eq!(state.attempt(), Some(Attempt(2)));

    // Superseded by an explicit external token -> destroys attempt 2 and activates immediately.
    let explicit: Vec<_> = step(
        &mut seq,
        &mut state,
        Event::Activate {
            token: Some("external-token".into()),
            input: None,
            can_request_token: true,
            now: t1,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(state, State::Idle);
    assert_eq!(
        explicit,
        vec![
            Effect::DestroyToken { attempt: Attempt(2) },
            Effect::Activate { token: "external-token".into() },
        ]
    );

    // Start attempt 3, then close/hide window -> cancels cleanly without activating or nagging.
    let _ = step(
        &mut seq,
        &mut state,
        Event::Activate {
            token: None,
            input: Some(input(1, 102, Some(12))),
            can_request_token: true,
            now: t1,
        },
    );
    let cancelled: Vec<_> = step(&mut seq, &mut state, Event::Cancel).into_iter().collect();
    assert_eq!(state, State::Idle);
    assert_eq!(cancelled, vec![Effect::DestroyToken { attempt: Attempt(3) }]);

    // Late answer or timeout after close produces no effects.
    assert!(
        step(&mut seq, &mut state, Event::TokenDone { attempt: Attempt(3), token: "after-close".into() })
            .is_empty()
    );
    assert!(step(&mut seq, &mut state, Event::Tick { now: t1 + TOKEN_TIMEOUT }).is_empty());
}

#[derive(Debug, PartialEq, Eq)]
enum Op {
    GetToken,
    SetSerial(u32),
    SetSurface,
    SetAppId(String),
    Commit,
    FlushStart,
    DrainPending,
    DestroyToken,
    Flush,
}

struct RecordingWire {
    ops: Vec<Op>,
    flush_result: StartFlush,
}

impl Wire for RecordingWire {
    fn get_activation_token(&mut self) { self.ops.push(Op::GetToken); }
    fn set_serial(&mut self, serial: u32) { self.ops.push(Op::SetSerial(serial)); }
    fn set_surface(&mut self) { self.ops.push(Op::SetSurface); }
    fn set_app_id(&mut self, app_id: &str) { self.ops.push(Op::SetAppId(app_id.to_owned())); }
    fn commit(&mut self) { self.ops.push(Op::Commit); }
    fn flush_start(&mut self) -> StartFlush {
        self.ops.push(Op::FlushStart);
        self.flush_result
    }
    fn destroy_token(&mut self) { self.ops.push(Op::DestroyToken); }
    fn drain_pending(&mut self) { self.ops.push(Op::DrainPending); }
    fn flush(&mut self) { self.ops.push(Op::Flush); }
}

#[test]
fn wire_protocol_sends_serial_surface_app_id_before_commit_and_cleans_up_on_fatal_flush() {
    let mut ok = RecordingWire { ops: Vec::new(), flush_result: StartFlush::Sent };
    assert!(begin_token_request(&mut ok, Some(55), Some("org.example.app")));
    assert_eq!(
        ok.ops,
        vec![
            Op::GetToken,
            Op::SetSerial(55),
            Op::SetSurface,
            Op::SetAppId("org.example.app".into()),
            Op::Commit,
            Op::FlushStart,
        ]
    );

    // External link with input serial omits set_app_id so the compositor does not bind the token
    // to Rune's own app_id.
    let mut no_id = RecordingWire { ops: Vec::new(), flush_result: StartFlush::Sent };
    assert!(begin_token_request(&mut no_id, Some(56), Some("")));
    assert_eq!(
        no_id.ops,
        vec![Op::GetToken, Op::SetSerial(56), Op::SetSurface, Op::Commit, Op::FlushStart]
    );

    // Absent/stale input serial omits set_serial while still sending set_surface + commit.
    let mut surface_only = RecordingWire { ops: Vec::new(), flush_result: StartFlush::Sent };
    assert!(begin_token_request(&mut surface_only, None, None));
    assert_eq!(
        surface_only.ops,
        vec![Op::GetToken, Op::SetSurface, Op::Commit, Op::FlushStart]
    );

    // Fatal flush tears down the token proxy cleanly without blocking.
    let mut fatal = RecordingWire { ops: Vec::new(), flush_result: StartFlush::Fatal };
    assert!(!begin_token_request(&mut fatal, Some(57), None));
    assert_eq!(
        fatal.ops,
        vec![
            Op::GetToken,
            Op::SetSerial(57),
            Op::SetSurface,
            Op::Commit,
            Op::FlushStart,
            Op::DrainPending,
            Op::DestroyToken,
            Op::DrainPending,
            Op::Flush,
        ]
    );
}
