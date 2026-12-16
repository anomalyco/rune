//! One PsychoScript VM: sandboxed globals (`task`, `console`, `setTimeout`/`clearTimeout`,
//! `setInterval`/`clearInterval`, `AbortController`, `AbortSignal`, `require`), `@rune/ui`,
//! `@rune/signal`, host bindings, and the loaded entry module.

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, hash_map::Entry};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use psychoscript::{Clock, Limits};
use rune_core::fx::FxHashMap;

use crate::bridge::{FnHandle, HostCtx, Session, Val, ValHandle};
use crate::error::{JsError, JsResult};
use crate::handle::JsObj;
use crate::require::ModuleLoader;
use crate::sources::Compiled;
use crate::task::{self, Sched};
use crate::ui::host::HostNode;
use crate::ui::nodes::{install_builtins, install_host_nodes};
use crate::ui::view::{view_handler, view_memo};
use crate::workers::Shared;
use crate::{Completer, Data, ErrorKind, LogLevel, ScriptError};

#[cfg(feature = "compiler")]
const PRELUDE_PSBC: &[u8] = include_bytes!("prelude.psbc");
#[cfg(not(feature = "compiler"))]
const PRELUDE_PSBC: &[u8] = include_bytes!("prelude_stripped.psbc");

static PRELUDE_BASE: OnceLock<Result<psychoscript::Runtime, String>> = OnceLock::new();
static RUNTIME_CACHE: OnceLock<Mutex<FxHashMap<(u64, u64), psychoscript::Runtime>>> =
    OnceLock::new();

/// Approximate Rust-heap bytes permanently retained by the process-wide `prelude.js` `BootImage`
/// and cached `psychoscript::Runtime` configurations (`PRELUDE_BASE`, `RUNTIME_CACHE`, and
/// `bridge`'s `RUNTIME_CACHE`), deduplicating shared `Arc` allocations against `seen_shared` using
/// the same pointer keys as [`Script::allocated_bytes_dedup`](crate::Script::allocated_bytes_dedup)
/// and [`Script::host_retained_bytes_dedup`](crate::Script::host_retained_bytes_dedup).
///
/// Read-only: never initializes any process-wide runtime or `BootImage` cache eagerly, never
/// boots a probe VM, and returns `0` when no runtime cache has been initialized yet.
#[must_use]
pub fn boot_image_retained_bytes_dedup(seen_shared: &mut HashSet<usize>) -> usize {
    let mut bytes = 0usize;
    if let Some(base) = PRELUDE_BASE.get() {
        match base {
            Ok(base_rt) => {
                bytes = bytes.saturating_add(base_rt.retained_bytes_dedup(seen_shared));
            }
            Err(msg) => {
                if seen_shared.insert(std::ptr::from_ref(msg).addr()) {
                    bytes = bytes.saturating_add(msg.capacity());
                }
            }
        }
    }
    if let Some(cache) = RUNTIME_CACHE.get()
        && let Some(map) = crate::bridge::try_lock_unpoisoned(cache)
    {
        if seen_shared.insert(std::ptr::from_ref(cache).addr()) {
            let entry_bytes = std::mem::size_of::<((u64, u64), psychoscript::Runtime)>() + 1;
            bytes = bytes.saturating_add(map.capacity().saturating_mul(entry_bytes));
        }
        for rt in map.values() {
            bytes = bytes.saturating_add(rt.retained_bytes_dedup(seen_shared));
        }
    }
    bytes.saturating_add(crate::bridge::cached_runtimes_retained_bytes_dedup(
        seen_shared,
    ))
}

/// Approximate Rust-heap bytes permanently retained by the process-wide `prelude.js` `BootImage`
/// and cached `psychoscript::Runtime` configurations, even when zero
/// [`Script`](crate::Script) VMs are currently live.
///
/// Delegates to [`boot_image_retained_bytes_dedup`] with a fresh `HashSet`. When summing across
/// live or prewarmed scripts, share one `seen_shared` set between
/// [`boot_image_retained_bytes_dedup`],
/// [`Script::allocated_bytes_dedup`](crate::Script::allocated_bytes_dedup), and
/// [`Script::host_retained_bytes_dedup`](crate::Script::host_retained_bytes_dedup) so shared
/// `BootImage` prototypes are counted once.
#[must_use]
pub fn boot_image_retained_bytes() -> usize {
    let mut seen_shared = HashSet::new();
    boot_image_retained_bytes_dedup(&mut seen_shared)
}

/// Base `psychoscript::Runtime` holding `prelude.js` as a build-time precompiled boot module.
///
/// Cloning this base and applying per-script [`Limits`] preserves the shared `BootImage` cache
/// inside `psychoscript::Runtime`, so `prelude.psbc` is decoded once per process without invoking
/// the JavaScript compiler, its lazy built-in `console` slot is retired once at boot, and all VMs
/// share its immutable `Arc<FuncProto>` bytecode while instantiating mutable prelude objects per
/// VM above `snapshot_base.heap`.
fn prelude_base_runtime() -> Result<&'static psychoscript::Runtime, ScriptError> {
    match PRELUDE_BASE.get_or_init(|| {
        let compiled = psychoscript::CompiledModule::from_bytes(PRELUDE_PSBC)
            .map_err(|err| format!("failed to decode embedded prelude.psbc: {err}"))?;
        Ok(psychoscript::Runtime::make().boot_modules([compiled]))
    }) {
        Ok(rt) => Ok(rt),
        Err(msg) => Err(ScriptError::new(ErrorKind::Runtime, msg.clone())),
    }
}

fn prelude_runtime(
    memory_limit: usize,
    slice_ms: u64,
) -> Result<psychoscript::Runtime, ScriptError> {
    let max_heap_bytes = memory_limit.max(1) as u64;
    let slice_ms = slice_ms.max(1);
    let cache = RUNTIME_CACHE.get_or_init(|| Mutex::new(FxHashMap::default()));
    {
        let map = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rt) = map.get(&(max_heap_bytes, slice_ms)) {
            return Ok(rt.clone());
        }
    }
    let rt = prelude_base_runtime()?.clone().limits(Limits {
        clock: Clock::ThreadCpu,
        max_heap_bytes: Some(max_heap_bytes),
        slice_ms: Some(slice_ms),
        ..Default::default()
    });
    let (cached, evicted, unused_rt) = {
        let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
        let evicted = (map.len() >= 64).then(|| std::mem::take(&mut *map));
        match map.entry((max_heap_bytes, slice_ms)) {
            Entry::Occupied(entry) => (entry.get().clone(), evicted, Some(rt)),
            Entry::Vacant(entry) => {
                let cloned = rt.clone();
                entry.insert(rt);
                (cloned, evicted, None)
            }
        }
    };
    drop(evicted);
    drop(unused_rt);
    Ok(cached)
}

pub(crate) struct Vm {
    pub(crate) session: RefCell<Session>,
    pub(crate) id: u64,
    pub(crate) module: RefCell<Option<ValHandle>>,
    pub(crate) view: Option<ValHandle>,
    pub(crate) last_dark: Cell<Option<bool>>,
    pub(crate) last_reduced_motion: Cell<Option<bool>>,
    pub(crate) templates: Rc<RefCell<crate::ui::Templates>>,
    pub(crate) colors: Rc<RefCell<crate::ui::ColorCache>>,
    pub(crate) env_cache: RefCell<Option<Rc<crate::ui::Env>>>,
    signals: Rc<RefCell<FxHashMap<String, FnHandle>>>,
    pub(crate) run_task: FnHandle,
    dispose_abort: FnHandle,
    disposed: Cell<bool>,
}

impl Drop for Vm {
    fn drop(&mut self) {
        self.abort_dispose("disposed");
    }
}

/// Host registration context passed to [`ScriptOptions::setup`](crate::ScriptOptions::setup).
pub struct Host<'a> {
    ctx: HostCtx<'a>,
    modules: &'a Rc<RefCell<FxHashMap<String, ValHandle>>>,
    signals: &'a Rc<RefCell<FxHashMap<String, FnHandle>>>,
    prelude_signal: FnHandle,
    prelude_script_signal: FnHandle,
    dispose_signal: ValHandle,
    touched_ui: Cell<bool>,
}

impl<'a> Host<'a> {
    /// Borrows the live [`HostCtx`] for building JS objects, functions, and reading values.
    pub fn ctx(&mut self) -> &mut HostCtx<'a> {
        &mut self.ctx
    }

    /// Registers a module so `require(name)` returns `value` (e.g. `"@app/host"`, `"@app/state"`).
    pub fn register_module(&mut self, name: &str, value: Val) {
        if name == "@rune/ui" {
            self.touched_ui.set(true);
        }
        let handle = self.ctx.pin_val(value);
        if let Some(old) = self.modules.borrow_mut().insert(name.to_owned(), handle) {
            self.ctx.unpin_val(old);
        }
    }

    /// Returns a previously registered module's value (e.g. `"@rune/ui"`).
    pub fn get_module(&self, name: &str) -> Option<Val> {
        if name == "@rune/ui" {
            self.touched_ui.set(true);
        }
        let h = self.modules.borrow().get(name).copied()?;
        Some(self.ctx.get_val(h))
    }

    /// Sets a global variable visible to every module loaded in this VM.
    pub fn global(&mut self, name: &str, value: Val) {
        self.ctx.set_global(name, value);
    }

    /// Creates a host `Signal` (`Connect`, `Once`, `Wait`) fired via [`Script::fire`](crate::Script::fire).
    pub fn signal(&mut self, name: &str) -> JsResult<Val> {
        let f = self.ctx.get_fn(self.prelude_signal);
        let pair = self
            .ctx
            .call_fn_val(f, Val::UNDEFINED, &[])
            .map_err(|e| JsError::runtime(self.ctx.format_val(e)))?;
        let sig = self
            .ctx
            .obj_get_str(pair, "signal")
            .ok_or_else(|| JsError::runtime("prelude signal missing"))?;
        let fire_val = self
            .ctx
            .obj_get_str(pair, "fire")
            .ok_or_else(|| JsError::runtime("prelude signal fire missing"))?;
        let fire = self
            .ctx
            .pin_fn(fire_val)
            .ok_or_else(|| JsError::runtime("prelude signal fire not callable"))?;
        if let Some(old) = self.signals.borrow_mut().insert(name.to_owned(), fire) {
            self.ctx.unpin_fn(old);
        }
        Ok(sig)
    }

    /// Returns the `scriptSignal()` constructor function (`require("@rune/signal").new`).
    pub fn script_signal(&self) -> Val {
        self.ctx.get_fn(self.prelude_script_signal)
    }

    /// Returns the per-VM disposal `AbortSignal` (also exposed as `task.signal`), aborted on hot
    /// reload or VM teardown.
    pub fn dispose_signal(&self) -> Val {
        self.ctx.get_val(self.dispose_signal)
    }

    /// Creates a JS function returning a native `Promise` settled when `start` finishes its [`Completer`].
    pub fn async_function(
        &mut self,
        name: &str,
        start: impl Fn(&mut HostCtx<'_>, Vec<Val>, Completer) -> JsResult<()> + 'static,
    ) -> JsResult<Val> {
        let wrapped = self.ctx.async_fn(name, move |ctx, args, done| {
            let mut user_args = Vec::with_capacity(args.len());
            for i in 0..args.len() {
                user_args.push(args.get(i));
            }
            start(ctx, user_args, done).map_err(|err| err.to_val(ctx))
        });
        if !self.ctx.is_fn(wrapped) {
            return Err(JsError::runtime("failed to wrap async host function"));
        }
        Ok(wrapped)
    }
}

pub(crate) struct Setup {
    pub(crate) shared: Arc<Shared>,
    pub(crate) memory_limit: usize,
    pub(crate) slice_ms: u64,
    pub(crate) ui: bool,
    pub(crate) nodes: Rc<[HostNode]>,
    pub(crate) host: Option<Rc<crate::options::SetupFn>>,
    pub(crate) log: Rc<dyn Fn(LogLevel, String)>,
}

/// Prewarmed VM state before script files are loaded (reusable across hot reloads).
pub(crate) struct Base {
    session: Session,
    id: u64,
    view: Option<ValHandle>,
    modules: Rc<RefCell<FxHashMap<String, ValHandle>>>,
    signals: Rc<RefCell<FxHashMap<String, FnHandle>>>,
    run_task: FnHandle,
    dispose_abort: FnHandle,
}

impl Base {
    pub(crate) fn new(setup: Setup) -> Result<Base, ScriptError> {
        let rt = prelude_runtime(setup.memory_limit, setup.slice_ms)?;
        let mut session = Session::start_with_runtime(&rt).map_err(ScriptError::from)?;

        let id = session.vm_id();
        session.set_user_data(Sched::new(setup.shared, 0.0));

        let modules: Rc<RefCell<FxHashMap<String, ValHandle>>> = Rc::default();
        let signals: Rc<RefCell<FxHashMap<String, FnHandle>>> = Rc::default();

        let ui_enabled = setup.ui;
        let nodes = setup.nodes;
        let host_setup = setup.host;
        let log_fn = setup.log;

        let (view, run_task, dispose_abort) = session
            .with_ctx(
                |ctx| -> Result<(Option<ValHandle>, FnHandle, FnHandle), ScriptError> {
                    // `prelude.js` bytecode is shared via `BootImage`; clear its factory global
                    // immediately and instantiate this VM's mutable prelude objects above
                    // `snapshot_base.heap` so heap metering and GC track script mutations.
                    let init_fn = ctx.get_global("__rune_prelude_init").ok_or_else(|| {
                        ScriptError::new(ErrorKind::Runtime, "prelude.__rune_prelude_init missing")
                    })?;
                    ctx.set_global("__rune_prelude_init", Val::UNDEFINED);
                    let bridge = task::build_host_bridge(ctx, log_fn);
                    let prelude = ctx
                        .call_fn_val(init_fn, Val::UNDEFINED, &[bridge])
                        .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;

                    let get = |ctx: &HostCtx<'_>, k: &str| {
                        ctx.obj_get_str(prelude, k).unwrap_or(Val::UNDEFINED)
                    };
                    let task_val = get(ctx, "task");
                    let console_val = get(ctx, "console");
                    let set_timeout_val = get(ctx, "setTimeout");
                    let clear_timeout_val = get(ctx, "clearTimeout");
                    let set_interval_val = get(ctx, "setInterval");
                    let clear_interval_val = get(ctx, "clearInterval");
                    let abort_ctrl_val = get(ctx, "AbortController");
                    let abort_sig_val = get(ctx, "AbortSignal");
                    let dispose_sig_val = get(ctx, "disposeSignal");
                    let abort_dispose_val = get(ctx, "abortDispose");
                    let sig_val = get(ctx, "signal");
                    let script_sig_val = get(ctx, "scriptSignal");
                    let async_val = get(ctx, "asyncFn");
                    let install_lazy_val = get(ctx, "installLazyHostNodes");
                    let make_jsx_val = get(ctx, "makeJsx");
                    let run_task_val = get(ctx, "runTask");

                    let sig_fn = ctx.pin_fn(sig_val).ok_or_else(|| {
                        ScriptError::new(ErrorKind::Runtime, "prelude.signal missing")
                    })?;
                    let script_sig_fn = ctx.pin_fn(script_sig_val).ok_or_else(|| {
                        ScriptError::new(ErrorKind::Runtime, "prelude.scriptSignal missing")
                    })?;
                    let async_fn = ctx.pin_fn(async_val).ok_or_else(|| {
                        ScriptError::new(ErrorKind::Runtime, "prelude.asyncFn missing")
                    })?;
                    let run_task_fn = ctx.pin_fn(run_task_val).ok_or_else(|| {
                        ScriptError::new(ErrorKind::Runtime, "prelude.runTask missing")
                    })?;
                    let dispose_abort_fn = ctx.pin_fn(abort_dispose_val).ok_or_else(|| {
                        ScriptError::new(ErrorKind::Runtime, "prelude.abortDispose missing")
                    })?;
                    let dispose_signal = ctx.pin_val(dispose_sig_val);

                    ctx.with_user_data_mut::<Sched, _>(|s| s.set_prelude_async(async_fn));

                    ctx.set_global("task", task_val);
                    ctx.set_global("console", console_val);
                    ctx.set_global("setTimeout", set_timeout_val);
                    ctx.set_global("clearTimeout", clear_timeout_val);
                    ctx.set_global("setInterval", set_interval_val);
                    ctx.set_global("clearInterval", clear_interval_val);
                    ctx.set_global("AbortController", abort_ctrl_val);
                    ctx.set_global("AbortSignal", abort_sig_val);

                    let signal_mod = ctx.new_object(1);
                    let ssf = ctx.get_fn(script_sig_fn);
                    ctx.obj_set_str(signal_mod, "new", ssf);

                    let (view, orig_ui_pin, orig_ui_id, host_node_state) = if ui_enabled {
                        let ui_mod = ctx.new_object(18 + nodes.len());
                        install_builtins(ctx, ui_mod);
                        let lazy_state = install_host_nodes(ctx, ui_mod, install_lazy_val, &nodes)?;

                        let view_obj = ctx.new_object(4);
                        let memo_fn = ctx.new_static_fn("Memo", view_memo);
                        let handler_fn = ctx.new_static_fn("Handler", view_handler);
                        ctx.obj_set_str(view_obj, "Memo", memo_fn);
                        ctx.obj_set_str(view_obj, "Handler", handler_fn);
                        ctx.obj_set_str(view_obj, "dark", Val::bool(false));
                        ctx.obj_set_str(view_obj, "reducedMotion", Val::bool(false));

                        let ui_handle = ctx.pin_val(ui_mod);
                        let ui_identity_pin = ctx.pin_val(ui_mod);
                        let ui_id = ctx.obj_id(ui_mod);
                        {
                            let mut m = modules.borrow_mut();
                            m.insert("@rune/signal".to_owned(), ctx.pin_val(signal_mod));
                            m.insert("@rune/ui".to_owned(), ui_handle);
                        }
                        (
                            Some(ctx.pin_val(view_obj)),
                            Some(ui_identity_pin),
                            ui_id,
                            lazy_state,
                        )
                    } else {
                        modules
                            .borrow_mut()
                            .insert("@rune/signal".to_owned(), ctx.pin_val(signal_mod));
                        (None, None, None, Val::NULL)
                    };

                    let mut touched_ui = false;
                    let setup_res = if let Some(host_setup) = host_setup {
                        let mut host = Host {
                            ctx: ctx.reborrow(),
                            modules: &modules,
                            signals: &signals,
                            prelude_signal: sig_fn,
                            prelude_script_signal: script_sig_fn,
                            dispose_signal,
                            touched_ui: Cell::new(false),
                        };
                        let res = host_setup(&mut host);
                        touched_ui = host.touched_ui.get();
                        res
                    } else {
                        Ok(())
                    };
                    // Release bootstrap-only roots; `signal_mod` and `task.signal` keep live refs.
                    ctx.unpin_fn(sig_fn);
                    ctx.unpin_fn(script_sig_fn);
                    ctx.unpin_val(dispose_signal);
                    if let Err(err) = setup_res {
                        if let Some(pin) = orig_ui_pin {
                            ctx.unpin_val(pin);
                        }
                        return Err(err.into());
                    }

                    let active_ui_live = ui_enabled
                        .then(|| modules.borrow().get("@rune/ui").copied())
                        .flatten()
                        .map(|h| ctx.get_val(h));
                    let same_ui = active_ui_live
                        .is_some_and(|v| orig_ui_id.is_some() && orig_ui_id == ctx.obj_id(v));
                    if let Some(pin) = orig_ui_pin {
                        ctx.unpin_val(pin);
                    }
                    if let Some(ui_live) = active_ui_live {
                        let state_arg = if same_ui { host_node_state } else { Val::NULL };
                        let jsx_pair = ctx
                            .call_fn_val(
                                make_jsx_val,
                                Val::UNDEFINED,
                                &[ui_live, state_arg, Val::bool(touched_ui)],
                            )
                            .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;
                        let jsx_fn = ctx.obj_get_str(jsx_pair, "h").unwrap_or(Val::UNDEFINED);
                        let frag_val = ctx
                            .obj_get_str(jsx_pair, "Fragment")
                            .unwrap_or(Val::UNDEFINED);
                        ctx.obj_set_str(ui_live, "h", jsx_fn);
                        ctx.obj_set_str(ui_live, "Fragment", frag_val);
                        ctx.set_global("__rune_jsx", jsx_fn);
                        ctx.set_global("__rune_frag", frag_val);
                    }

                    Ok((view, run_task_fn, dispose_abort_fn))
                },
            )
            .map_err(ScriptError::from)??;

        Ok(Base {
            session,
            id,
            view,
            modules,
            signals,
            run_task,
            dispose_abort,
        })
    }

    /// Aborts this prewarmed base's disposal `AbortSignal` (`task.signal`) when discarded without
    /// being promoted into a live [`Vm`].
    pub(crate) fn abort_dispose(&mut self, reason: &str) -> Vec<ScriptError> {
        abort_dispose_session(&mut self.session, self.dispose_abort, reason)
    }

    /// Lower-bound Rust-heap bytes retained by this prewarmed spare VM (session slabs and
    /// shared `Arc`s deduplicated via `seen_shared`, plus host module and signal lookup tables).
    pub(crate) fn retained_bytes(
        &self,
        seen_shared: &mut std::collections::HashSet<usize>,
    ) -> usize {
        const RC_HEADER: usize = 2 * std::mem::size_of::<usize>();
        let alloc = self.session.allocated_bytes_dedup(seen_shared);
        let mut bytes = alloc
            .total()
            .saturating_add(self.session.host_retained_bytes(seen_shared));
        if seen_shared.insert(Rc::as_ptr(&self.modules) as usize) {
            bytes = bytes.saturating_add(
                RC_HEADER + std::mem::size_of::<RefCell<FxHashMap<String, ValHandle>>>(),
            );
            if let Ok(m) = self.modules.try_borrow() {
                bytes = bytes
                    .saturating_add(
                        m.capacity()
                            .saturating_mul(std::mem::size_of::<(String, ValHandle)>() + 1),
                    )
                    .saturating_add(m.keys().map(String::capacity).sum::<usize>());
            }
        }
        if seen_shared.insert(Rc::as_ptr(&self.signals) as usize) {
            bytes = bytes.saturating_add(
                RC_HEADER + std::mem::size_of::<RefCell<FxHashMap<String, FnHandle>>>(),
            );
            if let Ok(s) = self.signals.try_borrow() {
                bytes = bytes
                    .saturating_add(
                        s.capacity()
                            .saturating_mul(std::mem::size_of::<(String, FnHandle)>() + 1),
                    )
                    .saturating_add(s.keys().map(String::capacity).sum::<usize>());
            }
        }
        bytes
    }
}

fn abort_dispose_session(
    session: &mut Session,
    dispose_abort: FnHandle,
    reason: &str,
) -> Vec<ScriptError> {
    session
        .with_ctx(|ctx| {
            let f = ctx.get_fn(dispose_abort);
            let msg = ctx.new_str(reason);
            ctx.call_fn_val(f, Val::UNDEFINED, &[msg]).ok();
        })
        .ok();
    task::clear_defers(session);
    session
        .with_user_data_mut::<Sched, _>(|s| std::mem::take(&mut s.errors))
        .unwrap_or_default()
}

impl Vm {
    pub(crate) fn new(
        base: Base,
        compiled: &Compiled,
        clock: f64,
    ) -> Result<(Vm, Rc<ModuleLoader>), ScriptError> {
        let Base {
            mut session,
            id,
            view,
            modules,
            signals,
            run_task,
            dispose_abort,
        } = base;
        session.with_user_data_mut::<Sched, _>(|s| s.set_clock(clock));
        let loader = ModuleLoader::new(compiled.clone(), modules);
        let entry = compiled.entry.clone();
        session
            .with_ctx(|ctx| {
                let root_require = loader.make_require(ctx, entry);
                ctx.set_global("require", root_require);
            })
            .map_err(ScriptError::from)?;
        let vm = Vm {
            session: RefCell::new(session),
            id,
            module: RefCell::new(None),
            view,
            last_dark: Cell::new(None),
            last_reduced_motion: Cell::new(None),
            templates: Rc::default(),
            colors: Rc::default(),
            env_cache: RefCell::new(None),
            signals,
            run_task,
            dispose_abort,
            disposed: Cell::new(false),
        };
        Ok((vm, loader))
    }

    /// Aborts the VM's disposal `AbortSignal` (`task.signal`) once on hot reload or teardown,
    /// returning any errors reported by abort listeners.
    pub(crate) fn abort_dispose(&self, reason: &str) -> Vec<ScriptError> {
        if self.disposed.replace(true) {
            return Vec::new();
        }
        let Ok(mut session) = self.session.try_borrow_mut() else {
            return Vec::new();
        };
        abort_dispose_session(&mut session, self.dispose_abort, reason)
    }

    /// Accepts what `init.js` / `init.ts` returned (inside an active `HostCtx`): an exports object,
    /// an ESM default export (`{ __esModule: true, default }`, preserving any sibling named exports
    /// such as `saveHotState`/`loadHotState`), or a single `render` function.
    pub(crate) fn set_module_in_ctx(
        &self,
        ctx: &mut HostCtx<'_>,
        val: Val,
    ) -> Result<ValHandle, ScriptError> {
        let obj = if ctx.is_object(val)
            && ctx
                .obj_get_str(val, "__esModule")
                .is_some_and(|v| v.as_bool() == Some(true))
            && let Some(def) = ctx
                .obj_get_str(val, "default")
                .filter(|v| !v.is_undefined())
        {
            let mut named: Vec<(String, Val)> = Vec::new();
            ctx.obj_for_each(val, |k, v| {
                if k != "__esModule" && k != "default" {
                    named.push((k.to_owned(), v));
                }
            });
            if ctx.is_fn(def) {
                let o = ctx.new_object(1 + named.len());
                for (k, v) in named {
                    ctx.obj_set_str(o, &k, v);
                }
                ctx.obj_set_str(o, "render", def);
                o
            } else if ctx.is_object(def) {
                if named.is_empty() {
                    def
                } else {
                    let mut def_entries: Vec<(String, Val)> = Vec::new();
                    ctx.obj_for_each(def, |k, v| def_entries.push((k.to_owned(), v)));
                    let o = ctx.new_object(named.len() + def_entries.len());
                    for (k, v) in named {
                        ctx.obj_set_str(o, &k, v);
                    }
                    for (k, v) in def_entries {
                        ctx.obj_set_str(o, &k, v);
                    }
                    o
                }
            } else {
                return Err(ScriptError::new(
                    ErrorKind::Missing,
                    format!(
                        "the entry module must return an object of functions or a render function, not a {}",
                        ctx.type_name(def)
                    ),
                ));
            }
        } else if ctx.is_fn(val) {
            let o = ctx.new_object(1);
            ctx.obj_set_str(o, "render", val);
            o
        } else if ctx.is_object(val) {
            val
        } else {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                format!(
                    "the entry module must return an object of functions or a render function, not a {}",
                    ctx.type_name(val)
                ),
            ));
        };
        let handle = ctx.pin_val(obj);
        *self.module.borrow_mut() = Some(handle);
        Ok(handle)
    }

    pub(crate) fn module_handle(&self) -> Option<ValHandle> {
        *self.module.borrow()
    }

    /// Shrinks host-side per-VM caches and lookup tables with 2× hysteresis (and to 0 when empty).
    pub(crate) fn trim_host_tables(&self, dark: bool, reduced_motion: bool) {
        if let Ok(mut templates) = self.templates.try_borrow_mut() {
            templates.trim(dark, reduced_motion);
        }
        if let Ok(mut colors) = self.colors.try_borrow_mut() {
            colors.trim();
        }
        if let Ok(mut env) = self.env_cache.try_borrow_mut() {
            *env = None;
        }
        if let Ok(mut signals) = self.signals.try_borrow_mut() {
            if signals.is_empty() {
                if signals.capacity() > 0 {
                    signals.shrink_to_fit();
                }
            } else {
                let cap = signals.len().saturating_mul(2).max(8);
                if signals.capacity() > cap {
                    signals.shrink_to(cap);
                }
            }
        }
    }

    /// Approximate Rust-heap bytes retained by this VM's host signal lookup table.
    pub(crate) fn signals_retained_bytes(
        &self,
        seen_shared: &mut std::collections::HashSet<usize>,
    ) -> usize {
        const RC_HEADER: usize = 2 * std::mem::size_of::<usize>();
        if !seen_shared.insert(Rc::as_ptr(&self.signals) as usize) {
            return 0;
        }
        let mut bytes = RC_HEADER + std::mem::size_of::<RefCell<FxHashMap<String, FnHandle>>>();
        if let Ok(signals) = self.signals.try_borrow() {
            bytes = bytes
                .saturating_add(
                    signals
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(String, FnHandle)>() + 1),
                )
                .saturating_add(signals.keys().map(String::capacity).sum::<usize>());
        }
        bytes
    }

    pub(crate) fn module_obj(&self) -> Option<JsObj> {
        let handle = (*self.module.borrow())?;
        let mut session = self.session.borrow_mut();
        session
            .with_ctx(|ctx| {
                let v = ctx.get_val(handle);
                JsObj::pin(ctx, v)
            })
            .ok()
            .flatten()
    }

    /// Fires host signal `name` with `args`.
    pub(crate) fn fire(
        &self,
        session: &mut Session,
        name: &str,
        args: &[Data],
    ) -> Result<bool, ScriptError> {
        let Some(fire_fn) = self.signals.borrow().get(name).copied() else {
            return Ok(false);
        };
        session
            .with_ctx(|ctx| -> Result<(), ScriptError> {
                let f = ctx.get_fn(fire_fn);
                let res = if args.len() <= 8 {
                    let mut js_args = [Val::UNDEFINED; 8];
                    for (dst, a) in js_args[..args.len()].iter_mut().zip(args) {
                        *dst = a.to_val(ctx);
                    }
                    ctx.call_fn_val(f, Val::UNDEFINED, &js_args[..args.len()])
                } else {
                    let js_args: Vec<Val> = args.iter().map(|a| a.to_val(ctx)).collect();
                    ctx.call_fn_val(f, Val::UNDEFINED, &js_args)
                };
                res.map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;
                Ok(())
            })
            .map_err(ScriptError::from)??;
        Ok(true)
    }

    /// Runs `func` via `prelude.runTask(func, ...args)` inside an active `HostCtx`.
    pub(crate) fn spawn_task_in_ctx(
        ctx: &mut HostCtx<'_>,
        run_task: FnHandle,
        func: Val,
        args: &[Val],
    ) -> Result<(), ScriptError> {
        let runner = ctx.get_fn(run_task);
        let res = if args.len() < 8 {
            let mut call_args = [Val::UNDEFINED; 8];
            call_args[0] = func;
            call_args[1..=args.len()].copy_from_slice(args);
            ctx.call_fn_val(runner, Val::UNDEFINED, &call_args[..=args.len()])
        } else {
            let mut call_args = Vec::with_capacity(1 + args.len());
            call_args.push(func);
            call_args.extend_from_slice(args);
            ctx.call_fn_val(runner, Val::UNDEFINED, &call_args)
        };
        res.map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;
        Ok(())
    }
}

pub(crate) fn export_fn_in_ctx(
    ctx: &HostCtx<'_>,
    module: Option<ValHandle>,
    name: &str,
) -> Option<Val> {
    let mod_val = module.map_or(Val::UNDEFINED, |h| ctx.get_val(h));
    let v = ctx.obj_get_str(mod_val, name)?;
    ctx.is_fn(v).then_some(v)
}

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "vm_tests.rs"]
mod tests;

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "abort_tests.rs"]
mod abort_tests;

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "vm_boot_tests.rs"]
mod boot_tests;
