//! Event dispatch and render plumbing on [`Inner`] for pinned JS functions.

use std::rc::Rc;

use rune::{El, Tx};

use super::args::JsArgs;
use super::{call_js_fn, call_with_view, take_root_opt, ui_disabled, wrong_vm};
use crate::bridge::{HostCtx, Val};
use crate::card::{error_card, row_error};
use crate::handle::JsFn;
use crate::options::RoutedEvent;
use crate::script::{Inner, LogLevel};
use crate::ui::props;
use crate::ui::rows::Spec;
use crate::ui::view::{mix_salt, mix_version, prefixed_key};
use crate::ui::{
    Callback, Event, StagedScrollKind, attach, take_placed_scrolls, with_frame, with_memo_scope,
};
use crate::vm::{Vm, export_fn_in_ctx};
use crate::{ErrorKind, ScriptError};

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

    pub(super) fn error_el<S: 'static>(&self, message: &str, dark: bool) -> El {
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

    fn check_render_fn_ready(&self, f: &JsFn) -> Result<Rc<Vm>, ScriptError> {
        let failed = self.failed.borrow().clone();
        if let Some(err) = failed {
            return Err(err);
        }
        let Some(vm) = self.vm() else {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                "the script isn't running",
            ));
        };
        if vm.id != f.vm_id() {
            return Err(wrong_vm());
        }
        if vm.view.is_none() {
            return Err(ui_disabled());
        }
        Ok(vm)
    }

    pub(crate) fn should_scroll_to(&self, track_key: &str, idx: usize) -> bool {
        self.scroll.borrow().should_scroll_to(track_key, idx)
    }

    pub(crate) fn has_scroll_to(&self, track_key: &str) -> bool {
        self.scroll.borrow().has_scroll_to(track_key)
    }

    pub(crate) fn alloc_scroll_to_id(&self) -> u64 {
        self.scroll.borrow_mut().alloc_scroll_to_id()
    }

    fn commit_scroll_ops(&self, surface: &Rc<str>, ops: Vec<StagedScrollKind>) {
        if ops.is_empty() {
            return;
        }
        let mut queued = false;
        {
            let mut scroll = self.scroll.borrow_mut();
            for op in ops {
                match op {
                    StagedScrollKind::Queue { id, track_key, list_key, row_key, idx, inline } => {
                        scroll.queue_scroll_to(id, Rc::clone(surface), track_key, list_key, row_key, idx, inline);
                        queued = true;
                    }
                    StagedScrollKind::Clear { track_key } => {
                        scroll.clear_scroll_to(&track_key);
                    }
                }
            }
        }
        if queued {
            self.shared.mark();
            self.shared.wake();
        }
    }

    pub(crate) fn rekey_scroll_to(&self, id: u64, new_key: &str) {
        self.scroll.borrow_mut().rekey_scroll_to(id, new_key);
    }

    pub(crate) fn rekey_root(&self, (el, scroll_target): (El, Option<u64>), new_key: &str) -> El {
        if let Some(id) = scroll_target {
            self.rekey_scroll_to(id, new_key);
        }
        el.key(new_key)
    }

    pub(super) fn render_fn_memo(
        &self,
        id: &str,
        version: u64,
        dark: bool,
        f: &JsFn,
        run: impl FnOnce(&Self, Rc<str>) -> Result<Option<(El, Option<u64>)>, ScriptError>,
    ) -> Result<Option<El>, ScriptError> {
        self.dark.set(dark);
        self.check_render_fn_ready(f)?;
        let tag = self.current_event_tag();
        let salt_before = self.salt.get();
        let generation = self.absent_renders.borrow().generation(id);
        let salt = mix_salt(salt_before, dark, self.effective_reduced_motion(), tag);
        let combined = mix_version(version, salt, generation);
        let memo_id = prefixed_key(&self.prefix, id, tag);
        enum Outcome {
            Hit,
            Present,
            Absent,
            Failed(ScriptError),
        }
        let mut outcome = Outcome::Hit;
        let built = rune::memo::memo_with_hash(memo_id.as_str(), combined, || {
            match run(self, Rc::from(id)) {
                Ok(Some(root)) => {
                    outcome = Outcome::Present;
                    self.rekey_root(root, memo_id.as_str())
                }
                Ok(None) => {
                    outcome = Outcome::Absent;
                    rune::el()
                }
                Err(err) => {
                    outcome = Outcome::Failed(err);
                    rune::el()
                }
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
    ) -> Result<Option<(El, Option<u64>)>, ScriptError> {
        let Some(view_handle) = vm.view else {
            return Err(ui_disabled());
        };
        let env = self.env(vm, surface, dark, reduced_motion, event_tag);
        let built = with_frame(attach::<S>(), Rc::clone(&env), || {
            let res = self.timed(vm, |vm, session| -> Result<Option<(El, Option<u64>)>, ScriptError> {
                session
                    .with_ctx(|ctx| -> Result<Option<(El, Option<u64>)>, ScriptError> {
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
            });
            if res.is_ok() {
                self.commit_scroll_ops(&env.surface, take_placed_scrolls());
            }
            res
        });
        let memo_failed = env.memo_failed.get();
        if Rc::strong_count(&env) == 1
            && Rc::weak_count(&env) == 0
            && let Ok(mut slot) = vm.env_cache.try_borrow_mut()
            && slot.is_none()
        {
            *slot = Some(env);
        }
        let mut m = self.metrics.get();
        if is_row {
            m.rows += 1;
        } else {
            m.renders += 1;
        }
        self.metrics.set(m);
        self.note_schedule(vm);
        if memo_failed {
            self.bump_salt();
        }
        built.inspect_err(|err| {
            self.log(LogLevel::Error, &err.message);
            if !is_row {
                self.bump_salt();
            }
        })
    }

    pub(super) fn try_render_with_slice<S: 'static>(
        &self,
        surface: Rc<str>,
        dark: bool,
        f: &JsFn,
        args: impl JsArgs,
    ) -> Result<Option<(El, Option<u64>)>, ScriptError> {
        let vm = self.check_render_fn_ready(f)?;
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
                args.with_vals(ctx, |ctx, extra| {
                    let func = ctx.get_fn(handle);
                    call_with_view(ctx, func, view_val, extra)
                })
            },
        )
    }

    /// Calls `renderRow(i)` with 0-based index `i`.
    pub(crate) fn row<S: 'static>(&self, spec: &Spec, i: usize, row_id: &str) -> (El, Option<u64>) {
        let Some(vm) = self.vm().filter(|vm| vm.id == spec.render.vm) else {
            return (rune::el(), None);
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
                with_memo_scope(row_id, || {
                    let func = ctx.get_fn(f_handle);
                    call_js_fn(ctx, func, &[Val::from(i)])
                })
            },
        )
        .map_or_else(
            |err| (row_error(&err.message), None),
            |root| root.unwrap_or_else(|| (rune::el(), None)),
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
        let out = self.timed(&vm, |_, session| {
            session
                .with_ctx(|ctx| {
                    let func = ctx.get_fn(f_handle);
                    let mut out = Vec::with_capacity(len);
                    for idx in start..end {
                        let key = match ctx.call_fn_val(func, Val::UNDEFINED, &[Val::from(idx)]) {
                            Ok(v) => ctx
                                .as_str(v)
                                .or_else(|| v.as_f64().map(props::format_num))
                                .unwrap_or_else(|| idx.to_string()),
                            Err(_) => idx.to_string(),
                        };
                        out.push(key);
                    }
                    out
                })
                .unwrap_or_else(|_| (start..end).map(|idx| idx.to_string()).collect())
        });
        self.note_schedule(&vm);
        out
    }

    pub(crate) fn render<S: 'static>(
        &self,
        name: &str,
        dark: bool,
        reduced_motion: bool,
    ) -> (El, Option<u64>) {
        let failed = self.failed.borrow().clone();
        if let Some(err) = failed {
            return (self.error_el::<S>(&err.message, dark), None);
        }
        let Some(vm) = self.vm() else {
            return (self.error_el::<S>("the script isn't running", dark), None);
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
                call_js_fn(ctx, render, &[view_val])
            },
        )
        .map_or_else(
            |err| (self.error_el::<S>(&err.message, dark), None),
            |root| root.unwrap_or_else(|| (rune::el(), None)),
        )
    }

    /// Dry-renders `name(view)` on an uncommitted candidate `vm` without mutating the live VM's
    /// scroll queue, failure state, memo salt, or render metrics.
    pub(crate) fn dry_render_surface(
        &self,
        vm: &Vm,
        entry_path: &str,
        name: &str,
    ) -> Result<(), ScriptError> {
        let Some(view_handle) = vm.view else {
            return Err(ui_disabled());
        };
        let dark = self.dark.get();
        let reduced_motion = self.effective_reduced_motion();
        let prev_salt = self.salt.get();
        self.salt.set(prev_salt.wrapping_add(1));
        let env = self.env(vm, Rc::from(name), dark, reduced_motion, None);
        self.salt.set(prev_salt);
        let module = vm.module_handle();
        with_frame(attach::<()>(), env, || {
            let res = self.timed(vm, |vm, session| -> Result<(), ScriptError> {
                session
                    .with_ctx(|ctx| -> Result<(), ScriptError> {
                        let view_val = ctx.get_val(view_handle);
                        if vm.last_dark.get() != Some(dark) {
                            ctx.obj_set_str(view_val, "dark", Val::bool(dark));
                            vm.last_dark.set(Some(dark));
                        }
                        if vm.last_reduced_motion.get() != Some(reduced_motion) {
                            ctx.obj_set_str(view_val, "reducedMotion", Val::bool(reduced_motion));
                            vm.last_reduced_motion.set(Some(reduced_motion));
                        }
                        let render = export_fn_in_ctx(ctx, module, name).ok_or_else(|| {
                            ScriptError::new(
                                ErrorKind::Missing,
                                format!("{entry_path} exports no {name} function"),
                            )
                        })?;
                        let out = call_js_fn(ctx, render, &[view_val])?;
                        let _ = take_root_opt(ctx, out)?;
                        Ok(())
                    })
                    .map_err(ScriptError::from)?
            });
            let _ = take_placed_scrolls();
            res
        })
    }
}
