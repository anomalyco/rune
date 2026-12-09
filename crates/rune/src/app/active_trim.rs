//! Periodic sustained-activity memory sweep hook (`App::on_active_trim`).

use crate::el::Tx;

use super::App;

impl<S: 'static> App<S> {
    /// Runs periodically while a window stays continuously active without reaching
    /// [`Self::on_rest`], piggybacking on Rune's existing 30 s sustained active trim cadence
    /// (`RestEffect::TrimUnused`).
    ///
    /// Unlike [`Self::on_rest`] (which fires after 10 s of zero redraws, 1 s while the system says
    /// memory is low, or when the window goes out of sight), continuously animating or streaming
    /// windows keep pushing the idle rest deadline out. This hook runs once every 30 s on an
    /// active loop wake so the app can run a short, bounded sweep over its own caches without
    /// spawning a background thread or adding a repeating timer.
    ///
    /// **Zero idle wakeups:** this hook adds no wakeup deadline of its own. Once the window stops
    /// drawing, it sleeps straight to its idle rest deadline; if that deadline arrives first,
    /// [`Self::on_rest`] runs instead and `on_active_trim` does not fire. While the window is idle
    /// or unseen, `on_active_trim` never fires and never wakes the event loop. Each active trim,
    /// idle rest, or unseen transition starts a fresh 30 s interval when drawing resumes.
    ///
    /// **Ordering & scope:** runs on the UI thread inside an update transaction (under
    /// [`Self::turn_scope`], with panic recovery reporting [`crate::PanicPhase::Update`] when
    /// enabled) immediately after Rune trims its own unused runtime caches and before renderer
    /// warm-pool trimming and guarded heap trimming. Unlike [`Self::on_rest`], it does not invoke
    /// [`Self::layout_seed`]'s keeper. Return `true` only if state read by the view changed
    /// (normally `false`: returning `false` leaves the view clean and requests no redraw;
    /// returning `true` marks the view dirty and requests a redraw while the window is shown).
    ///
    /// **Multi-window apps:** rest state is tracked per window, so this hook is invoked per active
    /// window and is not deduplicated process-wide. Applications that share caches or scripting
    /// runtimes across multiple windows should deduplicate app-wide sweeps themselves (for example
    /// using [`Tx::clock`] and [`Tx::window_key`]) and leave full compaction or aggressive
    /// flushing to [`Self::on_rest`].
    ///
    /// Calling `on_active_trim` again replaces any earlier `on_active_trim` hook on this `App`;
    /// call [`Self::clear_on_active_trim`] to remove it. On web (`wasm32`) and mobile/headless
    /// hosts that do not drive the desktop rest state machine, this builder compiles cleanly and
    /// is never called.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, Tx, el};
    ///
    /// #[derive(Default)]
    /// struct State {
    ///     cache: Vec<String>,
    /// }
    ///
    /// fn trim(s: &mut State, _tx: &mut Tx) -> bool {
    ///     if s.cache.len() > 64 {
    ///         s.cache.truncate(64);
    ///     }
    ///     false
    /// }
    ///
    /// let spec = AppSpec::new("Stream", (800.0, 600.0), State::default, |_, _| el());
    /// let _app = App::new(spec).on_active_trim(trim);
    /// ```
    pub fn on_active_trim(mut self, f: fn(&mut S, &mut Tx) -> bool) -> Self {
        self.on_active_trim = Some(f);
        self
    }

    /// Removes any [`Self::on_active_trim`] callback previously registered on this `App`.
    ///
    /// Calling this when no hook is registered is a no-op.
    pub fn clear_on_active_trim(mut self) -> Self {
        self.on_active_trim = None;
        self
    }
}
