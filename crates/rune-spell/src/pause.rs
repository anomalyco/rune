//! When a field marks the misspelled word its caret is in, as Chromium's idle spell checker
//! does (`idle_spell_check_controller.cc`, `hot_mode_spell_check_requester.cc`): while the caret
//! stands where typing left it, the word it's in waits (`CurrentWordIfTypingInPartialWord`);
//! the full check that marks it runs a second after the typing stops (`kColdModeTimerInterval`).
//! Moving the caret without typing checks the word it leaves at once, as the selection change
//! does.

/// From the last keystroke to the check that marks the word being typed.
pub(crate) const PAUSE: f64 = 1.0;

use rune_core::machine::{Attempt, Seq};

/// The focused field's word at the caret.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Pause {
    /// The caret at byte `caret` is where typing left it; its word shows unmarked until `until`
    /// (the runtime clock, seconds). `attempt` fences scheduled wakes for this typing pause.
    Typing { attempt: Attempt, caret: usize, until: f64 },
    /// Every misspelled word shows marked.
    Settled,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Event {
    /// The text changed under the caret, now at byte `caret`.
    Typed { caret: usize, now: f64 },
    /// The caret moved, or a range was selected, with no typing.
    CaretMoved,
    /// The clock reached `now` for a scheduled wake belonging to `attempt`.
    Tick { attempt: Attempt, now: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Effect {
    /// Wake the runtime at `at` (the runtime clock) for `attempt` to end the pause.
    WakeAt { attempt: Attempt, at: f64 },
    /// The word at the caret now shows its mark: draw again.
    Redraw,
}

pub(crate) fn step(seq: &mut Seq, state: Pause, event: Event) -> (Pause, Option<Effect>) {
    match (state, event) {
        (prev, Event::Typed { caret, now }) => {
            let until = now + PAUSE;
            if !now.is_finite() || !until.is_finite() {
                let effect = matches!(prev, Pause::Typing { .. }).then_some(Effect::Redraw);
                return (Pause::Settled, effect);
            }
            let attempt = seq.next();
            (Pause::Typing { attempt, caret, until }, Some(Effect::WakeAt { attempt, at: until }))
        }
        (Pause::Typing { .. }, Event::CaretMoved) => (Pause::Settled, Some(Effect::Redraw)),
        (Pause::Typing { attempt, until, .. }, Event::Tick { attempt: a, now })
            if attempt == a && now.is_finite() && now >= until =>
        {
            (Pause::Settled, Some(Effect::Redraw))
        }
        (state, _) => (state, None),
    }
}

/// The byte whose word waits unmarked: the caret, while typing has it.
pub(crate) fn waiting(state: Pause) -> Option<usize> {
    match state {
        Pause::Typing { caret, .. } => Some(caret),
        Pause::Settled => None,
    }
}

/// What the runtime last saw of the focused spellchecked field: its path, text (hashed) and
/// selection, the machine, and a wake the paint asked for, which the next frame schedules.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct Watch {
    path: String,
    text: u64,
    range: (usize, usize),
    seq: Seq,
    pause: Pause,
    #[doc(hidden)]
    pub wake: Option<f64>,
    /// Pending wake `(attempt, at)` matching `wake`, cleared when `CaretMoved` or expiry settles
    /// the pause so a stale wake is never handed to the runtime.
    pending_wake: Option<(Attempt, f64)>,
    /// The checker thread's deliveries it has drawn (`super::arrivals`).
    seen: u64,
}

impl Watch {
    /// A field just focused: settled, as the selection change that focuses it checks it.
    fn focused(path: String, text: u64, range: (usize, usize)) -> Watch {
        Watch {
            path,
            text,
            range,
            seq: Seq::default(),
            pause: Pause::Settled,
            wake: None,
            pending_wake: None,
            seen: super::arrivals(),
        }
    }
}

/// Steps the focused field `path`'s machine by what changed since the last paint, and returns
/// the byte whose word waits unmarked. A field just focused starts settled, as the selection
/// change that focuses it checks it.
#[doc(hidden)]
pub fn observe(watch: &mut Option<Watch>, path: &str, text: &str, range: (usize, usize), now: f64) -> Option<usize> {
    let hash = {
        use std::hash::{Hash, Hasher};
        let mut h = rune_core::fx::FxHasher::default();
        text.hash(&mut h);
        h.finish()
    };
    let w = match watch {
        Some(w) if w.path == path => w,
        Some(w) => {
            // Focus moved to another field: reuse the old path's buffer rather than a new one.
            let mut buf = std::mem::take(&mut w.path);
            path.clone_into(&mut buf);
            *w = Watch::focused(buf, hash, range);
            w
        }
        None => watch.insert(Watch::focused(path.to_owned(), hash, range)),
    };
    let event = if w.text != hash {
        Some(Event::Typed { caret: range.1, now })
    } else if w.range != range {
        Some(Event::CaretMoved)
    } else {
        None
    };
    (w.text, w.range) = (hash, range);
    if let Some(e) = event {
        let (next, effect) = step(&mut w.seq, w.pause, e);
        w.pause = next;
        match effect {
            Some(Effect::WakeAt { attempt, at }) => {
                w.pending_wake = Some((attempt, at));
                w.wake = Some(at);
            }
            Some(Effect::Redraw) => {
                w.pending_wake = None;
                w.wake = None;
            }
            None => {}
        }
    }
    waiting(w.pause).filter(|_| range.0 == range.1)
}

/// The frame's turn: hands over the wake the paint asked for, and ends a pause that's due.
/// Returns whether the field must draw again: also when the checker thread brought words back.
#[doc(hidden)]
pub fn tick(watch: &mut Option<Watch>, now: f64) -> (Option<f64>, bool) {
    let Some(w) = watch else { return (None, false) };
    let arrived = super::arrivals();
    let fresh = std::mem::replace(&mut w.seen, arrived) != arrived;
    if !now.is_finite() {
        return (None, fresh);
    }
    let (wake, redraw) = match w.pause {
        Pause::Typing { attempt, .. } => {
            let (next, effect) = step(&mut w.seq, w.pause, Event::Tick { attempt, now });
            w.pause = next;
            if effect == Some(Effect::Redraw) {
                w.pending_wake = None;
                w.wake = None;
                (None, true)
            } else {
                let wake = w
                    .pending_wake
                    .take()
                    .filter(|&(a, _)| a == attempt)
                    .map(|(_, at)| at);
                w.wake = None;
                (wake, false)
            }
        }
        Pause::Settled => {
            w.pending_wake = None;
            w.wake = None;
            (None, false)
        }
    };
    (wake, redraw || fresh)
}

/// The caret byte waiting unmarked during an active typing pause on `path` with collapsed
/// `range`, without mutating `watch`. Returns `None` when settled, on another field, or when
/// `range` is non-empty.
#[doc(hidden)]
pub fn waiting_for(watch: Option<&Watch>, path: &str, range: (usize, usize)) -> Option<usize> {
    if range.0 != range.1 {
        return None;
    }
    let w = watch.filter(|w| w.path == path)?;
    waiting(w.pause)
}

/// Compact O(1) signature of any active typing pause in `watch` (`0` when settled or absent),
/// so accessibility stamps detect when the pause starts, moves, or expires.
#[doc(hidden)]
pub fn state_sig(watch: Option<&Watch>) -> u64 {
    let Some(w) = watch else { return 0 };
    let Some(caret) = waiting(w.pause) else { return 0 };
    use std::hash::{Hash, Hasher};
    let mut h = rune_core::fx::FxHasher::default();
    (&w.path, caret).hash(&mut h);
    h.finish().max(1)
}
