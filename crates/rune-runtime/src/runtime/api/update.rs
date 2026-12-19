//! `Runtime::update`, `update_if` and the shared commit path behind them.

use super::*;

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    /// Runs `f` inside `self.hooks.turn_scope` when configured and not already entered.
    ///
    /// Zero-cost when no turn scope is configured. Uses an unwind-safe guard so `leave` always
    /// runs with the exact key passed to `enter`, including after `recover_panics` catches a
    /// panic or when `f` unwinds.
    #[inline(always)]
    #[doc(hidden)] pub fn in_turn_scope<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        if self.hooks.turn_scope.is_none() || self.hooks.turn_scope_open {
            return f(self);
        }
        self.in_turn_scope_cold(f)
    }

    #[cold]
    fn in_turn_scope_cold<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let Some(scope) = self.hooks.turn_scope else {
            return f(self);
        };
        let key = self.core().window_key_rc();
        self.enter_turn_scope_hook(scope, key.as_deref());
        struct Guard<'a, S: 'static> {
            rt: &'a mut Runtime<S>,
            scope: TurnScope<S>,
            key: Option<Rc<str>>,
        }
        impl<S: 'static> Drop for Guard<'_, S> {
            fn drop(&mut self) {
                self.rt.hooks.turn_scope_open = false;
                self.rt.leave_turn_scope_hook(self.scope, self.key.as_deref());
            }
        }
        self.hooks.turn_scope_open = true;
        let guard = Guard { rt: self, scope, key };
        f(guard.rt)
    }

    fn enter_turn_scope_hook(&mut self, scope: TurnScope<S>, key: Option<&str>) {
        if self.core().panic_recovery_enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.core().panic_location_capture_enabled());
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                scope.enter(&mut self.state, key);
            }));
            if let Err(payload) = res {
                let (core, mut app) = self.split_mut();
                core.handle_caught_panic(&mut app, crate::PanicPhase::Update, payload);
            }
        } else {
            scope.enter(&mut self.state, key);
        }
    }

    fn leave_turn_scope_hook(&mut self, scope: TurnScope<S>, key: Option<&str>) {
        if self.core().panic_recovery_enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.core().panic_location_capture_enabled());
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                scope.leave(&mut self.state, key);
            }));
            if let Err(payload) = res {
                let (core, mut app) = self.split_mut();
                core.handle_caught_panic(&mut app, crate::PanicPhase::Update, payload);
            }
        } else {
            scope.leave(&mut self.state, key);
        }
    }

    /// Runs `f` with `self.split_mut()` inside [`Self::in_turn_scope`].
    #[inline(always)]
    #[doc(hidden)] pub fn with_scoped_driver<R>(
        &mut self,
        f: impl FnOnce(&mut RuntimeCore, &mut AppRefMut<'_, S>) -> R,
    ) -> R {
        self.in_turn_scope(|rt| {
            let (core, mut app) = rt.split_mut();
            f(core, &mut app)
        })
    }

    /// Changes the state from outside any handler, for data another thread delivered
    /// (`AppHandle::update`). Runs now, so it works while no window shows; the next frame commits
    /// it with the motion `f` asked for.
    #[inline(always)]
    pub fn update(&mut self, f: impl FnOnce(&mut S, &mut Tx)) {
        self.update_inner(|s, tx| { f(s, tx); true }, false);
    }

    /// Runs `f` against app state without marking the root `view()` dirty.
    ///
    /// Call [`RetainedRegion::invalidate`](crate::RetainedRegion::invalidate) or
    /// [`Tx::invalidate_region`](crate::Tx::invalidate_region) inside `f` so the next frame
    /// splices only the targeted retained region(s) (or automatically falls back to a full rebuild
    /// if bounds, focus/IME, or environment changed). Returns whether the window became stale.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    pub fn update_retained(&mut self, f: impl FnOnce(&mut S, &mut Tx)) -> bool {
        let mut ran_ok = false;
        let mut local_only = false;
        let stale = self
            .update_inner(
                |s, tx| {
                    f(s, tx);
                    local_only = tx.stays_local();
                    ran_ok = true;
                    false
                },
                false,
            )
            .0;
        if ran_ok && !self.core().commit.retained.has_pending_live() {
            self.with_scoped_driver(|core, app| {
                core.commit.dirty = true;
                core.commit.note_state_mutated();
                if !local_only {
                    app.notify_state_changed();
                }
                if !core.live_visible() {
                    core.drop_images();
                }
            });
            self.drain_headless_shared_windows();
            return true;
        }
        if ran_ok {
            self.core_mut().commit.note_retained_state_mutated();
        }
        stale
    }

    /// `update` for a change that may be no change: `f` returns whether it changed state the
    /// view reads, as `poll` does. Returns whether the last frame went out of date.
    #[inline(always)]
    pub fn update_if(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> bool {
        self.update_inner(f, false).0
    }

    /// `update_if` for an update a window drain runs, returning `(stale, minimize_order)`.
    #[inline(always)]
    #[doc(hidden)] pub fn update_if_ordered(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> (bool, Option<std::num::NonZeroU64>) {
        self.update_inner(f, true)
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn update_inner(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool, ordered: bool) -> (bool, Option<std::num::NonZeroU64>) {
        let out = self.with_scoped_driver(|core, app| {
            let _wd_phase = crate::runtime::watchdog::enter_phase(crate::runtime::watchdog::UiPhase::Update);
            let (mut one, stall) = core.begin_update(app);
            if core.panic_recovery_enabled() {
                let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(core.panic_location_capture_enabled());
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(app.state, &mut one))) {
                    Ok(changed) => core.finish_update(app, stall, one, changed, ordered),
                    Err(payload) => {
                        drop(one);
                        stall.end_named("an `update` closure");
                        core.handle_caught_panic(app, crate::PanicPhase::Update, payload);
                        (true, None)
                    }
                }
            } else {
                let changed = f(app.state, &mut one);
                core.finish_update(app, stall, one, changed, ordered)
            }
        });
        self.drain_headless_shared_windows();
        out
    }
}
