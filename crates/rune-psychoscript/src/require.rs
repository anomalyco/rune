//! Sandboxed `require(specifier)`: resolves built-in/host modules (`@rune/ui`, `@rune/signal`,
//! and host-registered modules), `@self/...`, and relative `./...` / `../...`
//! paths strictly confined inside the script's folder, with module caching and cycle detection.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::{Rc, Weak};

use crate::bridge::{DirectArgs, FnHandle, HostCtx, Key, Val, ValHandle};
use rune_core::fx::FxHashMap;

use crate::sources::Compiled;

const KEY_EXPORTS: Key = Key::new("exports");
const KEY_LENGTH: Key = Key::new("length");

/// The `require` error for a specifier that resolves to no module.
#[cold]
#[inline(never)]
fn module_not_found(ctx: &mut HostCtx<'_>, spec: &str) -> Val {
    ctx.error(&format!("module not found: {spec:?}"))
}

/// The `require` error for a relative specifier that climbs above the script folder.
#[cold]
#[inline(never)]
fn escapes_folder(ctx: &mut HostCtx<'_>, spec: &str) -> Val {
    ctx.error(&format!("require path escapes script folder: {spec:?}"))
}

/// The `require` error for a resolved path the compiled bundle holds no module for.
#[cold]
#[inline(never)]
fn no_module(ctx: &mut HostCtx<'_>, path: &str) -> Val {
    ctx.error(&format!("no module {path}"))
}

#[derive(Clone)]
enum CachedModule {
    Loaded(ValHandle),
    Failed(String),
}

/// Weak per-session back-reference to the live VM's [`ModuleLoader`] stored in `Session` user data
/// so host accounting and idle trimming can inspect and shrink loader tables without introducing
/// an `Rc` cycle.
#[derive(Default)]
pub(crate) struct LoaderRef(pub(crate) Weak<ModuleLoader>);

/// Native helper injected as a private 4th wrapper parameter for modules with hoisted static JSX
/// prop templates. Calls `HostCtx::obj_freeze` directly so `Object.freeze` tampering, global
/// mutation, and local `Object` / `__rune_freeze` shadowing cannot leave templates mutable.
fn freeze_template(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    let v = args.get(0);
    ctx.obj_freeze(v);
    Ok(v)
}

/// Per-VM module registry, cache (including failed loads), and cycle-detection stack.
pub(crate) struct ModuleLoader {
    compiled: Compiled,
    builtins: Rc<RefCell<FxHashMap<String, ValHandle>>>,
    cache: RefCell<HashMap<String, CachedModule>>,
    loading: RefCell<Vec<String>>,
    freeze_fn: Cell<Option<FnHandle>>,
}

impl ModuleLoader {
    pub(crate) fn new(
        compiled: Compiled,
        builtins: Rc<RefCell<FxHashMap<String, ValHandle>>>,
    ) -> Rc<Self> {
        Rc::new(ModuleLoader {
            compiled,
            builtins,
            cache: RefCell::new(HashMap::new()),
            loading: RefCell::new(Vec::new()),
            freeze_fn: Cell::new(None),
        })
    }

    fn get_freeze_fn(&self, ctx: &mut HostCtx<'_>) -> Val {
        if let Some(h) = self.freeze_fn.get() {
            return ctx.get_fn(h);
        }
        let f = ctx.new_static_fn("__rune_freeze", freeze_template);
        if let Some(h) = ctx.pin_fn(f) {
            self.freeze_fn.set(Some(h));
        }
        f
    }

    /// Creates a `require(specifier)` function scoped to `from_file` (e.g. `"views/row.js"`).
    pub(crate) fn make_require(self: &Rc<Self>, ctx: &mut HostCtx<'_>, from_file: String) -> Val {
        ctx.with_user_data_or_default::<LoaderRef, _>(|slot| {
            if slot.0.strong_count() == 0 {
                slot.0 = Rc::downgrade(self);
            }
        });
        let loader = self.clone();
        ctx.new_local_fn("require", move |ctx, args| {
            let Some(spec) = ctx.as_str(args.get(0)) else {
                return Err(ctx.type_error("require needs a string module specifier"));
            };
            loader.resolve_and_load(ctx, &from_file, &spec)
        })
    }

    /// Evaluates the script's entry module and returns its exports.
    pub(crate) fn load_entry(self: &Rc<Self>, ctx: &mut HostCtx<'_>) -> Result<Val, Val> {
        let entry = self.compiled.entry.clone();
        let res = self.load_file(ctx, entry);
        self.trim();
        res
    }

    /// Shrinks module-loader scratch and lookup tables with 2× hysteresis (and to 0 when empty).
    pub(crate) fn trim(&self) {
        // Loaded `.psbc` slots are already released immediately after `eval_compiled`
        // in `load_file`. Keep unloaded sibling slots in the shared `Compiled` bundle
        // warm for peer VMs via `Compiled::with_entry`; `Script::trim_idle` /
        // `Script::collect_garbage` sweeps any remaining cached slots.
        if let Ok(mut loading) = self.loading.try_borrow_mut() {
            if loading.is_empty() {
                if loading.capacity() > 0 {
                    loading.shrink_to_fit();
                }
            } else {
                let cap = loading.len().saturating_mul(2).max(8);
                if loading.capacity() > cap {
                    loading.shrink_to(cap);
                }
            }
        }
        if let Ok(mut cache) = self.cache.try_borrow_mut() {
            if cache.is_empty() {
                if cache.capacity() > 0 {
                    cache.shrink_to_fit();
                }
            } else {
                let cap = cache.len().saturating_mul(2).max(8);
                if cache.capacity() > cap {
                    cache.shrink_to(cap);
                }
            }
        }
        if let Ok(mut builtins) = self.builtins.try_borrow_mut() {
            if builtins.is_empty() {
                if builtins.capacity() > 0 {
                    builtins.shrink_to_fit();
                }
            } else {
                let bcap = builtins.len().saturating_mul(2).max(8);
                if builtins.capacity() > bcap {
                    builtins.shrink_to(bcap);
                }
            }
        }
    }

    /// Approximate Rust-heap bytes owned by this loader's own tables (`builtins`, `cache`,
    /// `loading`, and `compiled.entry`), deduplicating shared `Rc` allocations via `seen_shared`.
    /// Shared `Compiled` bundle sources/slots are accounted once by `Script` via `seen_shared`.
    pub(crate) fn retained_bytes(self: &Rc<Self>, seen_shared: &mut HashSet<usize>) -> usize {
        const RC_HEADER: usize = 2 * std::mem::size_of::<usize>();
        if !seen_shared.insert(Rc::as_ptr(self).addr()) {
            return 0;
        }
        let mut bytes = RC_HEADER
            .saturating_add(std::mem::size_of::<Self>())
            .saturating_add(self.compiled.entry.capacity());
        if seen_shared.insert(Rc::as_ptr(&self.builtins).addr()) {
            bytes = bytes.saturating_add(
                RC_HEADER + std::mem::size_of::<RefCell<FxHashMap<String, ValHandle>>>(),
            );
            if let Ok(builtins) = self.builtins.try_borrow() {
                bytes = bytes
                    .saturating_add(
                        builtins
                            .capacity()
                            .saturating_mul(std::mem::size_of::<(String, ValHandle)>() + 1),
                    )
                    .saturating_add(builtins.keys().map(String::capacity).sum::<usize>());
            }
        }
        if let Ok(cache) = self.cache.try_borrow() {
            bytes = bytes.saturating_add(
                cache
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(String, CachedModule)>() + 1),
            );
            for (k, v) in cache.iter() {
                bytes = bytes.saturating_add(k.capacity());
                if let CachedModule::Failed(msg) = v {
                    bytes = bytes.saturating_add(msg.capacity());
                }
            }
        }
        if let Ok(loading) = self.loading.try_borrow() {
            bytes = bytes
                .saturating_add(
                    loading
                        .capacity()
                        .saturating_mul(std::mem::size_of::<String>()),
                )
                .saturating_add(loading.iter().map(String::capacity).sum::<usize>());
        }
        bytes
    }

    fn resolve_and_load(
        self: &Rc<Self>,
        ctx: &mut HostCtx<'_>,
        from_file: &str,
        spec: &str,
    ) -> Result<Val, Val> {
        // 1. Registered built-in or host modules (@rune/ui, @rune/signal, host-registered modules)
        let builtin = self.builtins.borrow().get(spec).copied();
        if let Some(handle) = builtin {
            return Ok(ctx.get_val(handle));
        }

        // 2. Confined script-relative paths: @self/..., ./..., ../...
        let resolved = if let Some(rest) = spec.strip_prefix("@self/") {
            resolve_confined("", rest)
        } else if spec.starts_with("./") || spec.starts_with("../") {
            let dir = parent_dir(from_file);
            resolve_confined(dir, spec)
        } else {
            return Err(module_not_found(ctx, spec));
        };

        let Some(base) = resolved else {
            return Err(escapes_folder(ctx, spec));
        };

        let Some(path) = self.find_file(base) else {
            return Err(module_not_found(ctx, spec));
        };

        self.load_file(ctx, path)
    }

    fn find_file(&self, base: String) -> Option<String> {
        if self.compiled.module(&base).is_some() || self.compiled.json(&base).is_some() {
            return Some(base);
        }
        if let Some(stem) = base.strip_suffix(".js") {
            // One buffer for every candidate: `.tsx`/`.jsx` is the longest suffix.
            let mut cand = String::with_capacity(stem.len() + 4);
            for ext in [".ts", ".tsx", ".jsx"] {
                cand.clear();
                cand.push_str(stem);
                cand.push_str(ext);
                if self.compiled.module(&cand).is_some() {
                    return Some(cand);
                }
            }
            return None;
        }
        if let Some(stem) = base.strip_suffix(".jsx") {
            let tsx = [stem, ".tsx"].concat();
            if self.compiled.module(&tsx).is_some() {
                return Some(tsx);
            }
            return None;
        }
        if base.ends_with(".ts") || base.ends_with(".tsx") || base.ends_with(".json") {
            return None;
        }
        const SUFFIXES: [&str; 13] = [
            ".js",
            ".ts",
            ".tsx",
            ".jsx",
            "/index.js",
            "/index.ts",
            "/index.tsx",
            "/index.jsx",
            "/init.js",
            "/init.ts",
            "/init.tsx",
            "/init.jsx",
            ".json",
        ];
        let mut cand = String::with_capacity(base.len() + 10);
        for suffix in SUFFIXES {
            cand.clear();
            cand.push_str(&base);
            cand.push_str(suffix);
            if self.compiled.module(&cand).is_some() || self.compiled.json(&cand).is_some() {
                return Some(cand);
            }
        }
        None
    }

    fn load_file(self: &Rc<Self>, ctx: &mut HostCtx<'_>, path: String) -> Result<Val, Val> {
        if let Some(cached) = self.cache.borrow().get(path.as_str()).cloned() {
            return match cached {
                CachedModule::Loaded(handle) => Ok(ctx.get_val(handle)),
                CachedModule::Failed(msg) => Err(ctx.error(&msg)),
            };
        }

        if let Some(json_text) = self.compiled.json(&path) {
            return match eval_json(ctx, json_text, &path) {
                Ok(val) => {
                    let handle = ctx.pin_val(val);
                    self.cache
                        .borrow_mut()
                        .insert(path, CachedModule::Loaded(handle));
                    Ok(val)
                }
                Err(err_val) => {
                    if !ctx.is_fatal() {
                        let msg = ctx.format_val(err_val);
                        self.cache
                            .borrow_mut()
                            .insert(path, CachedModule::Failed(msg));
                    }
                    Err(err_val)
                }
            };
        }

        let Some(module) = self.compiled.module(&path) else {
            return Err(no_module(ctx, &path));
        };

        let cycle_msg = {
            let loading = self.loading.borrow();
            loading
                .iter()
                .any(|p| p.as_str() == path.as_str())
                .then(|| format!("require cycle: {}", CycleChain(loading.as_slice(), &path)))
        };
        if let Some(msg) = cycle_msg {
            return Err(ctx.error(&msg));
        }

        let compiled_mod = match module.get_or_compile() {
            Ok(m) => m,
            Err(err) => {
                let msg = err.message;
                let err_val = ctx.error(&msg);
                self.cache
                    .borrow_mut()
                    .insert(path, CachedModule::Failed(msg));
                return Err(err_val);
            }
        };

        self.loading.borrow_mut().push(path.clone());
        let outcome = (|| -> Result<Val, Val> {
            let eval_res = ctx.eval_compiled(&compiled_mod);
            // `Vm::load_module` deep-clones `FuncProto`s into `vm.protos` and clones
            // `Arc<ModuleSource>` into `vm.loaded_code`, so `.psbc`-backed `CompiledModule`s can be
            // released immediately (re-decoded lazily on demand) before descending into recursive
            // `require()` calls; source-only slots stay cached for incremental reuse.
            drop(compiled_mod);
            module.release_compiled();
            let factory = eval_res?;
            let req = self.make_require(ctx, path);
            let exports_obj = ctx.new_object(4);
            let module_obj = ctx.new_object_with(&[(KEY_EXPORTS, exports_obj)]);
            // `eval_compiled` just returned `factory` with no user code run yet; its own virtual
            // `length` reports `3` for standard and legacy 3-param `.psbc` wrappers and `4` for
            // 4-param wrappers (source or precompiled `.psbc`) that hoist static JSX templates,
            // read straight from the closure proto before walking `Function.prototype`.
            let needs_freeze = ctx.is_fn(factory)
                && ctx.obj_get(factory, KEY_LENGTH).and_then(|v| v.as_f64()) == Some(4.0);
            let returned = if needs_freeze {
                let freeze = self.get_freeze_fn(ctx);
                ctx.call_fn_val(
                    factory,
                    Val::UNDEFINED,
                    &[req, module_obj, exports_obj, freeze],
                )?
            } else {
                ctx.call_fn_val(factory, Val::UNDEFINED, &[req, module_obj, exports_obj])?
            };
            let result = if !returned.is_undefined() {
                returned
            } else {
                ctx.obj_get(module_obj, KEY_EXPORTS).unwrap_or(exports_obj)
            };
            Ok(result)
        })();
        let popped = self
            .loading
            .borrow_mut()
            .pop()
            .expect("loading stack holds current module path");

        match outcome {
            Ok(result) => {
                let handle = ctx.pin_val(result);
                self.cache
                    .borrow_mut()
                    .insert(popped, CachedModule::Loaded(handle));
                Ok(result)
            }
            Err(err_val) => {
                if !ctx.is_fatal() {
                    let msg = ctx.format_val(err_val);
                    self.cache
                        .borrow_mut()
                        .insert(popped, CachedModule::Failed(msg));
                }
                Err(err_val)
            }
        }
    }
}

fn eval_json(ctx: &mut HostCtx<'_>, json_text: &str, path: &str) -> Result<Val, Val> {
    ctx.parse_json(json_text).map_err(|e| {
        let msg = ctx.format_val(e);
        json_parse_err(ctx, path, &msg)
    })
}

/// The `require` error for a JSON module that does not parse.
#[cold]
#[inline(never)]
fn json_parse_err(ctx: &mut HostCtx<'_>, path: &str, msg: &str) -> Val {
    ctx.error(&format!("{path}: {msg}"))
}

struct CycleChain<'a>(&'a [String], &'a str);

impl fmt::Display for CycleChain<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for entry in self.0 {
            f.write_str(entry)?;
            f.write_str(" -> ")?;
        }
        f.write_str(self.1)
    }
}

fn parent_dir(path: &str) -> &str {
    match path.rfind('/') {
        Some(idx) => &path[..idx],
        None => "",
    }
}

/// Resolves `spec` relative to `base_dir`, returning `None` if `..` escapes the script root.
fn resolve_confined(base_dir: &str, spec: &str) -> Option<String> {
    let mut parts: Vec<&str> = base_dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in spec.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}
