use std::time::Duration;

use super::{TIMER_FRAME_STALL, TimerFrame, TimerFrameEvent};
use crate::time::Instant;

/// `TimerFrame` as dev had it, field for field and branch for branch: the reference the
/// enum is walked against. It calls nothing of the enum's.
#[derive(Clone, Copy, Default)]
struct DevTimerFrame {
    owed: Option<Instant>,
    quiet: bool,
}

impl DevTimerFrame {
    fn asked_quiet(&mut self, now: Instant) {
        self.owed.get_or_insert(now);
        self.quiet = true;
    }
    fn stalled_again(&mut self, now: Instant) { self.owed = Some(now); }
    fn drawn(&mut self) { self.owed = None; }
    fn no_longer_quiet(&mut self) { self.quiet = false; }
    fn quiet(&self) -> bool { self.quiet }
    fn take_quiet(&mut self) -> bool { std::mem::take(&mut self.quiet) }
    fn stalled(&self, now: Instant) -> bool {
        self.owed.is_some_and(|asked| now >= asked + TIMER_FRAME_STALL)
    }
    fn wait(&self, due: Option<Instant>, now: Instant) -> Option<Instant> {
        match (due, self.owed) {
            (Some(due), Some(asked)) if due <= now => Some(asked + TIMER_FRAME_STALL),
            (due, _) => due,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Ev {
    AskedQuiet,
    StalledAgain,
    Drawn,
    NoLongerQuiet,
    TakeQuiet,
}

const ALPHABET: [Ev; 5] = [Ev::AskedQuiet, Ev::StalledAgain, Ev::Drawn, Ev::NoLongerQuiet, Ev::TakeQuiet];

/// Every sequence of up to `len` events over `ALPHABET`.
fn walk(len: usize, mut each: impl FnMut(&[Ev])) {
    fn go(seq: &mut Vec<Ev>, len: usize, each: &mut dyn FnMut(&[Ev])) {
        each(seq);
        if seq.len() == len { return; }
        for ev in ALPHABET {
            seq.push(ev);
            go(seq, len, each);
            seq.pop();
        }
    }
    go(&mut Vec::new(), len, &mut each);
}

/// Everything a host reads of the frame, at times on either side of each ask's stall bound.
fn observe(state: &TimerFrame, dev: &DevTimerFrame, base: Instant, seq: &[Ev]) {
    assert_eq!(state.quiet(), dev.quiet(), "quiet after {seq:?}");
    for later in 0..8u32 {
        let now = base + Duration::from_millis(100) * later + TIMER_FRAME_STALL * (later % 2);
        assert_eq!(state.stalled(now), dev.stalled(now), "stalled at +{later} after {seq:?}");
        for due in [None, Some(base), Some(now), Some(now + Duration::from_secs(9))] {
            assert_eq!(state.wait(due, now), dev.wait(due, now), "wait({due:?}) at +{later} after {seq:?}");
        }
    }
}

/// Each event lands at its own time, so a state that kept the wrong ask time shows in
/// `stalled` or `wait`; the two are compared after every event.
#[test]
fn a_timer_frame_steps_as_dev_s_owed_and_quiet_fields_did_on_every_sequence() {
    let base = crate::time::now();
    let mut cases = 0;
    walk(6, |seq| {
        cases += 1;
        let (mut state, mut dev) = (TimerFrame::default(), DevTimerFrame::default());
        observe(&state, &dev, base, seq);
        for (i, ev) in seq.iter().enumerate() {
            let now = base + Duration::from_millis(100) * (i as u32 + 1);
            match ev {
                Ev::AskedQuiet => { state.asked_quiet(now); dev.asked_quiet(now); }
                Ev::StalledAgain => { state.stalled_again(now); dev.stalled_again(now); }
                Ev::Drawn => { state.drawn(); dev.drawn(); }
                Ev::NoLongerQuiet => { state.no_longer_quiet(); dev.no_longer_quiet(); }
                Ev::TakeQuiet => assert_eq!(state.take_quiet(), dev.take_quiet(), "take_quiet at {i} of {seq:?}"),
            }
            observe(&state, &dev, base, &seq[..=i]);
        }
    });
    assert_eq!(cases, (0..=6u32).map(|n| 5usize.pow(n)).sum::<usize>(), "every sequence walked");
}

#[test]
fn a_quiet_ask_outlives_a_draw_that_returns_before_its_decision() {
    let now = crate::time::now();
    let mut frame = TimerFrame::default();
    frame.asked_quiet(now);
    assert_eq!(frame, TimerFrame::QuietPending { asked: now });
    frame.drawn();
    assert_eq!(frame, TimerFrame::QuietLatched, "nothing is owed, yet the next decision is still quiet");
    assert!(!frame.stalled(now + TIMER_FRAME_STALL));
    assert!(frame.take_quiet(), "the later frame decides quiet");
    assert_eq!(frame, TimerFrame::Idle);
    assert!(!frame.take_quiet(), "and only once");
}

#[test]
fn a_window_event_keeps_the_owed_frame_but_draws_it_in_full() {
    let now = crate::time::now();
    let mut frame = TimerFrame::default();
    frame.asked_quiet(now);
    super::step_timer_frame(&mut frame, TimerFrameEvent::NoLongerQuiet);
    assert_eq!(frame, TimerFrame::Owed { asked: now });
    assert!(frame.stalled(now + TIMER_FRAME_STALL), "the stall bound still runs from the first ask");
    frame.asked_quiet(now + Duration::from_millis(5));
    assert_eq!(frame, TimerFrame::QuietPending { asked: now }, "a later ask keeps the first ask's time");
}
