//! Running pinned JS functions ([`JsFn`]) held by the host: rendering surfaces, spawning tasks,
//! and evaluating synchronous queries under the same watchdog, metrics, and error handling.

use std::rc::Rc;
use std::time::Duration;

use rune::{El, Tx};

mod args;
mod inner;

use self::args::{BuildArgs, JsArgs};
pub(crate) use self::args::{DataArgs, with_data_vals};
use crate::bridge::{HostCtx, Val};
use crate::handle::{JsFn, JsObj};
use crate::options::EventRouter;
use crate::script::{Inner, LogLevel, Reload};
use crate::sources::{Compiled, Sources};
use crate::ui::nodes::take_node_or_fragment_opt;
use crate::vm::Vm;
use crate::{Data, ErrorKind, Script, ScriptError};

fn wrong_vm() -> ScriptError {
    ScriptError::new(ErrorKind::Missing, "function belongs to a previous VM")
}

fn ui_disabled() -> ScriptError {
    ScriptError::new(
        ErrorKind::Missing,
        "UI is disabled for this script (ScriptOptions::with_ui(false))",
    )
}

fn call_js_fn(ctx: &mut HostCtx<'_>, func: Val, args: &[Val]) -> Result<Val, ScriptError> {
    ctx.call_fn_val(func, Val::UNDEFINED, args)
        .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))
}

fn call_with_view(
    ctx: &mut HostCtx<'_>,
    func: Val,
    view_val: Val,
    extra: &[Val],
) -> Result<Val, ScriptError> {
    if extra.len() < 8 {
        let mut call_args = [Val::UNDEFINED; 8];
        call_args[0] = view_val;
        call_args[1..=extra.len()].copy_from_slice(extra);
        call_js_fn(ctx, func, &call_args[..=extra.len()])
    } else {
        let mut call_args = Vec::with_capacity(1 + extra.len());
        call_args.push(view_val);
        call_args.extend_from_slice(extra);
        call_js_fn(ctx, func, &call_args)
    }
}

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
                i.try_render_with_slice::<S>(surface, dark, f, args)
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
                i.try_render_with_slice::<S>(surface, dark, f, BuildArgs(build_args))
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
        self.inner.dark.set(dark);
        self.inner
            .try_render_with_slice::<S>(Rc::from("fn"), dark, f, args)
            .map(|opt| opt.map(|(el, _)| el))
    }

    /// Renders `f(view, ...args)` uncached with custom zero-copy JS argument construction.
    /// Follows the same optional-node and error contract as [`Script::try_render_fn`].
    pub fn try_render_fn_with<S: 'static>(
        &self,
        dark: bool,
        f: &JsFn,
        build_args: impl FnOnce(&mut HostCtx<'_>) -> Vec<Val>,
    ) -> Result<Option<El>, ScriptError> {
        self.inner.dark.set(dark);
        self.inner
            .try_render_with_slice::<S>(Rc::from("fn"), dark, f, BuildArgs(build_args))
            .map(|opt| opt.map(|(el, _)| el))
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
        self.spawn_fn_with_slice(f, args, tx)
    }

    /// Runs `f(...args)` as a task with custom zero-copy JS argument construction.
    pub fn spawn_fn_with<A: AsRef<[Val]>>(
        &self,
        f: &JsFn,
        build_args: impl FnOnce(&mut HostCtx<'_>) -> A,
        tx: Option<&mut Tx>,
    ) -> Result<(), ScriptError> {
        self.spawn_fn_with_slice(f, BuildArgs(build_args), tx)
    }

    fn spawn_fn_with_slice(
        &self,
        f: &JsFn,
        args: impl JsArgs,
        tx: Option<&mut Tx>,
    ) -> Result<(), ScriptError> {
        let handle = f.handle();
        let vm_id = f.vm_id();
        let ran = self.inner.enter(tx, |vm, session| {
            if vm.id != vm_id {
                return Err(wrong_vm());
            }
            let run_task = vm.run_task;
            session
                .with_ctx(|ctx| {
                    args.with_vals(ctx, |ctx, js_args| {
                        let fn_val = ctx.get_fn(handle);
                        Vm::spawn_task_in_ctx(ctx, run_task, fn_val, js_args)
                    })
                })
                .map_err(ScriptError::from)?
        });
        ran.unwrap_or_else(|| Err(self.inner.not_running()))
    }

    /// Evaluates `f(...args)` synchronously without bumping script version, returning [`Data`].
    pub fn eval_fn(&self, f: &JsFn, args: &[Data]) -> Result<Data, ScriptError> {
        self.eval_fn_with_slice(f, args, |ctx, val| Data::from_val(ctx, val))
    }

    /// Evaluates `f(...args)` synchronously with custom zero-copy argument builder and result reader.
    pub fn eval_fn_with<R, A: AsRef<[Val]>>(
        &self,
        f: &JsFn,
        build_args: impl FnOnce(&mut HostCtx<'_>) -> A,
        read_out: impl FnOnce(&mut HostCtx<'_>, Val) -> R,
    ) -> Result<R, ScriptError> {
        self.eval_fn_with_slice(f, BuildArgs(build_args), read_out)
    }

    fn eval_fn_with_slice<R>(
        &self,
        f: &JsFn,
        args: impl JsArgs,
        read_out: impl FnOnce(&mut HostCtx<'_>, Val) -> R,
    ) -> Result<R, ScriptError> {
        let Some(vm) = self.inner.vm() else {
            return Err(self.inner.not_running());
        };
        if vm.id != f.vm_id() {
            return Err(wrong_vm());
        }
        let handle = f.handle();
        let Some(out) = self
            .inner
            .try_timed(&vm, |_, session| -> Result<R, ScriptError> {
                session
                    .with_ctx(|ctx| -> Result<R, ScriptError> {
                        let val = args.with_vals(ctx, |ctx, js_args| {
                            let func = ctx.get_fn(handle);
                            call_js_fn(ctx, func, js_args)
                        })?;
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
            .inspect_err(|e| self.inner.note_reload_error(e))?;
        report.compile = compile;
        *self.inner.sources.borrow_mut() = sources;
        self.inner.note_reload(report);
        Ok(report)
    }

    /// Like [`Script::reload_compiled`], skipping `saveHotState()` and `loadHotState(state)` so
    /// hosts can recover from incompatible hot state.
    pub fn reload_compiled_cold(
        &self,
        sources: Sources,
        compiled: Compiled,
        compile: Duration,
    ) -> Result<Reload, ScriptError> {
        let mut report = self
            .inner
            .swap_with(compiled, false)
            .inspect_err(|e| self.inner.note_reload_error(e))?;
        report.compile = compile;
        *self.inner.sources.borrow_mut() = sources;
        self.inner.note_reload(report);
        Ok(report)
    }
}

pub(crate) fn take_root_opt(
    ctx: &HostCtx<'_>,
    out: Val,
) -> Result<Option<(El, Option<u64>)>, ScriptError> {
    take_node_or_fragment_opt(ctx, out, "a render function")
        .map_err(|msg| ScriptError::new(ErrorKind::Runtime, msg))
}

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "functions_tests.rs"]
mod tests;
