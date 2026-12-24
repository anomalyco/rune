//! [`Script`]: one sandboxed PsychoScript VM hosted by a Rune app.

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use rune::{Cx, El, Tx};
use rune_core::fx::FxHashSet;

use crate::bridge::{HostCtx, Session, Val};
use crate::functions::{DataArgs, with_data_vals};
use crate::options::{EventRouter, ScriptOptions, Shadows};
use crate::scroll::{PendingScroll, ScrollState};
use crate::sources::{Compiled, Sources};
use crate::task::{self, Sched};
use crate::ui::host::HostNode;
use crate::ui::view::{mix_salt, mix_version, prefixed_key};
use crate::ui::{Callback, Event, Palette};
use crate::vm::{Base, Vm, export_fn_in_ctx};
use crate::workers::Shared;
use crate::{AllocatedBytes, Data, ErrorKind, ScriptError};

pub use crate::options::{LogLevel, LogLine, Metrics, Reload};

/// A hosted PsychoScript VM. Keep it in window/app state and call [`Script::poll`] and [`Script::view`].
pub struct Script {
    pub(crate) inner: Rc<Inner>,
}

impl Drop for Script {
    fn drop(&mut self) {
        self.inner.shared.close();
    }
}

pub(crate) struct Inner {
    pub(crate) weak: Weak<Inner>,
    pub(crate) name: Rc<str>,
    pub(crate) prefix: Rc<str>,
    pub(crate) options: ScriptOptions,
    pub(crate) palette: RefCell<Palette>,
    pub(crate) shadows: RefCell<Option<Shadows>>,
    pub(crate) event_router: RefCell<Option<EventRouter>>,
    pub(crate) event_tags: RefCell<Vec<u64>>,
    pub(crate) vm: RefCell<Option<Rc<Vm>>>,
    pub(crate) compiled: RefCell<Option<Compiled>>,
    pub(crate) sources: RefCell<Sources>,
    pub(crate) failed: RefCell<Option<ScriptError>>,
    pub(crate) version: Cell<u64>,
    pub(crate) salt: Cell<u64>,
    pub(crate) absent_renders: RefCell<crate::absent::AbsentCache>,
    pub(crate) dark: Cell<bool>,
    pub(crate) reduced_motion: Cell<bool>,
    pub(crate) force_reduced_motion: Cell<bool>,
    pub(crate) clock: Cell<f64>,
    pub(crate) clock_dirty: Cell<bool>,
    pub(crate) deadline: Cell<f64>,
    pub(crate) metrics: Cell<Metrics>,
    pub(crate) log: RefCell<VecDeque<LogLine>>,
    pub(crate) warned: Rc<RefCell<FxHashSet<String>>>,
    pub(crate) nodes: Rc<[HostNode]>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) scroll: RefCell<ScrollState>,
    pub(crate) spare: RefCell<Option<Base>>,
    #[cfg(all(feature = "watch", not(target_arch = "wasm32")))]
    pub(crate) watch: RefCell<Option<crate::watch::Watch>>,
}

impl Script {
    /// Compiles and starts `sources` with default options.
    pub fn new(name: &str, sources: Sources) -> Self {
        Script::with_options(name, sources, ScriptOptions::new())
    }

    /// Compiles and starts `sources`. On failure the script still exists and renders an error card.
    pub fn with_options(name: &str, sources: Sources, options: ScriptOptions) -> Self {
        let inner = Inner::new_empty(name, sources.clone(), options);
        let started = sources.compile().and_then(|c| inner.swap_private(c).map(|_| ()));
        if let Err(err) = started {
            inner.fail(err);
        }
        Script { inner }
    }

    /// Starts a script from precompiled [`Compiled`] modules (e.g. compiled via
    /// [`Sources::compile_parallel`] or [`Sources::compile_lazy`], or shared across halves via
    /// [`Compiled::with_entry`]).
    pub fn with_compiled(
        name: &str,
        sources: Sources,
        compiled: Compiled,
        options: ScriptOptions,
    ) -> Self {
        let sources = if sources.entry_path() == compiled.entry() {
            sources
        } else {
            sources.entry(compiled.entry())
        };
        let inner = Inner::new_empty(name, sources, options);
        if let Err(err) = inner.swap(compiled) {
            inner.fail(err);
        }
        Script { inner }
    }

    pub fn name(&self) -> &str {
        &self.inner.name
    }

    pub fn set_waker(&self, waker: rune::Waker) {
        self.inner.shared.set_waker(waker);
    }

    /// Forces reduced motion regardless of the window's setting.
    pub fn set_reduced_motion(&self, on: bool) {
        let i = &self.inner;
        let prev = i.effective_reduced_motion();
        if i.force_reduced_motion.replace(on) != on && i.effective_reduced_motion() != prev {
            i.bump_salt();
        }
    }

    pub fn reduced_motion(&self) -> bool {
        self.inner.force_reduced_motion.get()
    }

    /// Replaces the colour palette at runtime and invalidates cached memos.
    pub fn set_palette(&self, palette: Palette) {
        let prev = self.inner.palette.replace(palette);
        drop(prev);
        self.inner.bump_salt();
    }

    /// Replaces the elevation shadows resolver at runtime and invalidates cached memos.
    pub fn set_shadows(&self, shadows: Option<Shadows>) {
        let prev = self.inner.shadows.replace(shadows);
        drop(prev);
        self.inner.bump_salt();
    }

    /// Runs due async Promise completions, timers, deferred tasks, scroll events, and file-watch reloads.
    pub fn poll(&self, now: f64, tx: &mut Tx) -> bool {
        self.inner.poll(now, tx)
    }

    /// Renders the entry module's `render(view)` surface.
    pub fn view<S: 'static>(&self, cx: &Cx<S>) -> El {
        self.surface(cx, "render")
    }

    /// Renders and memoizes the entry module's `render(view)` surface, mixing `extra_salt` into
    /// the surface memo key.
    pub fn view_with_salt<S: 'static>(&self, cx: &Cx<S>, extra_salt: u64) -> El {
        self.surface_with_salt(cx, "render", extra_salt)
    }

    /// Renders and memoizes the entry module's `name(view)` surface.
    pub fn surface<S: 'static>(&self, cx: &Cx<S>, name: &str) -> El {
        self.surface_with_salt(cx, name, 0)
    }

    /// Renders and memoizes the entry module's `name(view)` surface, mixing `extra_salt` into
    /// the surface memo key so host-owned state read by [`HostNode`]s (such as a
    /// [`rune::TextEdit`] hash during IME preedit or caret movement) invalidates this surface
    /// without flushing inner `view.Memo`, `ui.each`, `ui.virtualList`, or frozen template caches.
    pub fn surface_with_salt<S: 'static>(&self, cx: &Cx<S>, name: &str, extra_salt: u64) -> El {
        let i = &self.inner;
        let dark = cx.system_dark();
        i.dark.set(dark);
        i.reduced_motion.set(cx.is_reduced_motion());
        let reduced = i.effective_reduced_motion();
        let tag = i.current_event_tag();
        let id = prefixed_key(&i.prefix, name, tag);
        let salt = mix_salt(i.salt.get(), dark, reduced, tag);
        let version = mix_version(i.version.get(), salt, extra_salt);
        rune::memo::memo_with_hash(id.as_str(), version, || {
            i.render::<S>(name, dark, reduced).key(id.as_str())
        })
    }

    /// Renders `name(view)` directly outside the memo cache.
    pub fn render_uncached<S: 'static>(&self, name: &str, dark: bool) -> El {
        let i = &self.inner;
        i.dark.set(dark);
        i.render::<S>(name, dark, i.effective_reduced_motion())
    }

    /// Recompiles `sources` and swaps the VM, carrying `saveHotState()` into `loadHotState(state)`.
    pub fn reload(&self, sources: Sources) -> Result<Reload, ScriptError> {
        let start = rune::time::now();
        let compiled = sources
            .compile()
            .inspect_err(|e| self.inner.log(LogLevel::Error, &e.message))?;
        let compile = start.elapsed();
        let mut report = self
            .inner
            .swap_private(compiled)
            .inspect_err(|e| self.inner.log(LogLevel::Error, &e.message))?;
        report.compile = compile;
        *self.inner.sources.borrow_mut() = sources;
        self.inner.note_reload(report);
        Ok(report)
    }

    /// Fires host signal `name` with `args`.
    ///
    /// Returns `false` without entering the VM or converting `args` when the script is not
    /// running, `name` is unregistered, or `name` currently has no listeners.
    pub fn fire(&self, name: &str, args: impl IntoIterator<Item = Data>) -> bool {
        if !self
            .inner
            .vm()
            .is_some_and(|vm| vm.has_signal_listeners(name))
        {
            return false;
        }
        let args: DataArgs = args.into_iter().collect();
        let fired = self
            .inner
            .enter(None, |vm, session| vm.fire(session, name, args.as_slice()));
        fired.is_some_and(|f| f.unwrap_or(false))
    }

    /// Calls exported function `name` as a task.
    pub fn call(
        &self,
        name: &str,
        args: impl IntoIterator<Item = Data>,
    ) -> Result<(), ScriptError> {
        let args: DataArgs = args.into_iter().collect();
        let ran = self.inner.enter(None, |vm, session| {
            let module = vm.module_handle();
            let run_task = vm.run_task;
            session
                .with_ctx(|ctx| -> Result<(), ScriptError> {
                    let f = export_fn_in_ctx(ctx, module, name).ok_or_else(|| {
                        ScriptError::new(ErrorKind::Missing, format!("no function {name}"))
                    })?;
                    with_data_vals(ctx, args.as_slice(), |ctx, js_args| {
                        Vm::spawn_task_in_ctx(ctx, run_task, f, js_args)
                    })
                })
                .map_err(ScriptError::from)?
        });
        ran.unwrap_or_else(|| Err(self.inner.not_running()))
    }

    /// Calls exported function `name` synchronously and returns its [`Data`] result.
    pub fn query(
        &self,
        name: &str,
        args: impl IntoIterator<Item = Data>,
    ) -> Result<Data, ScriptError> {
        let args: DataArgs = args.into_iter().collect();
        let ran = self.inner.enter(None, |vm, session| {
            let module = vm.module_handle();
            session
                .with_ctx(|ctx| -> Result<Data, ScriptError> {
                    let f = export_fn_in_ctx(ctx, module, name).ok_or_else(|| {
                        ScriptError::new(ErrorKind::Missing, format!("no function {name}"))
                    })?;
                    let out = with_data_vals(ctx, args.as_slice(), |ctx, js_args| {
                        ctx.call_fn_val(f, Val::UNDEFINED, js_args)
                    })
                    .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;
                    Ok(Data::from_val(ctx, out))
                })
                .map_err(ScriptError::from)?
        });
        ran.unwrap_or_else(|| Err(self.inner.not_running()))
    }

    pub fn error(&self) -> Option<ScriptError> {
        self.inner.failed.borrow().clone()
    }

    pub fn log(&self) -> Vec<LogLine> {
        self.inner.log.borrow().iter().cloned().collect()
    }

    pub fn metrics(&self) -> Metrics {
        self.inner.metrics.get()
    }

    fn trim_with_gc(&self, full_gc: bool) {
        self.inner.trim_host_buffers();
        if let Some(vm) = self.inner.vm.try_borrow().ok().and_then(|vm| vm.clone())
            && let Ok(mut session) = vm.session.try_borrow_mut()
        {
            vm.trim_host_tables(self.inner.dark.get(), self.inner.effective_reduced_motion());
            session.trim_host_buffers();
            session.try_with_user_data_mut::<Sched, _>(Sched::trim);
            if let Some(loader) = session
                .try_with_user_data::<crate::require::LoaderRef, _>(|r| r.0.upgrade())
                .flatten()
            {
                loader.trim();
            }
            if full_gc {
                session.collect_garbage();
            } else {
                session.trim_idle();
            }
        }
        crate::ui::clear_arena_pool();
        crate::bridge::clear_obj_entries_pool();
        psychoscript::trim_thread_caches();
    }

    /// Shrinks host-side scratch tables, drops any idle prewarmed spare VM (unless a watched
    /// reload is currently compiling or ready to apply), releases remaining cached `.psbc`
    /// `CompiledModule` slots, invokes [`psychoscript::LiveSession::trim_idle`] on the live VM
    /// (which may run a JS mark-and-sweep cycle if allocations or unrooted handles occurred since
    /// the last GC), clears thread-local render/object pools, and releases the calling thread's
    /// PsychoScript compiler arena and JSON scratch via [`psychoscript::trim_thread_caches`].
    pub fn trim_idle(&self) {
        self.trim_with_gc(false);
    }

    /// Runs a full garbage collection cycle (`GcShrinkMode::Full` inside `psychoscript`), trims
    /// host-side scratch tables, releases any remaining cached `.psbc` `CompiledModule` slots on
    /// the installed bundle, clears thread-local render/object pools, and releases the calling
    /// thread's PsychoScript compiler arena and JSON scratch via
    /// [`psychoscript::trim_thread_caches`] (call from `App::on_rest`). Also disposes and drops
    /// any idle prewarmed spare VM from [`Script::prewarm`] unless a watched reload is currently
    /// compiling or ready to apply.
    pub fn collect_garbage(&self) {
        self.trim_with_gc(true);
    }

    /// Live reachable heap bytes held by the VM.
    pub fn memory(&self) -> usize {
        self.inner.vm().map_or(0, |vm| {
            vm.session.try_borrow().map_or(0, |s| s.memory_bytes())
        })
    }

    /// Detailed breakdown of approximate heap and VM-table memory allocated by the live VM, or
    /// [`AllocatedBytes::default()`] if the script failed to start, has no live VM, or is
    /// currently mutably entered on the call stack.
    pub fn allocated_bytes(&self) -> AllocatedBytes {
        self.inner
            .vm
            .try_borrow()
            .ok()
            .and_then(|vm| vm.clone())
            .map_or_else(AllocatedBytes::default, |vm| {
                vm.session
                    .try_borrow()
                    .map_or_else(|_| AllocatedBytes::default(), |s| s.allocated_bytes())
            })
    }

    /// Like [`Script::allocated_bytes`], deduplicating shared `Arc` allocations (`BootImage`,
    /// compiled modules, runtime host globals) across multiple live scripts via `seen_shared`.
    ///
    /// Returns [`AllocatedBytes::default()`] if the script failed to start, has no live VM, or is
    /// currently mutably entered on the call stack.
    pub fn allocated_bytes_dedup(&self, seen_shared: &mut HashSet<usize>) -> AllocatedBytes {
        self.inner
            .vm
            .try_borrow()
            .ok()
            .and_then(|vm| vm.clone())
            .map_or_else(AllocatedBytes::default, |vm| {
                vm.session.try_borrow().map_or_else(
                    |_| AllocatedBytes::default(),
                    |s| s.allocated_bytes_dedup(seen_shared),
                )
            })
    }

    /// Lower-bound Rust-heap bytes retained by this script's owned Rune host tables outside the
    /// live JS VM (`Inner`, `Sources`, `Compiled`, `ModuleLoader`, `Templates`, `ColorCache`,
    /// `AbsentCache`, `ScrollState`, `Session` host tables/`Sched`, `log`, `warned`, queued
    /// binary completions, and any prewarmed spare VM). Excludes allocator metadata and opaque
    /// closures or nested `rune::El` sub-allocations.
    ///
    /// Shared `Arc` / `Rc` allocations within this script are deduplicated automatically; for
    /// combined VM + host or multi-script totals, pass the same `seen_shared` set to both
    /// [`Script::allocated_bytes_dedup`] and [`Script::host_retained_bytes_dedup`].
    #[must_use]
    pub fn host_retained_bytes(&self) -> usize {
        let mut seen_shared = HashSet::new();
        self.host_retained_bytes_dedup(&mut seen_shared)
    }

    /// Like [`Script::host_retained_bytes`], deduplicating shared `Arc` / `Rc` allocations
    /// (including shared VM `BootImage` / bytecode `Arc`s on any prewarmed spare VM) via
    /// `seen_shared`. Revisiting the same [`Script`] with the same `seen_shared` returns `0`.
    #[must_use]
    pub fn host_retained_bytes_dedup(&self, seen_shared: &mut HashSet<usize>) -> usize {
        self.inner.host_retained_bytes_dedup(seen_shared)
    }

    /// Prefix of every memo id this script's surfaces use.
    pub fn memo_prefix(&self) -> &str {
        &self.inner.prefix
    }

    pub fn sources(&self) -> Sources {
        self.inner.sources.borrow().clone()
    }

    /// Runs `f` with the live PsychoScript [`Session`], or returns `None` if not running or re-entered.
    pub fn with_session<R>(&self, f: impl FnOnce(&mut Session) -> R) -> Option<R> {
        let vm = self.inner.vm()?;
        let out = {
            let mut session = vm.session.try_borrow_mut().ok()?;
            self.inner.sync_sched_clock(&mut session, None);
            f(&mut session)
        };
        self.inner.note_schedule(&vm);
        Some(out)
    }

    /// Runs `f` with a borrowed [`HostCtx`] of the live VM, or returns `None` if not running or re-entered.
    pub fn with_ctx<R>(&self, f: impl FnOnce(&mut HostCtx<'_>) -> R) -> Option<R> {
        let vm = self.inner.vm()?;
        let out = {
            let mut session = vm.session.try_borrow_mut().ok()?;
            self.inner.sync_sched_clock(&mut session, None);
            session.with_ctx(f).ok()
        };
        self.inner.note_schedule(&vm);
        out
    }

    #[cfg(all(feature = "watch", not(target_arch = "wasm32")))]
    pub(crate) fn inner(&self) -> &Rc<Inner> {
        &self.inner
    }
}

impl Inner {
    fn new_empty(name: &str, sources: Sources, options: ScriptOptions) -> Rc<Self> {
        let nodes: Rc<[HostNode]> = options.nodes.clone().into();
        let palette = options.palette.clone();
        let shadows = options.shadows.clone();
        let event_router = options.event_router.clone();
        let completion_limits = options.completion_limits;
        Rc::new_cyclic(|weak| Inner {
            weak: weak.clone(),
            name: name.into(),
            prefix: format!("js:{name}:").into(),
            options,
            palette: RefCell::new(palette),
            shadows: RefCell::new(shadows),
            event_router: RefCell::new(event_router),
            event_tags: RefCell::new(Vec::new()),
            vm: RefCell::new(None),
            compiled: RefCell::new(None),
            sources: RefCell::new(sources),
            failed: RefCell::new(None),
            version: Cell::new(1),
            salt: Cell::new(1),
            absent_renders: RefCell::default(),
            dark: Cell::new(true),
            reduced_motion: Cell::new(false),
            force_reduced_motion: Cell::new(false),
            clock: Cell::new(0.0),
            clock_dirty: Cell::new(false),
            deadline: Cell::new(f64::INFINITY),
            metrics: Cell::new(Metrics::default()),
            log: RefCell::new(VecDeque::new()),
            warned: Rc::default(),
            nodes,
            shared: Arc::new(Shared::new(completion_limits)),
            scroll: RefCell::new(ScrollState::default()),
            spare: RefCell::new(None),
            #[cfg(all(feature = "watch", not(target_arch = "wasm32")))]
            watch: RefCell::new(None),
        })
    }

    pub(crate) fn effective_reduced_motion(&self) -> bool {
        self.reduced_motion.get() || self.force_reduced_motion.get()
    }

    pub(crate) fn vm(&self) -> Option<Rc<Vm>> {
        self.vm.borrow().clone()
    }

    pub(crate) fn has_source(&self, file: &str) -> bool {
        if let Some(c) = self.compiled.borrow().as_ref()
            && c.has_source(file)
        {
            return true;
        }
        self.sources
            .borrow()
            .get(&crate::sources::normalize(file))
            .is_some()
    }

    pub(crate) fn source_text(&self, file: &str) -> Option<String> {
        if let Some(c) = self.compiled.borrow().as_ref()
            && let Some(text) = c.source_text(file)
        {
            return Some(text.to_owned());
        }
        self.sources
            .borrow()
            .get(&crate::sources::normalize(file))
            .map(str::to_owned)
    }

    fn fail(&self, err: ScriptError) {
        self.log(LogLevel::Error, &err.message);
        *self.failed.borrow_mut() = Some(err);
        self.bump();
    }

    fn bump(&self) {
        self.version.set(self.version.get().wrapping_add(1));
    }

    pub(crate) fn bump_salt(&self) {
        self.salt.set(self.salt.get().wrapping_add(1));
        if let Ok(mut absent) = self.absent_renders.try_borrow_mut() {
            absent.clear();
        }
    }

    pub(crate) fn log(&self, level: LogLevel, message: &str) {
        if let Some(f) = &self.options.on_log {
            f(level, message);
        }
        let mut log = self.log.borrow_mut();
        if log.len() == 256 {
            log.pop_front();
        }
        log.push_back(LogLine {
            level,
            message: message.to_owned(),
        });
    }

    /// Runs one entry into the VM and records call-count / timing metrics.
    pub(crate) fn timed<R>(&self, vm: &Vm, f: impl FnOnce(&Vm, &mut Session) -> R) -> R {
        let mut session = vm.session.borrow_mut();
        self.run_timed(vm, &mut session, f)
    }

    /// Like [`Inner::timed`], returning `None` if `vm.session` is already borrowed on the current stack.
    pub(crate) fn try_timed<R>(
        &self,
        vm: &Vm,
        f: impl FnOnce(&Vm, &mut Session) -> R,
    ) -> Option<R> {
        let mut session = vm.session.try_borrow_mut().ok()?;
        Some(self.run_timed(vm, &mut session, f))
    }

    fn sync_sched_clock(&self, session: &mut Session, at: Option<rune::time::Instant>) {
        if self.clock_dirty.replace(false) {
            let (clock, at) = (self.clock.get(), at.unwrap_or_else(rune::time::now));
            session.with_user_data_mut::<Sched, _>(|s| {
                let synced = clock.max(s.now_at(at));
                s.set_clock_at(synced, at);
            });
        }
    }

    fn run_timed<R>(
        &self,
        vm: &Vm,
        session: &mut Session,
        f: impl FnOnce(&Vm, &mut Session) -> R,
    ) -> R {
        session.collect_pins();
        let start = rune::time::now();
        self.sync_sched_clock(session, Some(start));
        let out = f(vm, session);
        let mut m = self.metrics.get();
        m.vm_calls += 1;
        m.vm_time += start.elapsed();
        self.metrics.set(m);
        out
    }

    pub(crate) fn enter<R>(
        &self,
        tx: Option<&mut Tx>,
        f: impl FnOnce(&Vm, &mut Session) -> Result<R, ScriptError>,
    ) -> Option<Result<R, ScriptError>> {
        let vm = self.vm()?;
        let out = self.timed(&vm, |vm, session| {
            let out = f(vm, session);
            task::drain_defers(session);
            out
        });
        if let Err(e) = &out {
            self.log(LogLevel::Error, &e.message);
        }
        self.settle(&vm, tx, true);
        Some(out)
    }

    pub(crate) fn settle(&self, vm: &Vm, tx: Option<&mut Tx>, bump: bool) {
        let mut session = vm.session.borrow_mut();
        if bump {
            self.bump();
            task::collect_unhandled_rejections(&mut session);
            session.gc_step();
        }
        let sched = session.with_user_data_mut::<Sched, _>(|s| {
            let errors = std::mem::take(&mut s.errors);
            let deadline = s.next_deadline();
            (
                errors,
                deadline,
                s.wait_for(deadline),
                s.has_defers() || s.has_ready_completions(),
                s.has_live_defers() || s.has_ready_completions(),
                s.take_changed(),
            )
        });
        drop(session);
        let Some((errors, deadline, wait, has_defers, has_live_defers, changed)) = sched else {
            return;
        };
        // Publish the scheduler deadline before invoking `on_log` so any re-entrant call from
        // `on_log` that schedules or cancels a timer is not overwritten on unwind/return.
        self.deadline.set(if has_live_defers {
            self.clock.get()
        } else {
            deadline.unwrap_or(f64::INFINITY)
        });
        for e in errors {
            self.log(LogLevel::Error, &e.message);
        }
        if has_defers {
            self.shared.mark();
            match tx {
                Some(tx) => tx.wake_after(Duration::ZERO),
                None => self.shared.wake(),
            }
        } else {
            match (tx, wait) {
                (Some(tx), Some(wait)) => {
                    if let Ok(wait) = Duration::try_from_secs_f64(wait) {
                        tx.wake_after(wait);
                    }
                }
                (None, Some(_)) if changed => self.shared.wake(),
                _ => {}
            }
        }
    }

    pub(crate) fn queue_scroll(
        &self,
        path: &str,
        cb: &Rc<Callback>,
        key: Option<&Rc<str>>,
        at: rune::ScrollPos,
    ) {
        if self.vm().is_none_or(|vm| vm.id != cb.vm) {
            return;
        }
        if self.scroll.borrow_mut().queue(path, cb, key, at) {
            self.shared.wake();
        }
    }

    pub(crate) fn should_scroll_to(&self, list_key: &str, idx: usize) -> bool {
        self.scroll.borrow().should_scroll_to(list_key, idx)
    }

    pub(crate) fn queue_scroll_to(
        &self,
        list_key: String,
        row_key: String,
        idx: usize,
        inline: bool,
    ) {
        self.scroll
            .borrow_mut()
            .queue_scroll_to(list_key, row_key, idx, inline);
        self.shared.mark();
        self.shared.wake();
    }

    pub(crate) fn clear_scroll_to(&self, list_key: &str) {
        self.scroll.borrow_mut().clear_scroll_to(list_key);
    }

    fn deliver_scroll(
        &self,
        vm: &Vm,
        pending: Vec<(Box<str>, PendingScroll)>,
        tx: &mut Tx,
    ) -> bool {
        let mut delivered = false;
        for (path, item) in pending {
            if item.cb.vm != vm.id {
                continue;
            }
            let event = Event {
                kind: "scroll",
                key: item.key.clone(),
                mods: None,
                rows: None,
                entered: None,
                scroll: Some(item.pos),
                drag: None,
                href: None,
                fields: Rc::new([]),
            };
            if self.handle(&item.cb, event, Some(tx)) {
                self.scroll.borrow_mut().record_last(path, item.snap);
                delivered = true;
            }
        }
        delivered
    }

    fn poll(&self, now: f64, tx: &mut Tx) -> bool {
        self.clock.set(now);
        self.clock_dirty.set(true);
        #[cfg(all(feature = "watch", not(target_arch = "wasm32")))]
        let reloaded = crate::watch::apply(self);
        #[cfg(not(all(feature = "watch", not(target_arch = "wasm32"))))]
        let reloaded = false;

        let scroll_to = self.scroll.borrow_mut().take_scroll_to();
        for target in scroll_to {
            tx.instant();
            if target.inline {
                tx.scroll_into_view(format!("{}/{}", target.list_key, target.row_key));
            } else {
                tx.scroll_into_view_in(target.list_key, target.row_key);
            }
        }

        let arrived = self.shared.take_dirty();
        let pending_scroll = self.scroll.borrow_mut().take_pending();
        let task_due = arrived || now >= self.deadline.get();
        if !task_due && pending_scroll.is_empty() {
            return reloaded;
        }
        let Some(vm) = self.vm() else { return reloaded };
        let scrolled = if pending_scroll.is_empty() {
            false
        } else {
            self.deliver_scroll(&vm, pending_scroll, tx)
        };
        let resumed = if task_due {
            let resumed = self.timed(&vm, |_, session| task::poll(session, now, self.options.poll_budget));
            self.settle(&vm, Some(tx), resumed > 0);
            resumed
        } else {
            0
        };
        reloaded || scrolled || resumed > 0
    }

    pub(crate) fn reload_from_card(&self, _tx: &mut Tx) {
        let sources = self.sources.borrow().clone();
        let start = rune::time::now();
        let swapped = sources.compile().and_then(|c| {
            let compile = start.elapsed();
            self.swap_private(c).map(|r| Reload { compile, ..r })
        });
        match swapped {
            Ok(report) => self.note_reload(report),
            Err(err) => self.fail(err),
        }
    }

    #[cfg(all(feature = "watch", not(target_arch = "wasm32")))]
    pub(crate) fn set_sources(&self, sources: Sources) {
        *self.sources.borrow_mut() = sources;
    }

    pub(crate) fn note_reload(&self, report: Reload) {
        let mut m = self.metrics.get();
        m.reloads += 1;
        m.last_reload = Some(report);
        self.metrics.set(m);
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        let (compile, swap) = (ms(report.compile), ms(report.swap));
        self.log(
            LogLevel::Info,
            &format!(
                "reloaded in {:.2} ms: compile {compile:.2} ms, swap {swap:.2} ms",
                compile + swap
            ),
        );
    }
}

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "script_tests.rs"]
mod tests;

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "reduced_motion_tests.rs"]
mod reduced_motion_tests;

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "router_tests.rs"]
mod router_tests;

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "retained_tests.rs"]
mod retained_tests;

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "surface_salt_tests.rs"]
mod surface_salt_tests;
