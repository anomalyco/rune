//! [`Script`]: one sandboxed PsychoScript VM hosted by a Rune app.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use rune::{Cx, El, Tx};
use rustc_hash::FxHashSet;

use crate::bridge::{HostCtx, Session, Val};
use crate::options::{EventRouter, ScriptOptions, Shadows};
use crate::scroll::{PendingScroll, ScrollState};
use crate::sources::{Compiled, Sources};
use crate::task::{self, Sched};
use crate::ui::host::HostNode;
use crate::ui::view::{mix, mix_salt, prefixed_id};
use crate::ui::{Callback, Event, Palette};
use crate::vm::{Base, Setup, Vm, export_fn_in_ctx};
use crate::workers::Shared;
use crate::{Data, ErrorKind, ScriptError};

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
    name: Rc<str>,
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
    deadline: Cell<f64>,
    pub(crate) metrics: Cell<Metrics>,
    log: RefCell<VecDeque<LogLine>>,
    pub(crate) warned: Rc<RefCell<FxHashSet<String>>>,
    pub(crate) nodes: Rc<[HostNode]>,
    pub(crate) shared: Arc<Shared>,
    scroll: RefCell<ScrollState>,
    spare: RefCell<Option<Base>>,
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
        *self.inner.palette.borrow_mut() = palette;
        self.inner.bump_salt();
    }

    /// Replaces the elevation shadows resolver at runtime and invalidates cached memos.
    pub fn set_shadows(&self, shadows: Option<Shadows>) {
        *self.inner.shadows.borrow_mut() = shadows;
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

    /// Renders and memoizes the entry module's `name(view)` surface.
    pub fn surface<S: 'static>(&self, cx: &Cx<S>, name: &str) -> El {
        let i = &self.inner;
        let dark = cx.system_dark();
        i.dark.set(dark);
        i.reduced_motion.set(cx.is_reduced_motion());
        let reduced = i.effective_reduced_motion();
        let tag = i.current_event_tag();
        let id = prefixed_id(&i.prefix, name, tag);
        let salt = mix_salt(i.salt.get(), dark, reduced, tag);
        rune::memo::memo_with_hash(id, mix(i.version.get(), salt), || {
            let key = prefixed_id(&i.prefix, name, tag);
            i.render::<S>(name, dark, reduced).key(key)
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
    pub fn fire(&self, name: &str, args: impl IntoIterator<Item = Data>) -> bool {
        let args: Vec<Data> = args.into_iter().collect();
        let fired = self
            .inner
            .enter(None, |vm, session| vm.fire(session, name, &args));
        fired.is_some_and(|f| f.unwrap_or(false))
    }

    /// Calls exported function `name` as a task.
    pub fn call(
        &self,
        name: &str,
        args: impl IntoIterator<Item = Data>,
    ) -> Result<(), ScriptError> {
        let args: Vec<Data> = args.into_iter().collect();
        let ran = self.inner.enter(None, |vm, session| {
            let module = vm.module_handle();
            let run_task = vm.run_task;
            session
                .with_ctx(|ctx| -> Result<(), ScriptError> {
                    let f = export_fn_in_ctx(ctx, module, name).ok_or_else(|| {
                        ScriptError::new(ErrorKind::Missing, format!("no function {name}"))
                    })?;
                    if args.len() <= 8 {
                        let mut js_args = [Val::UNDEFINED; 8];
                        for (dst, a) in js_args[..args.len()].iter_mut().zip(&args) {
                            *dst = a.to_val(ctx);
                        }
                        Vm::spawn_task_in_ctx(ctx, run_task, f, &js_args[..args.len()])
                    } else {
                        let js_args: Vec<Val> = args.iter().map(|a| a.to_val(ctx)).collect();
                        Vm::spawn_task_in_ctx(ctx, run_task, f, &js_args)
                    }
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
        let args: Vec<Data> = args.into_iter().collect();
        let ran = self.inner.enter(None, |vm, session| {
            let module = vm.module_handle();
            session
                .with_ctx(|ctx| -> Result<Data, ScriptError> {
                    let f = export_fn_in_ctx(ctx, module, name).ok_or_else(|| {
                        ScriptError::new(ErrorKind::Missing, format!("no function {name}"))
                    })?;
                    let out = if args.len() <= 8 {
                        let mut js_args = [Val::UNDEFINED; 8];
                        for (dst, a) in js_args[..args.len()].iter_mut().zip(&args) {
                            *dst = a.to_val(ctx);
                        }
                        ctx.call_fn_val(f, Val::UNDEFINED, &js_args[..args.len()])
                    } else {
                        let js_args: Vec<Val> = args.iter().map(|a| a.to_val(ctx)).collect();
                        ctx.call_fn_val(f, Val::UNDEFINED, &js_args)
                    }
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

    /// Runs a full garbage collection cycle (`GcShrinkMode::Full` inside `psychoscript`), trims
    /// host-side scratch tables, and releases any remaining cached `.psbc` `CompiledModule` slots
    /// on the installed bundle (call from `App::on_rest`). Also disposes and drops any idle
    /// prewarmed spare VM from [`Script::prewarm`] unless a watched reload is currently compiling
    /// or ready to apply.
    ///
    /// Note: pinned `psychoscript` runs `GcShrinkMode::Idle` incrementally on `LiveSession::enter`
    /// exit and does not expose a separate public `gc_idle` method on `LiveSession`.
    pub fn collect_garbage(&self) {
        self.inner.trim_host_buffers();
        if let Some(vm) = self.inner.vm()
            && let Ok(mut session) = vm.session.try_borrow_mut()
        {
            vm.trim_host_tables(self.inner.dark.get(), self.inner.effective_reduced_motion());
            session.with_user_data_mut::<Sched, _>(Sched::trim);
            session.collect_garbage();
        }
        crate::ui::clear_arena_pool();
        crate::bridge::clear_obj_entries_pool();
    }

    /// Live reachable heap bytes held by the VM.
    pub fn memory(&self) -> usize {
        self.inner.vm().map_or(0, |vm| {
            vm.session.try_borrow().map_or(0, |s| s.memory_bytes())
        })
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
        let mut session = vm.session.try_borrow_mut().ok()?;
        Some(f(&mut session))
    }

    /// Runs `f` with a borrowed [`HostCtx`] of the live VM, or returns `None` if not running or re-entered.
    pub fn with_ctx<R>(&self, f: impl FnOnce(&mut HostCtx<'_>) -> R) -> Option<R> {
        let vm = self.inner.vm()?;
        let mut session = vm.session.try_borrow_mut().ok()?;
        session.with_ctx(f).ok()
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

    fn run_timed<R>(
        &self,
        vm: &Vm,
        session: &mut Session,
        f: impl FnOnce(&Vm, &mut Session) -> R,
    ) -> R {
        session.collect_pins();
        let start = rune::time::now();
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

    fn settle(&self, vm: &Vm, tx: Option<&mut Tx>, bump: bool) {
        if bump {
            self.bump();
        }
        let mut session = vm.session.borrow_mut();
        task::collect_unhandled_rejections(&mut session);
        session.gc_step();
        let sched = session.with_user_data_mut::<Sched, _>(|s| {
            let errors = std::mem::take(&mut s.errors);
            let deadline = s.next_deadline();
            (
                errors,
                deadline,
                s.wait_for(deadline),
                s.has_defers(),
                s.take_changed(),
            )
        });
        drop(session);
        let Some((errors, deadline, wait, has_defers, changed)) = sched else {
            return;
        };
        for e in errors {
            self.log(LogLevel::Error, &e.message);
        }
        self.deadline.set(if has_defers {
            self.clock.get()
        } else {
            deadline.unwrap_or(f64::INFINITY)
        });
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

    pub(crate) fn note_schedule(&self, vm: &Vm) {
        let session = vm.session.borrow();
        let Some((changed, deadline, defers)) = session.with_user_data_mut::<Sched, _>(|s| {
            (s.take_changed(), s.next_deadline(), s.has_defers())
        }) else {
            return;
        };
        if changed || defers {
            self.deadline.set(if defers {
                self.clock.get()
            } else {
                deadline.unwrap_or(f64::INFINITY)
            });
            self.shared.mark();
            self.shared.wake();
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
            if let Some(vm) = self.vm() {
                vm.session
                    .borrow()
                    .with_user_data_mut::<Sched, _>(|s| s.set_clock(now));
            }
            return reloaded;
        }
        let Some(vm) = self.vm() else { return reloaded };
        let scrolled = if pending_scroll.is_empty() {
            false
        } else {
            vm.session
                .borrow()
                .with_user_data_mut::<Sched, _>(|s| s.set_clock(now));
            self.deliver_scroll(&vm, pending_scroll, tx)
        };
        let resumed = if task_due {
            let resumed = self.timed(&vm, |_, session| task::poll(session, now));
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

    /// Swaps in a freshly compiled, unshared bundle and immediately releases any unused `.psbc`
    /// slots (including when `swap` fails).
    fn swap_private(&self, compiled: Compiled) -> Result<Reload, ScriptError> {
        let res = self.swap(compiled.clone());
        compiled.release_compiled();
        res
    }

    pub(crate) fn swap(&self, compiled: Compiled) -> Result<Reload, ScriptError> {
        let start = rune::time::now();
        let old = self.vm();
        let saved = old.as_ref().and_then(|vm| {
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

        let base = match self.spare.take() {
            Some(base) => base,
            None => self.base()?,
        };
        let (vm, loader) = Vm::new(base, &compiled, self.clock.get())?;
        let vm = Rc::new(vm);
        let staging = self.shared.begin_staging(vm.id);

        self.timed(&vm, |vm, session| -> Result<(), ScriptError> {
            session
                .with_ctx(|ctx| -> Result<(), ScriptError> {
                    let entry_val = loader.load_entry(ctx).map_err(|err_val| {
                        ScriptError::new(ErrorKind::Runtime, ctx.format_val(err_val))
                    })?;
                    vm.set_module_in_ctx(ctx, entry_val)?;
                    Ok(())
                })
                .map_err(ScriptError::from)?
        })?;

        if let Some(start_fn) = self.options.start.clone() {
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

        self.timed(&vm, |_, session| task::drain_defers(session));
        *self.vm.borrow_mut() = Some(vm);
        staging.commit();
        *self.compiled.borrow_mut() = Some(compiled);
        *self.failed.borrow_mut() = None;
        self.warned.borrow_mut().clear();
        self.scroll.borrow_mut().clear();
        self.bump_salt();
        if let Some(vm) = self.vm() {
            self.settle(&vm, None, true);
            if let Ok(mut session) = vm.session.try_borrow_mut() {
                session.collect_garbage();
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
    pub(crate) fn has_spare_for_test(&self) -> bool {
        self.spare.borrow().is_some()
    }

    fn trim_host_buffers(&self) {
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
            let cap = t.len().saturating_mul(2).max(4);
            if t.capacity() > cap {
                t.shrink_to(cap);
            }
        }
        if let Ok(mut l) = self.log.try_borrow_mut() {
            let cap = l.len().saturating_mul(2).max(16);
            if l.capacity() > cap {
                l.shrink_to(cap);
            }
        }
        if let Ok(mut w) = self.warned.try_borrow_mut() {
            let cap = w.len().saturating_mul(2).max(16);
            if w.capacity() > cap {
                w.shrink_to(cap);
            }
        }
        self.shared.trim();
    }
}

#[cfg(test)]
#[path = "script_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "reduced_motion_tests.rs"]
mod reduced_motion_tests;

#[cfg(test)]
#[path = "router_tests.rs"]
mod router_tests;
