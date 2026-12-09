//! Running pinned JS functions ([`JsFn`]) held by the host: rendering surfaces, spawning tasks,
//! and evaluating synchronous queries under the same watchdog, metrics, and error handling.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use rune::{El, Tx};

use crate::bridge::{HostCtx, Val};
use crate::card::{error_card, row_error};
use crate::handle::{JsFn, JsObj};
use crate::options::{EventRouter, RoutedEvent};
use crate::script::{Inner, LogLevel, Reload};
use crate::sources::{Compiled, Sources};
use crate::ui::nodes::take_node_or_fragment_opt;
use crate::ui::props;
use crate::ui::rows::Spec;
use crate::ui::view::{mix_salt, mix_version, prefixed_id};
use crate::ui::{Callback, Env, Event, attach, with_frame};
use crate::vm::{Vm, export_fn_in_ctx};
use crate::{Data, ErrorKind, Script, ScriptError};

impl Script {
    /// Monotonic version bumped whenever script code runs or reloads.
    pub fn version(&self) -> u64 {
        self.inner.version.get()
    }

    /// Process-unique id of the running VM, or `None` if stopped.
    pub fn vm_id(&self) -> Option<u64> {
        self.inner.vm().map(|vm| vm.id)
    }

    /// Whether this VM's session is currently borrowed on the active call stack (re-entry guard).
    pub fn is_entered(&self) -> bool {
        self.inner
            .vm()
            .is_some_and(|vm| vm.session.try_borrow_mut().is_err())
    }

    /// The exports object returned by the entry module.
    pub fn module(&self) -> Option<JsObj> {
        self.inner.vm().and_then(|vm| vm.module_obj())
    }

    /// Renders `f(view, ...args)`, memoized as `id` on `version`.
    ///
    /// - `null` / `undefined` returns `Ok(None)` and caches the absence under `(id, version)` so
    ///   steady frames do not re-enter the VM.
    /// - An empty fragment (`<></>`, `ui.h(ui.Fragment, null)`, `[]`) returns `Ok(Some(el))` with
    ///   an empty element, distinct from `Ok(None)`.
    /// - A thrown exception, invalid return value, or stopped/mismatched VM returns `Err(err)`
    ///   without caching a placeholder. Call [`Script::error_card`] to build Rune's standard error
    ///   card.
    pub fn render_fn<S: 'static>(
        &self,
        id: &str,
        version: u64,
        dark: bool,
        f: &JsFn,
        args: &[Data],
    ) -> Result<Option<El>, ScriptError> {
        self.inner
            .render_fn_memo(id, version, dark, f, |i, surface| {
                i.try_render_data::<S>(surface, dark, f, args)
            })
    }

    /// Renders `f(view, ...args)` with custom zero-copy JS argument construction, memoized by
    /// `(id, version)`. Follows the same optional-node and error contract as [`Script::render_fn`].
    pub fn render_fn_with<S: 'static>(
        &self,
        id: &str,
        version: u64,
        dark: bool,
        f: &JsFn,
        build_args: impl FnOnce(&mut HostCtx<'_>) -> Vec<Val>,
    ) -> Result<Option<El>, ScriptError> {
        self.inner
            .render_fn_memo(id, version, dark, f, |i, surface| {
                i.try_render_with::<S>(surface, dark, f, build_args)
            })
    }

    /// Renders `f(view, ...args)` uncached, distinguishing absent (`Ok(None)` for `null` /
    /// `undefined`), present (`Ok(Some(el))`, including empty fragments), and errors (`Err`).
    pub fn try_render_fn<S: 'static>(
        &self,
        dark: bool,
        f: &JsFn,
        args: &[Data],
    ) -> Result<Option<El>, ScriptError> {
        let i = &self.inner;
        i.dark.set(dark);
        i.try_render_data::<S>(Rc::from("fn"), dark, f, args)
    }

    /// Renders `f(view, ...args)` uncached with custom zero-copy JS argument construction.
    /// Follows the same optional-node and error contract as [`Script::try_render_fn`].
    pub fn try_render_fn_with<S: 'static>(
        &self,
        dark: bool,
        f: &JsFn,
        build_args: impl FnOnce(&mut HostCtx<'_>) -> Vec<Val>,
    ) -> Result<Option<El>, ScriptError> {
        let i = &self.inner;
        i.dark.set(dark);
        i.try_render_with::<S>(Rc::from("fn"), dark, f, build_args)
    }

    /// Builds Rune's standard error card (message, source snippet when located, and reload action)
    /// for a [`ScriptError`] returned by [`Script::render_fn`] or [`Script::try_render_fn`].
    pub fn error_card<S: 'static>(&self, err: &ScriptError, dark: bool) -> El {
        self.inner.error_el::<S>(&err.message, dark)
    }

    /// Runs `f(...args)` as a task (async-safe, errors logged, drains microtasks & defers).
    pub fn spawn_fn(
        &self,
        f: &JsFn,
        args: &[Data],
        tx: Option<&mut Tx>,
    ) -> Result<(), ScriptError> {
        let handle = f.handle();
        let vm_id = f.vm_id();
        let ran = self.inner.enter(tx, |vm, session| {
            if vm.id != vm_id {
                return Err(ScriptError::new(
                    ErrorKind::Missing,
                    "function belongs to a previous VM",
                ));
            }
            let run_task = vm.run_task;
            session
                .with_ctx(|ctx| {
                    let fn_val = ctx.get_fn(handle);
                    if args.len() <= 8 {
                        let mut js_args = [Val::UNDEFINED; 8];
                        for (dst, a) in js_args[..args.len()].iter_mut().zip(args) {
                            *dst = a.to_val(ctx);
                        }
                        Vm::spawn_task_in_ctx(ctx, run_task, fn_val, &js_args[..args.len()])
                    } else {
                        let js_args: Vec<Val> = args.iter().map(|a| a.to_val(ctx)).collect();
                        Vm::spawn_task_in_ctx(ctx, run_task, fn_val, &js_args)
                    }
                })
                .map_err(ScriptError::from)?
        });
        ran.unwrap_or_else(|| Err(self.inner.not_running()))
    }

    /// Runs `f(...args)` as a task with custom zero-copy JS argument construction.
    pub fn spawn_fn_with(
        &self,
        f: &JsFn,
        build_args: impl FnOnce(&mut HostCtx<'_>) -> Vec<Val>,
        tx: Option<&mut Tx>,
    ) -> Result<(), ScriptError> {
        let handle = f.handle();
        let vm_id = f.vm_id();
        let ran = self.inner.enter(tx, |vm, session| {
            if vm.id != vm_id {
                return Err(ScriptError::new(
                    ErrorKind::Missing,
                    "function belongs to a previous VM",
                ));
            }
            let run_task = vm.run_task;
            session
                .with_ctx(|ctx| {
                    let js_args = build_args(ctx);
                    let fn_val = ctx.get_fn(handle);
                    Vm::spawn_task_in_ctx(ctx, run_task, fn_val, &js_args)
                })
                .map_err(ScriptError::from)?
        });
        ran.unwrap_or_else(|| Err(self.inner.not_running()))
    }

    /// Evaluates `f(...args)` synchronously without bumping script version, returning [`Data`].
    pub fn eval_fn(&self, f: &JsFn, args: &[Data]) -> Result<Data, ScriptError> {
        let Some(vm) = self.inner.vm() else {
            return Err(self.inner.not_running());
        };
        if vm.id != f.vm_id() {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                "function belongs to a previous VM",
            ));
        }
        let handle = f.handle();
        let Some(out) = self
            .inner
            .try_timed(&vm, |_, session| -> Result<Data, ScriptError> {
                session
                    .with_ctx(|ctx| -> Result<Data, ScriptError> {
                        let func = ctx.get_fn(handle);
                        let val = if args.len() <= 8 {
                            let mut js_args = [Val::UNDEFINED; 8];
                            for (dst, a) in js_args[..args.len()].iter_mut().zip(args) {
                                *dst = a.to_val(ctx);
                            }
                            ctx.call_fn_val(func, Val::UNDEFINED, &js_args[..args.len()])
                        } else {
                            let js_args: Vec<Val> = args.iter().map(|a| a.to_val(ctx)).collect();
                            ctx.call_fn_val(func, Val::UNDEFINED, &js_args)
                        }
                        .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;
                        Ok(Data::from_val(ctx, val))
                    })
                    .map_err(ScriptError::from)?
            })
        else {
            return Err(ScriptError::new(
                ErrorKind::Runtime,
                "cannot re-enter active plugin VM synchronously",
            ));
        };
        self.inner.note_schedule(&vm);
        out.inspect_err(|e| self.inner.log(LogLevel::Error, &e.message))
    }

    /// Evaluates `f(...args)` synchronously with custom zero-copy argument builder and result reader.
    pub fn eval_fn_with<R>(
        &self,
        f: &JsFn,
        build_args: impl FnOnce(&mut HostCtx<'_>) -> Vec<Val>,
        read_out: impl FnOnce(&mut HostCtx<'_>, Val) -> R,
    ) -> Result<R, ScriptError> {
        let Some(vm) = self.inner.vm() else {
            return Err(self.inner.not_running());
        };
        if vm.id != f.vm_id() {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                "function belongs to a previous VM",
            ));
        }
        let handle = f.handle();
        let Some(out) = self
            .inner
            .try_timed(&vm, |_, session| -> Result<R, ScriptError> {
                session
                    .with_ctx(|ctx| -> Result<R, ScriptError> {
                        let js_args = build_args(ctx);
                        let func = ctx.get_fn(handle);
                        let val = ctx
                            .call_fn_val(func, Val::UNDEFINED, &js_args)
                            .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;
                        Ok(read_out(ctx, val))
                    })
                    .map_err(ScriptError::from)?
            })
        else {
            return Err(ScriptError::new(
                ErrorKind::Runtime,
                "cannot re-enter active plugin VM synchronously",
            ));
        };
        self.inner.note_schedule(&vm);
        out.inspect_err(|e| self.inner.log(LogLevel::Error, &e.message))
    }

    /// Replaces the event router invoked around tagged UI callbacks.
    pub fn set_event_router(&self, router: Option<EventRouter>) {
        *self.inner.event_router.borrow_mut() = router;
    }

    /// Runs `f` with `tag` pushed onto this script's active render-tag stack.
    ///
    /// Every UI callback created during renders inside `f` — including `onPress`, `onHover`,
    /// `onDrag`, `onLink`, `onScroll`, `HostNode` handlers, and `ui.virtualList` row callbacks
    /// — inherits `tag` and routes through the active [`EventRouter`] when fired. Nested calls
    /// restore the enclosing tag on exit or unwind.
    pub fn with_event_tag<R>(&self, tag: u64, f: impl FnOnce() -> R) -> R {
        struct Pop<'a>(&'a Inner);
        impl Drop for Pop<'_> {
            fn drop(&mut self) {
                self.0.event_tags.borrow_mut().pop();
            }
        }
        self.inner.event_tags.borrow_mut().push(tag);
        let _pop = Pop(&self.inner);
        f()
    }

    /// Pre-builds a spare VM base ahead of an upcoming hot reload.
    ///
    /// An idle spare VM is disposed and dropped by [`Script::collect_garbage`] unless a file-watch
    /// reload is actively compiling or ready to apply.
    pub fn prewarm(&self) {
        self.inner.prewarm();
    }

    /// Reloads using `Compiled` sources validated off the UI thread.
    pub fn reload_compiled(
        &self,
        sources: Sources,
        compiled: Compiled,
        compile: Duration,
    ) -> Result<Reload, ScriptError> {
        let mut report = self
            .inner
            .swap(compiled)
            .inspect_err(|e| self.inner.log(LogLevel::Error, &e.message))?;
        report.compile = compile;
        *self.inner.sources.borrow_mut() = sources;
        self.inner.note_reload(report);
        Ok(report)
    }
}

impl Inner {
    pub(crate) fn current_event_tag(&self) -> Option<u64> {
        self.event_tags.borrow().last().copied()
    }

    pub(crate) fn handle(&self, cb: &Rc<Callback>, event: Event, tx: Option<&mut Tx>) -> bool {
        if self.vm().is_none_or(|vm| vm.id != cb.vm) {
            return false;
        }
        let routed = cb.tag.and_then(|tag| {
            self.event_router
                .borrow()
                .clone()
                .map(|router| (tag, router))
        });
        if let Some((tag, router)) = routed {
            let ev = RoutedEvent {
                script: self.weak.clone(),
                cb: cb.clone(),
                event,
                tag,
            };
            router(tag, ev, tx)
        } else {
            self.dispatch_callback(cb, &event, tx)
        }
    }

    pub(crate) fn dispatch_callback(
        &self,
        cb: &Callback,
        event: &Event,
        tx: Option<&mut Tx>,
    ) -> bool {
        if self.vm().is_none_or(|vm| vm.id != cb.vm) {
            return false;
        }
        let func_handle = cb.func;
        self.enter(tx, |vm, session| {
            let run_task = vm.run_task;
            session
                .with_ctx(|ctx| {
                    let ev_val = event.to_val(ctx);
                    let f = ctx.get_fn(func_handle);
                    Vm::spawn_task_in_ctx(ctx, run_task, f, &[ev_val])
                })
                .map_err(ScriptError::from)?
        })
        .is_some()
    }

    pub(crate) fn not_running(&self) -> ScriptError {
        self.failed
            .borrow()
            .clone()
            .unwrap_or_else(|| ScriptError::new(ErrorKind::Missing, "not running"))
    }

    pub(crate) fn around_write<S: 'static>(
        &self,
        s: &mut S,
        tx: Option<&mut Tx>,
        f: impl FnOnce(Option<&mut Tx>),
    ) {
        let Some(hook) = self.options.around.clone() else {
            return f(tx);
        };
        let mut f = Some(f);
        hook(s, tx, &mut |tx| {
            if let Some(f) = f.take() {
                f(tx);
            }
        });
    }

    pub(crate) fn around_read<S: 'static, R>(&self, s: &S, f: impl FnOnce() -> R) -> Option<R> {
        let Some(hook) = self.options.around_read.clone() else {
            return Some(f());
        };
        let (mut f, mut out) = (Some(f), None);
        hook(s, &mut || {
            if let Some(f) = f.take() {
                out = Some(f());
            }
        });
        out
    }

    fn error_el<S: 'static>(&self, message: &str, dark: bool) -> El {
        let palette = self.palette.borrow().clone();
        let snippet = crate::card::extract_location(message, |file| self.has_source(file))
            .and_then(|loc| {
                let src = self.source_text(&loc.file)?;
                crate::card::build_snippet(&src, loc)
            });
        error_card(
            message,
            snippet.as_ref(),
            &palette,
            dark,
            attach::<S>(),
            self.weak.clone(),
        )
    }

    fn check_render_fn_ready(&self, f: &JsFn) -> Result<(), ScriptError> {
        if let Some(err) = self.failed.borrow().as_ref() {
            return Err(err.clone());
        }
        let vm = self.vm.borrow();
        let Some(vm) = vm.as_ref() else {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                "the script isn't running",
            ));
        };
        if vm.id != f.vm_id() {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                "function belongs to a previous VM",
            ));
        }
        if vm.view.is_none() {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                "UI is disabled for this script (ScriptOptions::with_ui(false))",
            ));
        }
        Ok(())
    }

    fn render_fn_memo(
        &self,
        id: &str,
        version: u64,
        dark: bool,
        f: &JsFn,
        run: impl FnOnce(&Self, Rc<str>) -> Result<Option<El>, ScriptError>,
    ) -> Result<Option<El>, ScriptError> {
        self.dark.set(dark);
        self.check_render_fn_ready(f)?;
        let tag = self.current_event_tag();
        let salt_before = self.salt.get();
        let generation = self.absent_renders.borrow().generation(id);
        let salt = mix_salt(salt_before, dark, self.effective_reduced_motion(), tag);
        let combined = mix_version(version, salt, generation);
        let memo_id = prefixed_id(&self.prefix, id, tag);
        enum Outcome {
            Hit,
            Present,
            Absent,
            Failed(ScriptError),
        }
        let mut outcome = Outcome::Hit;
        let built =
            rune::memo::memo_with_hash(memo_id, combined, || match run(self, Rc::from(id)) {
                Ok(Some(el)) => {
                    outcome = Outcome::Present;
                    el.key(prefixed_id(&self.prefix, id, tag))
                }
                Ok(None) => {
                    outcome = Outcome::Absent;
                    rune::el()
                }
                Err(err) => {
                    outcome = Outcome::Failed(err);
                    rune::el()
                }
            });
        match outcome {
            Outcome::Hit => {
                if self.absent_renders.borrow().contains(id, combined) {
                    Ok(None)
                } else {
                    Ok(Some(built))
                }
            }
            Outcome::Present => {
                if self.salt.get() == salt_before {
                    self.absent_renders
                        .borrow_mut()
                        .record_present(id, combined);
                }
                Ok(Some(built))
            }
            Outcome::Absent => {
                if self.salt.get() == salt_before
                    && self.absent_renders.borrow_mut().record_absent(id, combined)
                {
                    self.bump_salt();
                }
                Ok(None)
            }
            Outcome::Failed(err) => {
                if self.salt.get() == salt_before {
                    self.bump_salt();
                }
                Err(err)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_render<S: 'static>(
        &self,
        vm: &Vm,
        surface: Rc<str>,
        dark: bool,
        reduced_motion: bool,
        event_tag: Option<u64>,
        is_row: bool,
        call: impl FnOnce(&mut HostCtx<'_>, Val) -> Result<Val, ScriptError>,
    ) -> Result<Option<El>, ScriptError> {
        let env = self.env(vm, surface, dark, reduced_motion, event_tag);
        let Some(view_handle) = vm.view else {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                "UI is disabled for this script (ScriptOptions::with_ui(false))",
            ));
        };
        let built = with_frame(attach::<S>(), env.clone(), || {
            self.timed(vm, |vm, session| -> Result<Option<El>, ScriptError> {
                session
                    .with_ctx(|ctx| -> Result<Option<El>, ScriptError> {
                        let view_val = ctx.get_val(view_handle);
                        if vm.last_dark.get() != Some(dark) {
                            ctx.obj_set_str(view_val, "dark", Val::bool(dark));
                            vm.last_dark.set(Some(dark));
                        }
                        if vm.last_reduced_motion.get() != Some(reduced_motion) {
                            ctx.obj_set_str(view_val, "reducedMotion", Val::bool(reduced_motion));
                            vm.last_reduced_motion.set(Some(reduced_motion));
                        }
                        let out = call(ctx, view_val)?;
                        take_root_opt(ctx, out)
                    })
                    .map_err(ScriptError::from)?
            })
        });
        let mut m = self.metrics.get();
        if is_row {
            m.rows += 1;
        } else {
            m.renders += 1;
        }
        self.metrics.set(m);
        self.note_schedule(vm);
        if env.memo_failed.get() {
            self.bump_salt();
        }
        built.inspect_err(|err| {
            self.log(LogLevel::Error, &err.message);
            if !is_row {
                self.bump_salt();
            }
        })
    }

    fn try_render_data<S: 'static>(
        &self,
        surface: Rc<str>,
        dark: bool,
        f: &JsFn,
        args: &[Data],
    ) -> Result<Option<El>, ScriptError> {
        self.try_render_call::<S>(surface, dark, f, |ctx, view_val, func| {
            if args.len() < 8 {
                let mut call_args = [Val::UNDEFINED; 8];
                call_args[0] = view_val;
                for (dst, arg) in call_args[1..=args.len()].iter_mut().zip(args) {
                    *dst = arg.to_val(ctx);
                }
                ctx.call_fn_val(func, Val::UNDEFINED, &call_args[..=args.len()])
            } else {
                let mut call_args = Vec::with_capacity(1 + args.len());
                call_args.push(view_val);
                call_args.extend(args.iter().map(|a| a.to_val(ctx)));
                ctx.call_fn_val(func, Val::UNDEFINED, &call_args)
            }
        })
    }

    fn try_render_with<S: 'static>(
        &self,
        surface: Rc<str>,
        dark: bool,
        f: &JsFn,
        build_args: impl FnOnce(&mut HostCtx<'_>) -> Vec<Val>,
    ) -> Result<Option<El>, ScriptError> {
        self.try_render_call::<S>(surface, dark, f, |ctx, view_val, func| {
            let extra = build_args(ctx);
            if extra.len() < 8 {
                let mut call_args = [Val::UNDEFINED; 8];
                call_args[0] = view_val;
                call_args[1..=extra.len()].copy_from_slice(&extra);
                ctx.call_fn_val(func, Val::UNDEFINED, &call_args[..=extra.len()])
            } else {
                let mut call_args = Vec::with_capacity(1 + extra.len());
                call_args.push(view_val);
                call_args.extend(extra);
                ctx.call_fn_val(func, Val::UNDEFINED, &call_args)
            }
        })
    }

    fn try_render_call<S: 'static>(
        &self,
        surface: Rc<str>,
        dark: bool,
        f: &JsFn,
        invoke: impl FnOnce(&mut HostCtx<'_>, Val, Val) -> Result<Val, Val>,
    ) -> Result<Option<El>, ScriptError> {
        self.check_render_fn_ready(f)?;
        let Some(vm) = self.vm() else {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                "the script isn't running",
            ));
        };
        let handle = f.handle();
        let reduced_motion = self.effective_reduced_motion();
        self.run_render::<S>(
            &vm,
            surface,
            dark,
            reduced_motion,
            self.current_event_tag(),
            false,
            |ctx, view_val| {
                let func = ctx.get_fn(handle);
                invoke(ctx, view_val, func)
                    .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))
            },
        )
    }

    /// Calls `renderRow(i)` with 0-based index `i`.
    pub(crate) fn row<S: 'static>(&self, spec: &Spec, i: usize) -> El {
        let Some(vm) = self.vm().filter(|vm| vm.id == spec.render.vm) else {
            return rune::el();
        };
        let f_handle = spec.render.func;
        self.run_render::<S>(
            &vm,
            spec.id.clone(),
            spec.dark,
            spec.reduced_motion,
            spec.render.tag,
            true,
            |ctx, _| {
                let func = ctx.get_fn(f_handle);
                ctx.call_fn_val(func, Val::UNDEFINED, &[Val::from(i)])
                    .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))
            },
        )
        .map_or_else(
            |err| row_error(&err.message),
            |el| el.unwrap_or_else(rune::el),
        )
    }

    /// Calls `rowKey(idx)` for `start..end` in a single timed VM entry so scrolling amortizes
    /// watchdog and pin-collection overhead across a batch of rows.
    pub(crate) fn row_keys_batch(&self, cb: &Callback, start: usize, end: usize) -> Vec<String> {
        let len = end.saturating_sub(start);
        let Some(vm) = self.vm().filter(|vm| vm.id == cb.vm) else {
            return (start..end).map(|idx| idx.to_string()).collect();
        };
        let f_handle = cb.func;
        self.timed(&vm, |_, session| {
            session
                .with_ctx(|ctx| {
                    let func = ctx.get_fn(f_handle);
                    let mut out = Vec::with_capacity(len);
                    for idx in start..end {
                        match ctx.call_fn_val(func, Val::UNDEFINED, &[Val::from(idx)]) {
                            Ok(v) => {
                                let key = if let Some(s) = ctx.as_str(v) {
                                    s
                                } else if let Some(n) = v.as_f64() {
                                    props::format_num(n)
                                } else {
                                    idx.to_string()
                                };
                                out.push(key);
                            }
                            Err(_) => {
                                out.push(idx.to_string());
                            }
                        }
                    }
                    out
                })
                .unwrap_or_else(|_| (start..end).map(|idx| idx.to_string()).collect())
        })
    }

    pub(crate) fn env(
        &self,
        vm: &Vm,
        surface: Rc<str>,
        dark: bool,
        reduced_motion: bool,
        event_tag: Option<u64>,
    ) -> Rc<Env> {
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
            text: self.options.text,
            weights: self.options.weights,
            prefix: self.prefix.clone(),
            surface,
            list_seq: Cell::new(0),
            each_seq: Cell::new(0),
            nodes: self.nodes.clone(),
            warned: self.warned.clone(),
            colors: vm.colors.clone(),
            text_color: Cell::new(None),
            templates: vm.templates.clone(),
            recording: RefCell::new(None),
        })
    }

    pub(crate) fn render<S: 'static>(&self, name: &str, dark: bool, reduced_motion: bool) -> El {
        if let Some(err) = self.failed.borrow().as_ref() {
            return self.error_el::<S>(&err.message, dark);
        }
        let Some(vm) = self.vm() else {
            return self.error_el::<S>("the script isn't running", dark);
        };
        let module = vm.module_handle();
        self.run_render::<S>(
            &vm,
            Rc::from(name),
            dark,
            reduced_motion,
            self.current_event_tag(),
            false,
            |ctx, view_val| {
                let render = export_fn_in_ctx(ctx, module, name).ok_or_else(|| {
                    let entry_path = self.sources.borrow().entry_path().to_owned();
                    ScriptError::new(
                        ErrorKind::Missing,
                        format!("{entry_path} exports no {name} function"),
                    )
                })?;
                ctx.call_fn_val(render, Val::UNDEFINED, &[view_val])
                    .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))
            },
        )
        .map_or_else(
            |err| self.error_el::<S>(&err.message, dark),
            |el| el.unwrap_or_else(rune::el),
        )
    }
}

pub(crate) fn take_root_opt(ctx: &HostCtx<'_>, out: Val) -> Result<Option<El>, ScriptError> {
    take_node_or_fragment_opt(ctx, out, "a render function")
        .map_err(|msg| ScriptError::new(ErrorKind::Runtime, msg))
}

#[cfg(test)]
#[path = "functions_tests.rs"]
mod tests;
