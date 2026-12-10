//! VM swap, hot-reload state transfer, spare-VM prewarm/disposal, and idle host-buffer trimming
//! for [`crate::script::Inner`].

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use rustc_hash::FxHashSet;

use crate::bridge::Val;
use crate::options::{LogLevel, LogLine, Reload};
use crate::script::{Inner, Script};
use crate::sources::Compiled;
use crate::task;
use crate::ui::host::HostNode;
use crate::ui::{ColorCache, Templates};
use crate::vm::{Base, Setup, Vm, export_fn_in_ctx};
use crate::workers::Shared;
use crate::{Data, ErrorKind, ScriptError};

impl Script {
    /// Earliest scheduled JS timer or deferred-task deadline on this script's frame clock
    /// (in seconds), or `None` when no timer or deferred task is pending.
    #[must_use]
    pub fn next_deadline(&self) -> Option<f64> {
        let due = self.inner.deadline.get();
        due.is_finite().then_some(due)
    }
}

impl Inner {
    /// Swaps in a freshly compiled, unshared bundle and immediately releases any unused `.psbc`
    /// slots (including when `swap` fails).
    pub(crate) fn swap_private(&self, compiled: Compiled) -> Result<Reload, ScriptError> {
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
