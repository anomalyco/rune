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
    /// **Zero idle wakeups:** while visible, this hook adds no wakeup deadline of its own. Once
    /// the window stops drawing, Rune schedules only the idle rest deadline (`10 s`, or `1 s`
    /// under low memory); if no earlier wakeup occurs and that deadline arrives first,
    /// [`Self::on_rest`] runs instead and `on_active_trim` does not fire. However, unrelated
    /// event-loop wakes during the pre-rest window (such as input or another window's animation)
    /// can still fire `on_active_trim` once if the 30 s sustained deadline has passed before rest
    /// is reached. Once the window reaches idle rest or goes unseen without further activity, zero
    /// timers or wakeups are scheduled and `on_active_trim` never fires. On web (`wasm32`),
    /// sustained covered wakes (such as background-tab SSE streaming while `document.hidden` or
    /// occluded) arm a 30 s trim timer so caches still sweep without waking
    /// `requestAnimationFrame` or the GPU; once covered wakes stop, one final sweep runs when the
    /// armed 30 s deadline arrives and the timer then disarms with zero further wakeups.
    /// Each active trim, idle rest, or unseen transition starts a fresh 30 s interval when drawing
    /// or covered activity resumes.
    ///
    /// **Ordering & scope:** runs on the UI thread inside an update transaction (under
    /// [`Self::turn_scope`], with panic recovery reporting [`crate::PanicPhase::Update`] when
    /// enabled) immediately after Rune trims its own unused runtime caches and before renderer
    /// warm-pool trimming and guarded heap trimming. Unlike [`Self::on_rest`], it does not invoke
    /// [`Self::layout_seed`]'s keeper. Return `true` only if state read by the view changed
    /// (normally `false`: returning `false` leaves the view clean, requests no redraw, and still
    /// flushes any [`Tx::wake_after`] or keyed wakes queued during the callback; returning `true`
    /// marks the view dirty and requests a redraw while the window is shown).
    ///
    /// **Multi-window apps:** rest state is tracked per window, so this hook is invoked per active
    /// window and is not deduplicated process-wide. Applications that share caches or scripting
    /// runtimes across multiple windows should deduplicate app-wide sweeps themselves (for example
    /// using [`Tx::clock`] and [`Tx::window_key`]) and leave full compaction or aggressive
    /// flushing to [`Self::on_rest`].
    ///
    /// **Supported hosts:** invoked for desktop primary and secondary windows (`App`,
    /// [`crate::WindowSpec`], and opt-in [`crate::SharedWindowSpec`]) and on web (`wasm32`) for
    /// primary apps, independent multi-canvas islands (`web::mount_island` / inline
    /// `App::canvas_id`), and in-canvas [`crate::WindowSpec`] secondary windows across visible
    /// drawing and sustained covered background wakes (shared-state `App::web_island` siblings
    /// share the primary app's state and do not register separate `on_active_trim` hooks).
    /// Overlays do not invoke `on_active_trim`, and on mobile and headless
    /// hosts that do not drive the rest state machine, this builder compiles cleanly and is never
    /// called.
    ///
    /// Calling `on_active_trim` again replaces any earlier `on_active_trim` hook on this `App`;
    /// call [`Self::clear_on_active_trim`] to remove it.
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
