//! VM swap, hot-reload state transfer, spare-VM prewarm/disposal, and idle host-buffer trimming
//! for [`crate::script::Inner`].

use std::rc::Rc;
use std::time::Duration;

use crate::bridge::Val;
use crate::options::{LogLevel, Reload};
use crate::script::Inner;
use crate::sources::Compiled;
use crate::task;
use crate::vm::{Base, Setup, Vm, export_fn_in_ctx};
use crate::{Data, ErrorKind, ScriptError};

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

        self.timed(&vm, |vm, session| task::drain_defers(session, &vm.sched));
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
