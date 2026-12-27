//! Runtime-side storage and transition dispatch for [`InputSource`] (`Cx::input_source`,
//! `Runtime::input_source`, `Runtime::set_input_source`, and `App::on_input_source_change`).

use std::rc::Rc;

use crate::runtime::{AppDriver, Runtime, RuntimeCore};
use crate::{InputSource, PanicPhase};

impl RuntimeCore {
    /// Current stored [`InputSource`] for this runtime ([`InputSource::UNKNOWN`] by default).
    #[inline]
    #[doc(hidden)] pub fn input_source(&self) -> InputSource {
        (*self.host.input_source).clone()
    }

    /// Whether this runtime wants live OS input-source monitoring (either
    /// `App::on_input_source_change` is registered or the last committed view read
    /// `Cx::input_source`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn wants_input_source_watch(&self) -> bool {
        self.host.has_on_input_source_change || self.host.input_source_read
    }

    /// Updates the stored [`InputSource`] (sanitized), bumping its memo generation and marking the
    /// view dirty only when the value changed and the last committed view (or a reused `memo` /
    /// `region`) read `Cx::input_source`. Returns whether the stored value changed.
    #[doc(hidden)] pub fn sync_input_source(&mut self, source: InputSource) -> bool {
        let clean = source.sanitized();
        if *self.host.input_source == clean {
            return false;
        }
        self.host.input_source = Rc::new(clean);
        self.host
            .input_source_gen
            .set(self.host.input_source_gen.get().wrapping_add(1));
        if self.host.input_source_read {
            self.commit.dirty = true;
        }
        true
    }

    fn invoke_on_input_source_change(&mut self, app: &mut dyn AppDriver, source: InputSource) {
        if !app.has_on_input_source_change() || self.is_panicked() {
            return;
        }
        let (mut one, stall) = self.begin_update(app);
        if self.panic_recovery_enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(
                self.panic_location_capture_enabled(),
            );
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                app.on_input_source_change(source, &mut one);
            })) {
                Ok(()) => {
                    self.finish_update(app, stall, one, true, false);
                }
                Err(payload) => {
                    drop(one);
                    stall.end_named("on_input_source_change");
                    self.handle_caught_panic(app, PanicPhase::Handler, payload);
                }
            }
        } else {
            app.on_input_source_change(source, &mut one);
            self.finish_update(app, stall, one, true, false);
        }
    }

    /// Updates the stored [`InputSource`] (sanitized) and, on a real transition, marks the view
    /// dirty if `Cx::input_source` was read and invokes `App::on_input_source_change` if
    /// registered. Returns whether the stored snapshot changed.
    #[doc(hidden)] pub fn set_input_source(
        &mut self,
        app: &mut dyn AppDriver,
        source: InputSource,
    ) -> bool {
        if !self.sync_input_source(source) {
            return false;
        }
        let current = (*self.host.input_source).clone();
        self.invoke_on_input_source_change(app, current);
        true
    }

    /// Applies a deduplicated desktop `InputSourceWatch` snapshot tagged with monotonic
    /// `watch_gen`. Returns `true` when the stored snapshot changed.
    #[doc(hidden)] pub fn apply_input_source_watch_snapshot(
        &mut self,
        app: &mut dyn AppDriver,
        source: &InputSource,
        watch_gen: u64,
    ) -> bool {
        if watch_gen == 0 {
            return self.set_input_source(app, source.clone());
        }
        if watch_gen <= self.host.last_input_source_watch_gen {
            return false;
        }
        self.host.last_input_source_watch_gen = watch_gen;
        if *self.host.input_source == *source {
            return false;
        }
        self.set_input_source(app, source.clone())
    }
}

impl<S: 'static> Runtime<S> {
    /// Current active OS keyboard input source and IME conversion mode snapshot, matching
    /// [`Cx::input_source`](crate::Cx::input_source). Defaults to
    /// [`InputSource::UNKNOWN`](crate::InputSource::UNKNOWN) until a platform monitor reports or
    /// headless tests call [`Self::set_input_source`].
    #[inline]
    pub fn input_source(&self) -> InputSource {
        self.core().input_source()
    }

    /// Sets the host [`InputSource`](crate::InputSource) for
    /// [`Cx::input_source`](crate::Cx::input_source) and [`Self::input_source`], marking
    /// views/memos dirty when read and firing `App::on_input_source_change` strictly on real
    /// sanitized transitions. Returns whether the stored snapshot changed.
    #[inline(always)]
    pub fn set_input_source(&mut self, source: InputSource) -> bool {
        self.set_input_source_all(source)
    }

    /// Broadcasts [`Runtime::set_input_source`] across the primary runtime and every attached
    /// headless secondary window, returning whether any window's stored snapshot changed.
    #[inline(always)]
    #[doc(hidden)] pub fn set_input_source_all(&mut self, source: InputSource) -> bool {
        if let Some(shared) = self.hooks.shared_windows.take() {
            return shared.set_input_source_all(self, source);
        }
        if self.window_closed() {
            self.core_mut().sync_input_source(source)
        } else {
            self.with_scoped_driver(|core, app| core.set_input_source(app, source))
        }
    }
}
