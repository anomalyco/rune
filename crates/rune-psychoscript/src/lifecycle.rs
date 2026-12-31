//! VM swap, hot-reload state transfer, spare-VM prewarm/disposal, and idle host-buffer trimming
//! for [`crate::script::Inner`].

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use rune_core::fx::FxHashSet;

use crate::bridge::{Session, Val};
use crate::options::{LogLevel, LogLine, Reload, Shadows};
use crate::script::{Inner, Script};
use crate::sources::Compiled;
use crate::task::{self, Sched};
use crate::ui::host::HostNode;
use crate::ui::{ColorCache, Env, Palette, Templates};
use crate::vm::{Base, Setup, Vm, export_fn_in_ctx};
use crate::workers::Shared;
use crate::{Data, ErrorKind, ScriptError};

/// Scheduler clock mode and lazy-sync state for [`Inner`].
#[derive(Clone, Copy)]
pub(crate) enum ClockSync {
    /// Default wall-interpolated mode; `Sched` matches `Inner::clock`.
    WallClean,
    /// Default wall-interpolated mode; `Inner::clock` was updated at `at` and awaits sync to `Sched`.
    WallDirty { at: rune::time::Instant },
    /// Authoritative host-clock mode; `Sched` matches `Inner::clock`.
    HostClean,
    /// Authoritative host-clock mode; `Inner::clock` awaits sync to `Sched`.
    HostDirty,
}

impl ClockSync {
    pub(crate) fn is_host(self) -> bool {
        matches!(self, Self::HostClean | Self::HostDirty)
    }
}

impl Script {
    /// Earliest scheduled JS timer or live deferred-task deadline on this script's frame clock
    /// (in seconds), or `None` when no finite timer or live deferred task is pending.
    ///
    /// A returned value `<=` the current frame clock means a timer or live deferred task is due
    /// immediately. Asynchronous host-job completions (`Host::async_function`) are not reported
    /// here; they signal readiness via [`Script::set_waker`].
    #[must_use]
    pub fn next_deadline(&self) -> Option<f64> {
        let due = self.inner.deadline.get();
        due.is_finite().then_some(due)
    }

    /// Sets this script's frame clock to `now` (in seconds) and switches its scheduler into
    /// authoritative host-clock mode without running JS callbacks.
    ///
    /// By default, the scheduler interpolates real monotonic elapsed time since the most recent
    /// [`Script::poll`] so live windows that stop polling while idle still schedule timers from
    /// the current frame time. Once `set_frame_clock` is called, `task.delay`, `task.wait`,
    /// `setTimeout`, `setInterval`, [`Script::poll`], and subsequent VM reloads use host-supplied
    /// frame clock values verbatim with zero wall-time interpolation (for paused/off-screen VMs
    /// that stop polling or require deterministic virtual timestamps). Non-finite values are
    /// ignored.
    pub fn set_frame_clock(&self, now: f64) {
        if !now.is_finite() {
            return;
        }
        self.inner.set_frame_clock(now);
    }

    /// The most recent compile, swap, or dry-render error from a manual or watched reload, or
    /// `None` if no reload has failed since the last successful reload.
    ///
    /// Unlike [`Script::error`], this stays populated while the previous healthy VM continues
    /// running so hosts can render a non-blocking reload-error banner.
    #[must_use]
    pub fn last_reload_error(&self) -> Option<ScriptError> {
        self.inner.last_reload_error.borrow().clone()
    }

    /// Recompiles `sources` and swaps the VM without running `saveHotState()` or
    /// `loadHotState(state)`, allowing recovery from incompatible hot state.
    pub fn reload_cold(&self, sources: crate::sources::Sources) -> Result<Reload, ScriptError> {
        let start = rune::time::now();
        let compiled = sources
            .compile()
            .inspect_err(|e| self.inner.note_reload_error(e))?;
        let compile = start.elapsed();
        let mut report = self
            .inner
            .swap_private_with(compiled, false)
            .inspect_err(|e| self.inner.note_reload_error(e))?;
        report.compile = compile;
        *self.inner.sources.borrow_mut() = sources;
        self.inner.note_reload(report);
        Ok(report)
    }
}

impl Inner {
    pub(crate) fn set_frame_clock(&self, now: f64) {
        self.clock.set(now);
        let synced = self
            .vm
            .try_borrow()
            .ok()
            .and_then(|vm| vm.clone())
            .and_then(|vm| {
                let session = vm.session.try_borrow().ok()?;
                session.try_with_user_data_mut::<Sched, _>(|s| s.set_host_clock(now))
            })
            .is_some();
        self.clock_sync.set(if synced {
            ClockSync::HostClean
        } else {
            ClockSync::HostDirty
        });
    }

    pub(crate) fn sync_sched_clock(&self, session: &mut Session) {
        match self.clock_sync.get() {
            ClockSync::WallClean | ClockSync::HostClean => {}
            ClockSync::WallDirty { at } => {
                self.clock_sync.set(ClockSync::WallClean);
                let clock = self.clock.get();
                session.with_user_data_mut::<Sched, _>(|s| s.set_clock_at(clock, at));
            }
            ClockSync::HostDirty => {
                self.clock_sync.set(ClockSync::HostClean);
                let clock = self.clock.get();
                session.with_user_data_mut::<Sched, _>(|s| s.set_host_clock(clock));
            }
        }
    }

    pub(crate) fn note_schedule(&self, vm: &Vm) {
        if self
            .vm
            .try_borrow()
            .ok()
            .and_then(|v| v.as_ref().map(|cur| cur.id))
            != Some(vm.id)
        {
            return;
        }
        let Ok(session) = vm.session.try_borrow() else {
            return;
        };
        let Some((changed, deadline, has_defers, has_live_defers)) =
            session.try_with_user_data_mut::<Sched, _>(|s| {
                (
                    s.take_changed(),
                    s.next_deadline(),
                    s.has_defers(),
                    s.has_live_defers(),
                )
            })
        else {
            return;
        };
        self.deadline.set(if has_live_defers {
            self.clock.get()
        } else {
            deadline.unwrap_or(f64::INFINITY)
        });
        if changed || has_defers {
            self.shared.mark();
            self.shared.wake();
        }
    }

    pub(crate) fn env(
        &self,
        vm: &Vm,
        surface: Rc<str>,
        dark: bool,
        reduced_motion: bool,
        event_tag: Option<u64>,
    ) -> Rc<Env> {
        let cached = vm
            .env_cache
            .try_borrow_mut()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(mut cached) = cached
            && let Some(env) = Rc::get_mut(&mut cached)
        {
            env.render = crate::ui::next_render();
            env.salt = self.salt.get();
            env.version = self.version.get();
            env.dark = dark;
            env.reduced_motion = reduced_motion;
            env.event_tag = event_tag;
            env.memo_failed.set(false);
            // Clone any replacement Rc under the RefCell borrow and drop the old Rc afterward
            // so a custom Drop implementation cannot re-enter `RefCell::borrow_mut`.
            let next_palette = {
                let palette_ref = self.palette.borrow();
                let palette: &Palette = &palette_ref;
                (!Rc::ptr_eq(&env.palette, palette)).then(|| Rc::clone(palette))
            };
            if let Some(palette) = next_palette {
                env.palette = palette;
            }
            let next_shadows = {
                let shadows_ref = self.shadows.borrow();
                let shadows: Option<&Shadows> = shadows_ref.as_ref();
                let same_shadows = match (env.shadows.as_ref(), shadows) {
                    (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                };
                (!same_shadows).then(|| shadows.cloned())
            };
            if let Some(shadows) = next_shadows {
                env.shadows = shadows;
            }
            env.surface = surface;
            env.list_seq.set(0);
            env.each_seq.set(0);
            env.scroll_seq.set(0);
            env.text_color.set(None);
            *env.recording.get_mut() = None;
            return cached;
        }
        Rc::new(Env {
            script: self.weak.clone(),
            vm: vm.id,
            render: crate::ui::next_render(),
            salt: self.salt.get(),
            version: self.version.get(),
            dark,
            reduced_motion,
            event_tag,
            strict_props: self.options.strict_props,
            memo_failed: Cell::new(false),
            palette: self.palette.borrow().clone(),
            shadows: self.shadows.borrow().clone(),
            scroll_wrap: self.options.scroll_wrap.clone(),
            text: self.options.text,
            weights: self.options.weights,
            prefix: self.prefix.clone(),
            surface,
            list_seq: Cell::new(0),
            each_seq: Cell::new(0),
            scroll_seq: Cell::new(0),
            nodes: self.nodes.clone(),
            warned: self.warned.clone(),
            colors: vm.colors.clone(),
            text_color: Cell::new(None),
            templates: vm.templates.clone(),
            recording: RefCell::new(None),
        })
    }

    /// Swaps in a freshly compiled, unshared bundle and immediately releases any unused `.psbc`
    /// slots (including when `swap` fails).
    pub(crate) fn record_reload_error(&self, err: &ScriptError) {
        *self.last_reload_error.borrow_mut() = Some(err.clone());
        if let Some(f) = &self.options.on_reload_error {
            f(err);
        }
    }

    pub(crate) fn note_reload_error(&self, err: &ScriptError) {
        self.record_reload_error(err);
        self.log(LogLevel::Error, &err.message);
    }

    pub(crate) fn swap_private(&self, compiled: Compiled) -> Result<Reload, ScriptError> {
        self.swap_private_with(compiled, true)
    }

    pub(crate) fn swap_private_with(
        &self,
        compiled: Compiled,
        preserve_hot_state: bool,
    ) -> Result<Reload, ScriptError> {
        let res = self.swap_with(compiled.clone(), preserve_hot_state);
        compiled.release_compiled();
        res
    }

    pub(crate) fn swap(&self, compiled: Compiled) -> Result<Reload, ScriptError> {
        self.swap_with(compiled, true)
    }

    pub(crate) fn swap_with(
        &self,
        compiled: Compiled,
        preserve_hot_state: bool,
    ) -> Result<Reload, ScriptError> {
        let start = rune::time::now();
        let old = self.vm();
        let saved = old.as_ref().filter(|_| preserve_hot_state).and_then(|vm| {
            let module = vm.module_handle();
            let res = self.timed(vm, |_, session| {
                session.with_ctx(|ctx| -> Result<Option<Data>, String> {
                    let Some(save) = export_fn_in_ctx(ctx, module, "saveHotState") else {
                        return Ok(None);
                    };
                    match ctx.call_fn_val(save, Val::UNDEFINED, &[]) {
                        Ok(v) => Ok(Some(Data::from_val(ctx, v))),
                        Err(e) => Err(ctx.format_val(e)),
                    }
                })
            });
            match res {
                Ok(Ok(data)) => data,
                Ok(Err(msg)) => {
                    self.log(LogLevel::Warn, &format!("saveHotState: {msg}"));
                    None
                }
                Err(diag) => {
                    self.log(
                        LogLevel::Warn,
                        &format!("saveHotState: {}", diag.message_lossy()),
                    );
                    None
                }
            }
        });

        let prev_sync = self.clock_sync.get();
        let mark_host_dirty = || {
            if self.clock_sync.get().is_host() {
                self.clock_sync.set(ClockSync::HostDirty);
            }
        };
        let swapped = (|| -> Result<(), ScriptError> {
            let base = match self.spare.take() {
                Some(base) => base,
                None => self.base()?,
            };
            let host_clock = self.clock_sync.get().is_host();
            let (vm, loader) = Vm::new(base, &compiled, self.clock.get(), host_clock);
            let vm = Rc::new(vm);
            let staging = self.shared.begin_staging(vm.id);

            self.timed(&vm, |vm, session| -> Result<(), ScriptError> {
                session
                    .with_ctx(|ctx| -> Result<(), ScriptError> {
                        let root_require = loader.make_require(ctx, compiled.entry.clone());
                        ctx.set_global("require", root_require);
                        let entry_val = loader.load_entry(ctx).map_err(|err_val| {
                            ScriptError::new(ErrorKind::Runtime, ctx.format_val(err_val))
                        })?;
                        vm.set_module_in_ctx(ctx, entry_val)?;
                        Ok(())
                    })
                    .map_err(ScriptError::from)?
            })?;

            if let Some(start_fn) = self.options.start.clone() {
                mark_host_dirty();
                let module = vm.module_handle();
                let vm_id = vm.id;
                self.timed(&vm, |_, session| -> Result<(), ScriptError> {
                    session
                        .with_ctx(|ctx| -> Result<(), ScriptError> {
                            let mod_val = module.map_or(Val::UNDEFINED, |h| ctx.get_val(h));
                            start_fn(ctx, mod_val, vm_id).map_err(ScriptError::from)
                        })
                        .map_err(ScriptError::from)?
                })?;
            }

            if let Some(saved) = saved {
                mark_host_dirty();
                let module = vm.module_handle();
                self.timed(&vm, |_, session| -> Result<(), ScriptError> {
                    session
                        .with_ctx(|ctx| -> Result<(), ScriptError> {
                            if let Some(load) = export_fn_in_ctx(ctx, module, "loadHotState") {
                                let arg = saved.to_val(ctx);
                                ctx.call_fn_val(load, Val::UNDEFINED, &[arg]).map_err(|e| {
                                    ScriptError::new(ErrorKind::Runtime, ctx.format_val(e))
                                })?;
                            }
                            Ok(())
                        })
                        .map_err(ScriptError::from)?
                })?;
            }

            mark_host_dirty();
            self.timed(&vm, |_, session| task::drain_defers(session));
            if old.is_some() && !self.options.dry_render_surfaces.is_empty() {
                let entry_path = compiled.entry();
                for surface in &self.options.dry_render_surfaces {
                    mark_host_dirty();
                    if let Err(err) = self.dry_render_surface(&vm, entry_path, surface) {
                        for dispose_err in vm.abort_dispose("reload-rejected") {
                            self.log(LogLevel::Error, &dispose_err.message);
                        }
                        return Err(err);
                    }
                }
            }
            *self.vm.borrow_mut() = Some(vm);
            // Re-sync the committed VM if startup called set_frame_clock while self.vm still
            // pointed at the previous VM (which would have synced old and cleared HostDirty).
            mark_host_dirty();
            staging.commit();
            Ok(())
        })();
        if let Err(err) = swapped {
            if self.clock_sync.get().is_host() {
                self.clock_sync.set(ClockSync::HostDirty);
            } else if matches!(prev_sync, ClockSync::WallDirty { .. }) {
                self.clock_sync.set(prev_sync);
            }
            if let Some(old_vm) = old.as_ref() {
                if let Ok(mut session) = old_vm.session.try_borrow_mut() {
                    self.sync_sched_clock(&mut session);
                }
                self.note_schedule(old_vm);
            }
            return Err(err);
        }
        *self.compiled.borrow_mut() = Some(compiled);
        *self.failed.borrow_mut() = None;
        *self.last_reload_error.borrow_mut() = None;
        self.warned.borrow_mut().clear();
        self.scroll.borrow_mut().clear();
        if old.is_some() && !self.options.dry_render_surfaces.is_empty() {
            // Skip the temporary salt used by dry-render validation so no `()`-typed memo entry
            // can ever be reused by the committed VM.
            self.salt.set(self.salt.get().wrapping_add(1));
        }
        self.bump_salt();
        if let Some(vm) = self.vm() {
            self.settle(&vm, None, true);
            if let Ok(mut session) = vm.session.try_borrow_mut() {
                session.collect_pins();
                // Fresh boots skip the full stop-the-world GC and shape sweep while live reachable
                // heap stays below half the limit (`0` clamps to 1 byte in `vm::prelude_runtime`,
                // not unlimited, so `0 / 2 == 0` still collects). Hot reloads (`old.is_some()`) and
                // tight-budget boots collect immediately; `Script::trim_idle` and
                // `Script::collect_garbage` remain unchanged for idle/rest teardown.
                if old.is_some() || session.memory_bytes() >= self.options.memory_limit / 2 {
                    session.collect_garbage();
                }
            }
        }
        if let Some(old) = old {
            for err in old.abort_dispose("reload") {
                self.log(LogLevel::Error, &err.message);
            }
            drop(old);
        }
        Ok(Reload {
            compile: Duration::ZERO,
            swap: start.elapsed(),
        })
    }

    fn base(&self) -> Result<Base, ScriptError> {
        let weak = self.weak.clone();
        let log: Rc<dyn Fn(LogLevel, String)> = Rc::new(move |level, message| {
            if let Some(i) = weak.upgrade() {
                i.log(level, &message);
            }
        });
        Base::new(Setup {
            shared: self.shared.clone(),
            memory_limit: self.options.memory_limit,
            slice_ms: self.options.time_limit.as_millis().max(1) as u64,
            ui: self.options.ui,
            nodes: self.nodes.clone(),
            host: self.options.setup.clone(),
            log,
        })
    }

    pub(crate) fn prewarm(&self) {
        if self.spare.borrow().is_none() {
            let base = self.base().ok();
            *self.spare.borrow_mut() = base;
        }
    }

    /// Takes any prewarmed spare VM out of `self.spare` before running its disposal signal so no
    /// `RefCell` borrow is held across host abort callbacks.
    pub(crate) fn drop_spare(&self) {
        let Some(mut base) = self.spare.try_borrow_mut().ok().and_then(|mut s| s.take()) else {
            return;
        };
        for err in base.abort_dispose("disposed") {
            self.log(LogLevel::Error, &err.message);
        }
        drop(base);
    }

    #[cfg(test)]
    #[cfg(feature = "compiler")]
    pub(crate) fn has_spare_for_test(&self) -> bool {
        self.spare.borrow().is_some()
    }

    pub(crate) fn trim_host_buffers(&self) {
        #[cfg(all(feature = "watch", not(target_arch = "wasm32")))]
        let keep_spare = crate::watch::has_pending_reload(self);
        #[cfg(not(all(feature = "watch", not(target_arch = "wasm32"))))]
        let keep_spare = false;
        if !keep_spare {
            self.drop_spare();
        }
        if let Ok(compiled) = self.compiled.try_borrow()
            && let Some(compiled) = compiled.as_ref()
        {
            compiled.release_compiled();
        }
        if let Ok(mut s) = self.scroll.try_borrow_mut() {
            s.trim();
        }
        if let Ok(mut a) = self.absent_renders.try_borrow_mut() {
            a.trim();
        }
        if let Ok(mut t) = self.event_tags.try_borrow_mut() {
            if t.is_empty() {
                if t.capacity() > 0 {
                    t.shrink_to_fit();
                }
            } else {
                let cap = t.len().saturating_mul(2).max(4);
                if t.capacity() > cap {
                    t.shrink_to(cap);
                }
            }
        }
        if let Ok(mut l) = self.log.try_borrow_mut() {
            if l.is_empty() {
                if l.capacity() > 0 {
                    l.shrink_to_fit();
                }
            } else {
                let cap = l.len().saturating_mul(2).max(16);
                if l.capacity() > cap {
                    l.shrink_to(cap);
                }
            }
        }
        if let Ok(mut w) = self.warned.try_borrow_mut() {
            if w.is_empty() {
                if w.capacity() > 0 {
                    w.shrink_to_fit();
                }
            } else {
                let cap = w.len().saturating_mul(2).max(16);
                if w.capacity() > cap {
                    w.shrink_to(cap);
                }
            }
        }
        self.shared.trim();
    }

    /// Lower-bound Rust-heap bytes owned by this script's Rune host wrappers outside the live JS
    /// VM, deduplicating shared `Arc` / `Rc` allocations via `seen_shared`.
    ///
    /// Returns `0` immediately when `self` has already been visited in `seen_shared`.
    pub(crate) fn host_retained_bytes_dedup(&self, seen_shared: &mut HashSet<usize>) -> usize {
        const RC_HEADER: usize = 2 * std::mem::size_of::<usize>();
        if !seen_shared.insert(std::ptr::from_ref(self) as usize) {
            return 0;
        }
        let mut bytes = RC_HEADER + std::mem::size_of::<Inner>();
        if !self.name.is_empty()
            && seen_shared.insert(Rc::as_ptr(&self.name) as *const u8 as usize)
        {
            bytes = bytes.saturating_add(RC_HEADER + self.name.len());
        }
        if !self.prefix.is_empty()
            && seen_shared.insert(Rc::as_ptr(&self.prefix) as *const u8 as usize)
        {
            bytes = bytes.saturating_add(RC_HEADER + self.prefix.len());
        }
        if let Ok(tags) = self.event_tags.try_borrow() {
            bytes = bytes.saturating_add(
                tags.capacity()
                    .saturating_mul(std::mem::size_of::<u64>()),
            );
        }
        if let Ok(failed) = self.failed.try_borrow()
            && let Some(err) = failed.as_ref()
        {
            bytes = bytes.saturating_add(err.message.capacity());
        }
        if let Ok(reload_err) = self.last_reload_error.try_borrow()
            && let Some(err) = reload_err.as_ref()
        {
            bytes = bytes.saturating_add(err.message.capacity());
        }
        if let Ok(log) = self.log.try_borrow() {
            bytes = bytes
                .saturating_add(
                    log.capacity()
                        .saturating_mul(std::mem::size_of::<LogLine>()),
                )
                .saturating_add(log.iter().map(|line| line.message.capacity()).sum::<usize>());
        }
        if seen_shared.insert(Rc::as_ptr(&self.warned) as usize) {
            bytes = bytes.saturating_add(RC_HEADER + std::mem::size_of::<RefCell<FxHashSet<String>>>());
            if let Ok(warned) = self.warned.try_borrow() {
                bytes = bytes
                    .saturating_add(
                        warned
                            .capacity()
                            .saturating_mul(std::mem::size_of::<String>() + 1),
                    )
                    .saturating_add(warned.iter().map(String::capacity).sum::<usize>());
            }
        }
        if seen_shared.insert(Rc::as_ptr(&self.nodes) as *const HostNode as usize) {
            bytes = bytes.saturating_add(
                RC_HEADER.saturating_add(
                    self.nodes
                        .len()
                        .saturating_mul(std::mem::size_of::<HostNode>()),
                ),
            );
            for node in self.nodes.iter() {
                if !node.name.is_empty()
                    && seen_shared.insert(Rc::as_ptr(&node.name) as *const u8 as usize)
                {
                    bytes = bytes.saturating_add(RC_HEADER + node.name.len());
                }
            }
        }
        if seen_shared.insert(Arc::as_ptr(&self.shared) as usize) {
            bytes = bytes
                .saturating_add(RC_HEADER + std::mem::size_of::<Shared>())
                .saturating_add(self.shared.usage().bytes);
        }
        if let Ok(absent) = self.absent_renders.try_borrow() {
            bytes = bytes.saturating_add(absent.retained_bytes());
        }
        if let Ok(scroll) = self.scroll.try_borrow() {
            bytes = bytes.saturating_add(scroll.retained_bytes());
        }
        if let Ok(sources) = self.sources.try_borrow() {
            bytes = bytes.saturating_add(sources.retained_bytes_dedup(seen_shared));
        }
        if let Ok(compiled) = self.compiled.try_borrow()
            && let Some(compiled) = compiled.as_ref()
        {
            bytes = bytes.saturating_add(compiled.retained_bytes_dedup(seen_shared));
        }
        if let Ok(spare) = self.spare.try_borrow()
            && let Some(base) = spare.as_ref()
        {
            bytes = bytes.saturating_add(base.retained_bytes(seen_shared));
        }
        if let Ok(vm_slot) = self.vm.try_borrow()
            && let Some(vm) = vm_slot.as_ref()
            && seen_shared.insert(Rc::as_ptr(vm) as usize)
        {
            bytes = bytes
                .saturating_add(RC_HEADER + std::mem::size_of::<Vm>())
                .saturating_add(vm.signals_retained_bytes(seen_shared));
            if seen_shared.insert(Rc::as_ptr(&vm.templates) as usize) {
                bytes = bytes.saturating_add(RC_HEADER + std::mem::size_of::<RefCell<Templates>>());
                if let Ok(templates) = vm.templates.try_borrow() {
                    bytes = bytes.saturating_add(templates.retained_bytes(seen_shared));
                }
            }
            if seen_shared.insert(Rc::as_ptr(&vm.colors) as usize) {
                bytes = bytes.saturating_add(RC_HEADER + std::mem::size_of::<RefCell<ColorCache>>());
                if let Ok(colors) = vm.colors.try_borrow() {
                    bytes = bytes.saturating_add(colors.retained_bytes());
                }
            }
            if let Ok(env_slot) = vm.env_cache.try_borrow()
                && let Some(env) = env_slot.as_ref()
                && seen_shared.insert(Rc::as_ptr(env) as usize)
            {
                bytes = bytes.saturating_add(RC_HEADER + std::mem::size_of::<crate::ui::Env>());
            }
            if let Ok(session) = vm.session.try_borrow() {
                bytes = bytes.saturating_add(session.host_retained_bytes(seen_shared));
                if let Some(loader) = session
                    .try_with_user_data::<crate::require::LoaderRef, _>(|r| r.0.upgrade())
                    .flatten()
                {
                    bytes = bytes.saturating_add(loader.retained_bytes(seen_shared));
                }
            }
        }
        bytes
    }
}

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "reload_tests.rs"]
mod reload_tests;
