use super::*;

struct MockPipe {
    now: Instant,
    cancelled: bool,
    polls: std::collections::VecDeque<(Duration, pipe_read::Poll)>,
    reads: std::collections::VecDeque<Result<Vec<u8>, pipe_read::Read>>,
}

impl pipe_read::Driver for MockPipe {
    fn now(&mut self) -> Instant {
        self.now
    }

    fn cancelled(&self) -> bool {
        self.cancelled
    }

    fn poll(&mut self, timeout_ms: i32) -> pipe_read::Poll {
        assert!(timeout_ms > 0);
        match self.polls.pop_front() {
            Some((advance, poll)) => {
                self.now += advance;
                poll
            }
            None => pipe_read::Poll::TimedOut,
        }
    }

    fn read(&mut self, buf: &mut [u8]) -> pipe_read::Read {
        match self.reads.pop_front() {
            Some(Ok(bytes)) => {
                let n = bytes.len().min(buf.len());
                buf[..n].copy_from_slice(&bytes[..n]);
                if n < bytes.len() {
                    self.reads.push_front(Ok(bytes[n..].to_vec()));
                }
                pipe_read::Read::Bytes(n)
            }
            Some(Err(kind)) => kind,
            None => pipe_read::Read::Eof,
        }
    }
}

#[test]
fn pipe_read_timeout_ms_rounds_up_submillisecond_and_clamps() {
    assert_eq!(pipe_read::timeout_ms(Duration::from_nanos(1)), 1);
    assert_eq!(pipe_read::timeout_ms(Duration::from_nanos(999_999)), 1);
    assert_eq!(pipe_read::timeout_ms(Duration::from_millis(1)), 1);
    assert_eq!(pipe_read::timeout_ms(Duration::from_nanos(1_000_001)), 2);
    assert_eq!(pipe_read::timeout_ms(Duration::from_secs(2)), 2_000);
    assert_eq!(pipe_read::timeout_ms(Duration::MAX), i32::MAX);
}

#[test]
fn pipe_read_chunked_with_eintr_and_wouldblock() {
    let mut driver = MockPipe {
        now: crate::time::now(),
        cancelled: false,
        polls: [
            (Duration::from_millis(5), pipe_read::Poll::Interrupted),
            (Duration::from_millis(5), pipe_read::Poll::Readable),
            (Duration::from_millis(10), pipe_read::Poll::Readable),
        ].into(),
        reads: [
            Err(pipe_read::Read::Interrupted),
            Ok(b"file:///a".to_vec()),
            Err(pipe_read::Read::WouldBlock),
            Ok(b"/b.txt\n".to_vec()),
            Err(pipe_read::Read::Eof),
        ].into(),
    };
    let out = pipe_read::read_bounded(&mut driver, 64, Duration::from_millis(500));
    assert_eq!(out, Some(ReadOutcome::Bytes(b"file:///a/b.txt\n".to_vec())));
}

#[test]
fn pipe_read_times_out_silent_peer_and_bounds_size_and_cancels() {
    // Silent peer never writes: stops at deadline.
    let mut silent = MockPipe {
        now: crate::time::now(),
        cancelled: false,
        polls: [(Duration::from_millis(500), pipe_read::Poll::TimedOut)].into(),
        reads: Default::default(),
    };
    assert_eq!(
        pipe_read::read_bounded(&mut silent, 64, Duration::from_millis(500)),
        Some(ReadOutcome::TimedOut),
    );

    // Exact bound succeeds; 1 byte over returns TooLarge.
    let mut exact = MockPipe {
        now: crate::time::now(),
        cancelled: false,
        polls: [(Duration::from_millis(1), pipe_read::Poll::Readable)].into(),
        reads: [Ok(vec![b'x'; 16]), Err(pipe_read::Read::Eof)].into(),
    };
    assert_eq!(
        pipe_read::read_bounded(&mut exact, 16, Duration::from_millis(500)),
        Some(ReadOutcome::Bytes(vec![b'x'; 16])),
    );

    let mut overflow = MockPipe {
        now: crate::time::now(),
        cancelled: false,
        polls: [(Duration::from_millis(1), pipe_read::Poll::Readable)].into(),
        reads: [Ok(vec![b'x'; 16]), Ok(vec![b'y'; 1])].into(),
    };
    assert_eq!(
        pipe_read::read_bounded(&mut overflow, 16, Duration::from_millis(500)),
        Some(ReadOutcome::TooLarge),
    );

    // Cancellation aborts immediately with None.
    let mut cancelled = MockPipe {
        now: crate::time::now(),
        cancelled: false,
        polls: [(Duration::from_millis(1), pipe_read::Poll::Cancelled)].into(),
        reads: Default::default(),
    };
    assert_eq!(pipe_read::read_bounded(&mut cancelled, 64, Duration::from_millis(500)), None);

    // Poll and read errors propagate as ReadOutcome::Error.
    let mut poll_err = MockPipe {
        now: crate::time::now(),
        cancelled: false,
        polls: [(Duration::from_millis(1), pipe_read::Poll::Error)].into(),
        reads: Default::default(),
    };
    assert_eq!(
        pipe_read::read_bounded(&mut poll_err, 64, Duration::from_millis(500)),
        Some(ReadOutcome::Error),
    );
    let mut read_err = MockPipe {
        now: crate::time::now(),
        cancelled: false,
        polls: [(Duration::from_millis(1), pipe_read::Poll::Readable)].into(),
        reads: [Err(pipe_read::Read::Error)].into(),
    };
    assert_eq!(
        pipe_read::read_bounded(&mut read_err, 64, Duration::from_millis(500)),
        Some(ReadOutcome::Error),
    );
}

#[test]
fn wayland_file_steps_drive_nested_targets_drop_move_and_drop_point() {
    use crate::{Cx, El, Env, Runtime, col, el};

    type DroppedEntry = (&'static str, Vec<PathBuf>, Option<(f32, f32)>);

    #[derive(Default)]
    struct App {
        hovered: Vec<(&'static str, bool)>,
        moves: Vec<(f32, f32)>,
        dropped: Vec<DroppedEntry>,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        col().size(300.0, 200.0).child(
            el().key("outer").size(300.0, 200.0)
                .on_drop_hover(|s: &mut App, over, _| s.hovered.push(("outer", over)))
                .on_drop_files(|s: &mut App, files, tx| {
                    s.dropped.push(("outer", files.to_vec(), tx.drop_point().map(|p| (p.x, p.y))));
                })
                .child(
                    el().key("inner").absolute(20.0, 30.0).size(100.0, 80.0)
                        .on_drop_hover(|s: &mut App, over, _| s.hovered.push(("inner", over)))
                        .on_drop_move(|s: &mut App, p, _| s.moves.push((p.x, p.y)))
                        .on_drop_files(|s: &mut App, files, tx| {
                            s.dropped.push(("inner", files.to_vec(), tx.drop_point().map(|p| (p.x, p.y))));
                        }),
                ),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.016);

    let mut seq = Seq::default();
    let mut state = State::Idle;
    let mut windows = WindowMap::default();
    let surface = 42;
    let token = windows.register(surface);

    let apply = |windows: &mut WindowMap, effects: Vec<Effect>| {
        for e in effects {
            if let Effect::EnqueueStep { surface, token, step } = e {
                windows.push(surface, token, step);
            }
        }
    };
    let flush = |rt: &mut Runtime<App>, windows: &mut WindowMap| {
        for step in windows.take(surface) {
            match step {
                FileStep::Enter(paths, at) => rt.drag_files(paths, at),
                FileStep::EnterWith { paths, at, mods, allowed, operation } => {
                    rt.core_mut().drag_files_with_selected(paths, Some(at), mods, allowed, operation);
                }
                FileStep::Move(at) => { let _ = rt.drag_files_to(Some(at)); }
                FileStep::MoveWith { at, mods, allowed, operation } => {
                    let _ = rt.core_mut().drag_files_to_with_selected(Some(at), mods, allowed, operation);
                }
                FileStep::Drop(paths, at) => rt.drop_files(paths, at),
                FileStep::EnterTextWith { at, mods, allowed, operation } => {
                    rt.core_mut().drag_text_with_selected(Some(at), mods, allowed, operation);
                }
                FileStep::EnterFilesAndTextWith { paths, at, mods, allowed, operation } => {
                    rt.core_mut().drag_files_and_text_with_selected(paths, Some(at), mods, allowed, operation);
                }
                FileStep::DropWith { paths, at, mods, allowed, operation } => rt.drop_files_with(paths, Some(at), mods, allowed, operation),
                FileStep::DropTextWith { text, at, mods, allowed, operation } => rt.drop_text_with(text, Some(at), mods, allowed, operation),
                FileStep::DropFilesAndTextWith { paths, text, at, mods, allowed, operation } => {
                    rt.core_mut().drop_files_and_text_with(paths, text, Some(at), mods, allowed, operation);
                }
                FileStep::EnterOfferWith { mimes, at, mods, allowed, operation } => {
                    rt.core_mut().drag_offer_with_selected(mimes, Some(at), mods, allowed, operation);
                }
                FileStep::DropOfferWith { mimes, at, mods, allowed, operation } => {
                    rt.drop_offer_with(mimes, Some(at), mods, allowed, operation);
                }
                FileStep::DropReadResult { read_id, result } => {
                    let _ = rt.complete_drop_read(read_id, result);
                }
                FileStep::Leave => rt.drag_files_leave(),
            }
        }
        rt.frame(0.016);
    };

    // Enter over nested inner target (20..120, 30..110) at window point (50, 70) -> local (30, 40).
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 1,
        surface,
        target: Some(token),
        x: 50.0,
        y: 70.0,
        offer: Some(uri_offer(1, 3)),
    });
    let _ = step_vec(&mut seq, &mut state, Event::OfferAction { offer: 1, action: SelectedAction::Copy });
    apply(&mut windows, step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: Attempt(1),
        outcome: ReadOutcome::Bytes(b"file:///tmp/nested%20file.txt\r\n".to_vec()),
    }));
    flush(&mut rt, &mut windows);

    // Move within inner to (70, 90) -> local (50, 60).
    apply(&mut windows, step_vec(&mut seq, &mut state, Event::Motion { x: 60.0, y: 80.0 }));
    apply(&mut windows, step_vec(&mut seq, &mut state, Event::Motion { x: 70.0, y: 90.0 }));
    flush(&mut rt, &mut windows);

    // Drop on inner at (70, 90) -> local (50, 60).
    apply(&mut windows, step_vec(&mut seq, &mut state, Event::Drop));
    flush(&mut rt, &mut windows);

    assert_eq!(rt.state.hovered, vec![("inner", true), ("inner", false)]);
    assert_eq!(rt.state.moves, vec![(30.0, 40.0), (50.0, 60.0)]);
    assert_eq!(rt.state.dropped, vec![(
        "inner",
        vec![PathBuf::from("/tmp/nested file.txt")],
        Some((50.0, 60.0)),
    )]);
}
