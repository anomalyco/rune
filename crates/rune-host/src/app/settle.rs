//! Bounded headless `--settle` readiness hook (`App::settle_ready`).

use std::time::Duration;

use super::App;

/// Timeout and readiness predicate installed by [`App::settle_ready`].
#[doc(hidden)] pub type SettleReady<S> = (Duration, Box<dyn FnMut(&S) -> bool>);

impl<S: 'static> App<S> {
    /// Waits for app-managed background work (such as tile rendering, image decoding, or async
    /// loads) before each captured frame during a headless `--settle` run (`--snap`, `--tree`,
    /// `--video`, `--out`, `--strip`, or `--frames`), up to `timeout` per frame.
    ///
    /// At each captured frame, after layout callbacks settle, Rune checks `ready(&state)`. While it
    /// returns `false` and `timeout` has not elapsed, Rune drains queued
    /// [`AppHandle::update`](crate::AppHandle::update)s, runs zero-dt frames (so
    /// [`AppSpec::poll`](crate::AppSpec::poll) and layout callbacks run without advancing virtual
    /// time), and wakes immediately when a background thread calls
    /// [`AppHandle::update`](crate::AppHandle::update) or
    /// [`AppHandle::wake`](crate::AppHandle::wake), or [`Waker`](crate::Waker).
    ///
    /// If `timeout` expires while `ready` is still `false`, capture proceeds so headless CI
    /// cannot hang: `--tree` records `"settle": { "ready": false, "timedOut": true, "waitMs": ... }`,
    /// `--clip-out` records aggregate `"settle"` frame/timeout counts and wait durations, and
    /// stderr logs each timed-out frame plus an end-of-run timeout summary.
    /// Ignored when `--settle` is not passed and in windowed or web runs.
    ///
    /// When waiting on a [`Latest`](crate::Latest), check `!state.results.is_busy()` rather than
    /// `!state.results.is_pending()` so `--settle` also waits for
    /// [`AppSpec::poll`](crate::AppSpec::poll) to consume an already-landed answer with
    /// [`Latest::take`](crate::Latest::take) and rebuild the view.
    ///
    /// ```no_run
    /// use std::time::Duration;
    /// use rune::{App, AppSpec, el};
    ///
    /// struct Doc { pending_tiles: usize }
    /// let spec = AppSpec::new("Doc", (800.0, 600.0), || Doc { pending_tiles: 0 }, |_, _| el());
    /// App::new(spec)
    ///     .settle_ready(Duration::from_secs(5), |doc| doc.pending_tiles == 0)
    ///     .run();
    /// ```
    pub fn settle_ready(
        mut self,
        timeout: Duration,
        ready: impl FnMut(&S) -> bool + 'static,
    ) -> Self {
        self.settle_ready = Some((timeout, Box::new(ready)));
        self
    }
}
