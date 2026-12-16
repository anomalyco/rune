//! Startup spans: opt-in begin/end timing for the steps a window takes after its first frame
//! (the app's `on_ready`, each OS hook, the GPU's start and hand-over, the first input). A launch
//! mark says when a step was reached; a span says how long it held the thread.
//!
//! Off by default. `RUNE_STARTUP_SPANS=1`, or [`record_spans`] at the start of `main`, turns
//! them on. Off, a timed step pays two relaxed atomic loads: no clock read, lock or allocation.
//!
//! A span is two launch marks, `<step>.begin` and `<step>.end`, so it lands wherever [`marks()`]
//! goes (a launch trace's `marks_ns`), and [`spans`] pairs them. As with every mark, the first
//! time a step is reached wins: the spans are the first window's, the cold launch's. An outcome
//! (installed, skipped, failed, deferred) is a note under the step's name ([`span_note`]).
//!
//! Rune records them on Windows; the Linux hand-over shares the warm-frame copy and the
//! `GpuReady` wake, so those spans show there too.
//!
//! [`marks()`]: super::marks

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

use super::{book, mark, mark_at, note, with_local};
use crate::time::Instant;

const UNSET: u8 = 0;
const OFF: u8 = 1;
const ON: u8 = 2;

static SPANS: AtomicU8 = AtomicU8::new(UNSET);
static FIRST_INPUT: AtomicBool = AtomicBool::new(false);

/// Records startup spans in this process from now on, as `RUNE_STARTUP_SPANS=1` does.
pub fn record_spans() {
    if with_local(|s| s.spans = true).is_some() {
        return;
    }
    SPANS.store(ON, Ordering::Relaxed);
}

/// Whether startup spans are recorded: [`record_spans`] or `RUNE_STARTUP_SPANS=1`. The
/// environment is read once; after that this is two relaxed atomic loads.
#[inline]
pub fn spans_on() -> bool {
    if let Some(on) = with_local(|s| s.spans) {
        return on;
    }
    match SPANS.load(Ordering::Relaxed) {
        ON => true,
        OFF => false,
        _ => spans_from_env(),
    }
}

#[cold]
#[inline(never)]
fn spans_from_env() -> bool {
    let read = if crate::env::flag("RUNE_STARTUP_SPANS") {
        ON
    } else {
        OFF
    };
    // `record_spans` may have run meanwhile: it wins.
    match SPANS.compare_exchange(UNSET, read, Ordering::Relaxed, Ordering::Relaxed) {
        Ok(_) => read == ON,
        Err(now) => now == ON,
    }
}

/// The start of a span: now while spans are on ([`spans_on`]), else `None` without reading the
/// clock.
#[inline]
#[must_use = "pass the start to `span_end`"]
pub fn span_start() -> Option<Instant> {
    if spans_on() {
        Some(crate::time::now())
    } else {
        None
    }
}

/// Ends the span started at `begin` ([`span_start`]): marks `names.0` (`<step>.begin`) at `begin`
/// and `names.1` (`<step>.end`) now. Nothing when `begin` is `None`. The names are picked at the
/// end, so a step can name its span after how it went.
pub fn span_end(begin: Option<Instant>, names: (&'static str, &'static str)) {
    let Some(begin) = begin else { return };
    mark_at(names.0, begin);
    mark(names.1);
}

/// Runs `step`, timed as a span (`names`: `<step>.begin`, `<step>.end`) while spans are on.
#[inline]
pub fn timed<T>(names: (&'static str, &'static str), step: impl FnOnce() -> T) -> T {
    let begin = span_start();
    let out = step();
    span_end(begin, names);
    out
}

/// Notes how a step went (`installed`, `skipped`, `failed`, ...) under `key`, while spans are on.
#[inline]
pub fn span_note(key: &'static str, value: &'static str) {
    if spans_on() {
        note(key, value);
    }
}

/// For a step that repeats (a wake that comes more than once): the first of `slots` not yet
/// reached, by its `.begin` name. `None` once all are, or while spans are off.
pub fn next_span(
    slots: &'static [(&'static str, &'static str)],
) -> Option<(&'static str, &'static str)> {
    if !spans_on() {
        return None;
    }
    let free = |marks: &[(&'static str, Instant)]| {
        slots
            .iter()
            .copied()
            .find(|(begin, _)| !marks.iter().any(|(n, _)| n == begin))
    };
    if let Some(found) = with_local(|s| free(s.book.marks.as_slice())) {
        return found;
    }
    free(book().marks.as_slice())
}

/// The launch's first input a person gave (`kind`: `key`, `press`, `wheel`, `touch`, `gesture`,
/// `touchpad` (a Direct Manipulation contact) or `drop`), as the window dispatches it: `startup.input.first`, and its kind as a note of the
/// same name. Pointer moves and modifier syncs a window gets as it shows don't count. Only while
/// spans are on.
pub fn first_input(kind: &'static str) {
    if !spans_on() {
        return;
    }
    let first = with_local(|s| !std::mem::replace(&mut s.first_input, true))
        .unwrap_or_else(|| !FIRST_INPUT.swap(true, Ordering::Relaxed));
    if first {
        mark("startup.input.first");
        note("startup.input.first", kind);
    }
}

/// A step's span: from its `<name>.begin` mark to its `<name>.end` mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    /// The step, without `.begin` / `.end`.
    pub name: &'static str,
    /// When the step began (`<name>.begin`).
    pub begin: Instant,
    /// When it ended (`<name>.end`).
    pub end: Instant,
}

impl Span {
    /// How long the step took.
    pub fn duration(&self) -> Duration {
        self.end.saturating_duration_since(self.begin)
    }

    /// Whether `at` falls within the span: a mark reached during the step.
    pub fn contains(&self, at: Instant) -> bool {
        self.begin <= at && at <= self.end
    }
}

/// Every span so far ([`pair_spans`] over [`marks()`](super::marks)), in the order they began.
pub fn spans() -> Vec<Span> {
    pair_spans(&super::marks())
}

/// Pairs each `<step>.begin` mark in `marks` with its `<step>.end` mark, in the order they began
/// (then ended, then by name). A begin without an end is left out.
pub fn pair_spans(marks: &[(&'static str, Instant)]) -> Vec<Span> {
    let mut out: Vec<Span> = marks
        .iter()
        .filter_map(|&(name, begin)| {
            let step = name.strip_suffix(".begin")?;
            let end = marks
                .iter()
                .find(|(n, _)| n.strip_suffix(".end") == Some(step))?
                .1;
            Some(Span {
                name: step,
                begin,
                end,
            })
        })
        .collect();
    crate::sort::small_sort_unstable_by(&mut out, |a, b| {
        a.begin
            .cmp(&b.begin)
            .then(a.end.cmp(&b.end))
            .then(a.name.cmp(b.name))
            .is_lt()
    });
    out
}

#[cfg(test)]
#[path = "spans_tests.rs"]
mod tests;
