//! `Runtime::update`, `update_if` and the shared commit path behind them.

use super::*;

struct TurnScopeGuard<'a, S: 'static> {
    rt: &'a mut Runtime<S>,
    scope: TurnScope<S>,
    key: Option<Rc<str>>,
}

impl<S: 'static> Drop for TurnScopeGuard<'_, S> {
    #[cold]
    #[inline(never)]
    fn drop(&mut self) {
        self.rt.hooks.turn_scope_open = false;
        self.rt
            .run_turn_scope_hook(self.scope, self.key.as_deref(), false);
    }
}

trait TurnScopeHook {
    fn invoke(&mut self);
    fn driver_mut(&mut self) -> &mut dyn AppDriver;
}

struct RuntimeTurnScopeHook<'a, 'b, 'k, S: 'static> {
    app: &'a mut AppRefMut<'b, S>,
    scope: TurnScope<S>,
    key: Option<&'k str>,
    enter: bool,
}

impl<S: 'static> TurnScopeHook for RuntimeTurnScopeHook<'_, '_, '_, S> {
    fn invoke(&mut self) {
        if self.enter {
            self.scope.enter(self.app.state, self.key);
        } else {
            self.scope.leave(self.app.state, self.key);
        }
    }

    fn driver_mut(&mut self) -> &mut dyn AppDriver {
        self.app
    }
}

impl RuntimeCore {
    #[cold]
    #[inline(never)]
    fn run_caught_turn_scope_hook(&mut self, hook: &mut dyn TurnScopeHook) {
        if self.panic_recovery_enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(
                self.panic_location_capture_enabled(),
            );
            let mut payload = crate::runtime::shared_state::catch_unwind_erased(&mut || {
                hook.invoke();
            });
            if payload.is_some() {
                crate::runtime::shared_state::report_caught_update_panic(
                    self,
                    hook.driver_mut(),
                    &mut payload,
                );
            }
        } else {
            hook.invoke();
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn run_turn_scope_hook<S: 'static>(
        &mut self,
        app: &mut AppRefMut<'_, S>,
        scope: TurnScope<S>,
        key: Option<&str>,
        enter: bool,
    ) {
        self.run_caught_turn_scope_hook(&mut RuntimeTurnScopeHook {
            app,
            scope,
            key,
            enter,
        });
    }
}

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    /// Runs `f` inside `self.hooks.turn_scope` when configured and not already entered.
    ///
    /// Zero-cost when no turn scope is configured. Uses an unwind-safe guard so `leave` always
    /// runs with the exact key passed to `enter`, including after `recover_panics` catches a
    /// panic or when `f` unwinds.
    #[inline(always)]
    #[doc(hidden)]
    pub fn in_turn_scope<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        if self.hooks.turn_scope.is_none() || self.hooks.turn_scope_open {
            return f(self);
        }
        let guard = self.enter_turn_scope_guard_cold();
        f(guard.rt)
    }

    #[cold]
    #[inline(never)]
    fn enter_turn_scope_guard_cold(&mut self) -> TurnScopeGuard<'_, S> {
        let Some(scope) = self.hooks.turn_scope else {
            unreachable!("enter_turn_scope_guard_cold requires an active turn_scope");
        };
        let key = self.core().window_key_rc();
        self.run_turn_scope_hook(scope, key.as_deref(), true);
        self.hooks.turn_scope_open = true;
        TurnScopeGuard {
            rt: self,
            scope,
            key,
        }
    }

    #[cold]
    #[inline(never)]
    fn run_turn_scope_hook(&mut self, scope: TurnScope<S>, key: Option<&str>, enter: bool) {
        let (core, mut app) = self.split_mut();
        core.run_turn_scope_hook(&mut app, scope, key, enter);
    }

    /// Runs `f` with `self.split_mut()` inside [`Self::in_turn_scope`].
    #[inline(always)]
    #[doc(hidden)]
    pub fn with_scoped_driver<R>(
        &mut self,
        f: impl FnOnce(&mut RuntimeCore, &mut AppRefMut<'_, S>) -> R,
    ) -> R {
        self.in_turn_scope(|rt| {
            let (core, mut app) = rt.split_mut();
            f(core, &mut app)
        })
    }

    /// Runs `f` with an erased [`AppDriver`] inside [`Self::in_turn_scope`], keeping the
    /// `TurnScopeGuard` unwind pad and driver coercion out of monomorphized callers.
    #[inline(never)]
    pub(crate) fn run_scoped_driver_dyn(
        &mut self,
        f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver),
    ) {
        self.with_scoped_driver(|core, app| f(core, app));
    }

    /// Changes the state from outside any handler, for data another thread delivered
    /// (`AppHandle::update`). Runs now, so it works while no window shows; the next frame commits
    /// it with the motion `f` asked for.
    #[inline]
    pub fn update(&mut self, f: impl FnOnce(&mut S, &mut Tx)) {
        let mut f = Some(f);
        self.update_inner_dyn(
            &mut |s, tx| {
                if let Some(f) = f.take() {
                    f(s, tx);
                    true
                } else {
                    false
                }
            },
            false,
        );
    }

    /// Runs `f` against app state without marking the root `view()` dirty.
    ///
    /// Call [`RetainedRegion::invalidate`](crate::RetainedRegion::invalidate) or
    /// [`Tx::invalidate_region`](crate::Tx::invalidate_region) inside `f` so the next frame
    /// splices only the targeted retained region(s) (or automatically falls back to a full rebuild
    /// if bounds, focus/IME, or environment changed). Returns whether the window became stale.
    #[inline]
    pub fn update_retained(&mut self, f: impl FnOnce(&mut S, &mut Tx)) -> bool {
        let mut f = Some(f);
        self.update_retained_dyn(&mut |s, tx| {
            if let Some(f) = f.take() {
                f(s, tx);
            }
        })
    }

    #[inline(never)]
    fn update_retained_dyn(&mut self, f: &mut dyn FnMut(&mut S, &mut Tx)) -> bool {
        let mut ran_ok = false;
        let mut local_only = false;
        let stale = self
            .update_inner_dyn(
                &mut |s, tx| {
                    f(s, tx);
                    local_only = tx.stays_local();
                    ran_ok = true;
                    false
                },
                false,
            )
            .0;
        if ran_ok && !self.core().commit.retained.has_pending_live() {
            self.run_scoped_driver_dyn(&mut |core, app| {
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
    #[inline]
    pub fn update_if(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> bool {
        let mut f = Some(f);
        self.update_inner_dyn(&mut |s, tx| f.take().is_some_and(|f| f(s, tx)), false)
            .0
    }

    /// `update_if` for an update a window drain runs, returning `(stale, minimize_order)`.
    #[inline]
    #[doc(hidden)]
    pub fn update_if_ordered(
        &mut self,
        f: impl FnOnce(&mut S, &mut Tx) -> bool,
    ) -> (bool, Option<std::num::NonZeroU64>) {
        let mut f = Some(f);
        self.update_inner_dyn(&mut |s, tx| f.take().is_some_and(|f| f(s, tx)), true)
    }

    #[inline(never)]
    fn update_inner_dyn(
        &mut self,
        f: &mut dyn FnMut(&mut S, &mut Tx) -> bool,
        ordered: bool,
    ) -> (bool, Option<std::num::NonZeroU64>) {
        let out = self.with_scoped_driver(|core, app| {
            crate::runtime::shared_state::update_app_unscoped_dyn(core, app, f, ordered)
        });
        self.drain_headless_shared_windows();
        out
    }
}
