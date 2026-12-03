//! `Runtime::update`, `update_if` and the shared commit path behind them.

use super::*;

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    /// Changes the state from outside any handler, for data another thread delivered
    /// (`AppHandle::update`). Runs now, so it works while no window shows; the next frame commits
    /// it with the motion `f` asked for.
    #[inline(always)]
    pub fn update(&mut self, f: impl FnOnce(&mut S, &mut Tx)) {
        let (core, mut app) = self.split_mut();
        let (mut one, stall) = core.begin_update(&app);
        if core.panic_recovery_enabled() {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(app.state, &mut one))) {
                Ok(()) => { core.finish_update(&mut app, stall, one, true, false); }
                Err(payload) => {
                    drop(one);
                    stall.end_named("an `update` closure");
                    core.handle_caught_panic(&mut app, crate::PanicPhase::Update, payload);
                }
            }
        } else {
            f(app.state, &mut one);
            core.finish_update(&mut app, stall, one, true, false);
        }
        self.drain_headless_shared_windows();
    }

    /// `update` for a change that may be no change: `f` returns whether it changed state the
    /// view reads, as `poll` does. Returns whether the last frame went out of date.
    #[inline(always)]
    pub fn update_if(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> bool {
        self.update_inner(f, false).0
    }

    /// `update_if` for an update a window drain runs, returning `(stale, minimize_order)`.
    #[inline(always)]
    pub(crate) fn update_if_ordered(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> (bool, Option<std::num::NonZeroU64>) {
        self.update_inner(f, true)
    }

    #[inline(always)]
    fn update_inner(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool, ordered: bool) -> (bool, Option<std::num::NonZeroU64>) {
        let (core, mut app) = self.split_mut();
        let (mut one, stall) = core.begin_update(&app);
        let out = if core.panic_recovery_enabled() {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(app.state, &mut one))) {
                Ok(changed) => core.finish_update(&mut app, stall, one, changed, ordered),
                Err(payload) => {
                    drop(one);
                    stall.end_named("an `update` closure");
                    core.handle_caught_panic(&mut app, crate::PanicPhase::Update, payload);
                    (true, None)
                }
            }
        } else {
            let changed = f(app.state, &mut one);
            core.finish_update(&mut app, stall, one, changed, ordered)
        };
        self.drain_headless_shared_windows();
        out
    }
}
