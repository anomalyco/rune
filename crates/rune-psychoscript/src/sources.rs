//! [`Sources`] and [`Compiled`]: a script's in-memory files, precompiled off the UI thread into
//! [`psychoscript::CompiledModule`]s so a reload with a syntax error keeps the running VM intact
//! and module loading on the UI thread never parses or compiles JS.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use crate::{ErrorKind, ScriptError};

/// The default file a script starts from (`init.js`, falling back to `init.ts`, `init.tsx`, `init.jsx`).
pub const ENTRY: &str = "init.js";

/// The fallback TypeScript entry file used when `init.js` is absent.
pub const ENTRY_TS: &str = "init.ts";

/// The fallback TSX entry file used when `init.js` and `init.ts` are absent.
pub const ENTRY_TSX: &str = "init.tsx";

/// The fallback JSX entry file used when `init.js`, `init.ts`, and `init.tsx` are absent.
pub const ENTRY_JSX: &str = "init.jsx";

/// Maximum module source size accepted when compiling plugin modules (2 MiB).
const MAX_MODULE_BYTES: usize = 2 * 1024 * 1024;

/// Minimum combined uncached source bytes before [`Sources::compile`] automatically fans out
/// across worker threads (avoids OS thread-spawn overhead on tiny scripts).
#[cfg(not(target_arch = "wasm32"))]
const AUTO_PARALLEL_MIN_BYTES: usize = 16 * 1024;

/// A script's files by `/`-separated path relative to its folder (`init.js`, `init.ts`, `init.tsx`, `init.jsx`, `views/Card.tsx`, `data.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sources {
    files: BTreeMap<String, Arc<str>>,
    folder: Option<String>,
    entry: Option<String>,
}

impl Sources {
    pub fn new() -> Self {
        Sources::default()
    }

    /// One file, `init.js`.
    pub fn single(source: impl Into<Arc<str>>) -> Self {
        Sources::new().with(ENTRY, source)
    }

    /// Adds or replaces the file at `path` (`/`-separated, relative to the script's folder).
    pub fn with(mut self, path: impl AsRef<str>, source: impl Into<Arc<str>>) -> Self {
        self.insert(path, source);
        self
    }

    /// Adds or replaces the file at `path`.
    pub fn insert(&mut self, path: impl AsRef<str>, source: impl Into<Arc<str>>) {
        self.files.insert(normalize(path.as_ref()), source.into());
    }

    /// The module the script starts from ([`ENTRY`], [`ENTRY_TS`], [`ENTRY_TSX`], or [`ENTRY_JSX`] unless set).
    pub fn entry(mut self, path: impl AsRef<str>) -> Self {
        self.entry = Some(normalize(path.as_ref()));
        self
    }

    /// The explicitly configured entry path, if [`Sources::entry`] was called.
    #[cfg(all(feature = "watch", not(target_arch = "wasm32")))]
    pub(crate) fn explicit_entry(&self) -> Option<&str> {
        self.entry.as_deref()
    }

    /// The module the script starts from (`init.js` -> `init.ts` -> `init.tsx` -> `init.jsx`).
    pub fn entry_path(&self) -> &str {
        if let Some(entry) = self.entry.as_deref() {
            return entry;
        }
        for candidate in [ENTRY, ENTRY_TS, ENTRY_TSX, ENTRY_JSX] {
            if self.files.contains_key(candidate) {
                return candidate;
            }
        }
        ENTRY
    }

    /// The script folder's own name.
    pub fn folder(mut self, name: impl Into<String>) -> Self {
        self.folder = Some(name.into());
        self
    }

    /// Reads every `.js`, `.jsx`, `.ts`, `.tsx` (excluding `.d.ts`), and `.json` file under `dir`, recursively.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_dir(dir: impl AsRef<std::path::Path>) -> std::io::Result<Self> {
        fn walk(
            root: &std::path::Path,
            dir: &std::path::Path,
            out: &mut Sources,
        ) -> std::io::Result<()> {
            for entry in std::fs::read_dir(dir)? {
                let path = entry?.path();
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default();
                if path.is_dir() {
                    walk(root, &path, out)?;
                } else if (is_script_path(name) || name.ends_with(".json"))
                    && let Ok(rel) = path.strip_prefix(root)
                {
                    let rel: Vec<_> = rel
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .collect();
                    out.insert(rel.join("/"), std::fs::read_to_string(&path)?);
                }
            }
            Ok(())
        }
        let dir = dir.as_ref();
        let mut out = Sources::new();
        out.folder = dir.file_name().map(|n| n.to_string_lossy().into_owned());
        walk(dir, dir, &mut out)?;
        Ok(out)
    }

    /// The source text at `path`.
    pub fn get(&self, path: &str) -> Option<&str> {
        self.files.get(path).map(|s| &**s)
    }

    /// Every file's path, sorted.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    /// Precompiles every `.js`, `.jsx`, `.ts`, and `.tsx` file off-thread into [`psychoscript::CompiledModule`]s.
    /// Runs safely on any thread and fans out across CPU cores on native targets for multi-file bundles.
    pub fn compile(&self) -> Result<Compiled, ScriptError> {
        self.compile_eager(None, ParallelMode::Auto)
    }

    /// Like [`Sources::compile`], reusing compiled bytecode for unchanged modules from `previous`.
    pub fn compile_from(&self, previous: &Compiled) -> Result<Compiled, ScriptError> {
        self.compile_eager(Some(previous), ParallelMode::Auto)
    }

    /// Precompiles every uncached script module in parallel across available CPU cores using
    /// `std::thread::scope` (falling back to sequential compilation on `wasm32`).
    pub fn compile_parallel(&self) -> Result<Compiled, ScriptError> {
        self.compile_eager(None, ParallelMode::Force)
    }

    /// Like [`Sources::compile_parallel`], reusing unchanged modules from `previous`.
    pub fn compile_parallel_from(&self, previous: &Compiled) -> Result<Compiled, ScriptError> {
        self.compile_eager(Some(previous), ParallelMode::Force)
    }

    /// Compiles only the entry module immediately and defers non-entry script modules until their
    /// first `require()`. Each module's compiled bytecode is cached inside an `Arc` shared across
    /// all clones and [`Compiled::with_entry`] views of the returned bundle.
    pub fn compile_lazy(&self) -> Result<Compiled, ScriptError> {
        self.compile_lazy_reusing(None)
    }

    /// Like [`Sources::compile_lazy`], reusing unchanged module slots (compiled or lazy) from `previous`.
    pub fn compile_lazy_from(&self, previous: &Compiled) -> Result<Compiled, ScriptError> {
        self.compile_lazy_reusing(Some(previous))
    }

    fn compile_eager(
        &self,
        previous: Option<&Compiled>,
        mode: ParallelMode,
    ) -> Result<Compiled, ScriptError> {
        let entry = self.entry_path();
        if !self.files.contains_key(entry) {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                format!("the script has no {entry}"),
            ));
        }
        let mut modules = BTreeMap::new();
        let mut json_files = BTreeMap::new();
        let mut pending: Vec<(&String, &Arc<str>)> = Vec::new();
        let mut pending_bytes = 0usize;

        for (path, source) in &self.files {
            if path.ends_with(".json") {
                json_files.insert(path.clone(), source.clone());
                continue;
            }
            if !is_script_path(path) {
                continue;
            }
            if let Some(same) = previous
                .and_then(|p| p.bundle.modules.get(path))
                .filter(|m| &m.source == source && m.is_compiled())
            {
                // Propagate cached syntax error if any, otherwise reuse compiled slot directly.
                same.get_or_compile()?;
                modules.insert(path.clone(), same.clone());
                continue;
            }
            pending_bytes += source.len();
            pending.push((path, source));
        }

        let compiled_batch = match mode {
            ParallelMode::Force if pending.len() >= 2 => compile_batch_parallel(&pending)?,
            #[cfg(not(target_arch = "wasm32"))]
            ParallelMode::Auto
                if pending.len() >= 2 && pending_bytes >= AUTO_PARALLEL_MIN_BYTES =>
            {
                compile_batch_parallel(&pending)?
            }
            _ => {
                let _ = pending_bytes;
                compile_batch_sequential(&pending)?
            }
        };
        for (path, slot) in compiled_batch {
            modules.insert(path, slot);
        }

        Ok(Compiled {
            bundle: Arc::new(Bundle {
                modules,
                json_files,
                folder: self.folder.clone(),
            }),
            entry: entry.to_owned(),
        })
    }

    fn compile_lazy_reusing(&self, previous: Option<&Compiled>) -> Result<Compiled, ScriptError> {
        let entry = self.entry_path();
        if !self.files.contains_key(entry) {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                format!("the script has no {entry}"),
            ));
        }
        let mut modules = BTreeMap::new();
        let mut json_files = BTreeMap::new();

        for (path, source) in &self.files {
            if path.ends_with(".json") {
                json_files.insert(path.clone(), source.clone());
                continue;
            }
            if !is_script_path(path) {
                continue;
            }
            if let Some(same) = previous
                .and_then(|p| p.bundle.modules.get(path))
                .filter(|m| &m.source == source)
            {
                modules.insert(path.clone(), same.clone());
                continue;
            }
            modules.insert(
                path.clone(),
                Arc::new(ModuleSlot::lazy(path.clone(), source.clone())),
            );
        }

        if let Some(entry_slot) = modules.get(entry) {
            entry_slot.get_or_compile()?;
        }

        Ok(Compiled {
            bundle: Arc::new(Bundle {
                modules,
                json_files,
                folder: self.folder.clone(),
            }),
            entry: entry.to_owned(),
        })
    }
}

#[derive(Clone, Copy)]
enum ParallelMode {
    Auto,
    Force,
}

fn compile_one(path: &str, source: &str) -> Result<psychoscript::CompiledModule, ScriptError> {
    if source.len() > MAX_MODULE_BYTES {
        return Err(ScriptError::new(
            ErrorKind::Syntax,
            format!("{path}: module exceeds maximum size ({MAX_MODULE_BYTES} bytes)"),
        ));
    }
    let transformed = crate::transform::transform(path, source)?;
    let wrapped = wrap_module_source(&transformed);
    let rt = psychoscript::Runtime::make().limits(psychoscript::Limits {
        max_source_bytes: Some(MAX_MODULE_BYTES),
        ..Default::default()
    });
    rt.compile_module(&wrapped, path).map_err(|diag| {
        let mut e = ScriptError::from(diag);
        e.kind = ErrorKind::Syntax;
        if !e.message.starts_with(path) {
            e.message = format!("{path}: {}", e.message);
        }
        e
    })
}

fn compile_batch_sequential(
    pending: &[(&String, &Arc<str>)],
) -> Result<Vec<(String, Arc<ModuleSlot>)>, ScriptError> {
    let mut out = Vec::with_capacity(pending.len());
    for &(path, source) in pending {
        let compiled = compile_one(path, source)?;
        out.push((
            path.clone(),
            Arc::new(ModuleSlot::precompiled(
                path.clone(),
                source.clone(),
                compiled,
            )),
        ));
    }
    Ok(out)
}

#[cfg(not(target_arch = "wasm32"))]
fn compile_batch_parallel(
    pending: &[(&String, &Arc<str>)],
) -> Result<Vec<(String, Arc<ModuleSlot>)>, ScriptError> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let available = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let workers = available.min(pending.len());
    if workers <= 1 {
        return compile_batch_sequential(pending);
    }

    // Longest-processing-time-first dispatch keeps large entry files from tail-stalling.
    let mut order: Vec<usize> = (0..pending.len()).collect();
    order.sort_by(|&a, &b| pending[b].1.len().cmp(&pending[a].1.len()));

    let next = AtomicUsize::new(0);
    let order_ref = &order;
    let next_ref = &next;

    type WorkerItem = (usize, Result<Arc<ModuleSlot>, ScriptError>);
    let run_worker = || -> Vec<WorkerItem> {
        let mut local = Vec::new();
        loop {
            let slot = next_ref.fetch_add(1, Ordering::Relaxed);
            if slot >= order_ref.len() {
                break;
            }
            let idx = order_ref[slot];
            let (path, source) = pending[idx];
            let res = compile_one(path, source).map(|compiled| {
                Arc::new(ModuleSlot::precompiled(
                    path.clone(),
                    source.clone(),
                    compiled,
                ))
            });
            local.push((idx, res));
        }
        local
    };

    let mut per_worker: Vec<Vec<WorkerItem>> = Vec::with_capacity(workers);
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers - 1);
        for _ in 1..workers {
            handles.push(scope.spawn(run_worker));
        }
        per_worker.push(run_worker());
        for h in handles {
            if let Ok(part) = h.join() {
                per_worker.push(part);
            }
        }
    });

    // Reassemble in original sorted path order so diagnostics remain deterministic.
    let mut results: Vec<Option<Result<Arc<ModuleSlot>, ScriptError>>> =
        (0..pending.len()).map(|_| None).collect();
    for part in per_worker {
        for (idx, res) in part {
            results[idx] = Some(res);
        }
    }
    let mut out = Vec::with_capacity(pending.len());
    for (idx, item) in results.into_iter().enumerate() {
        let slot = match item {
            Some(res) => res?,
            None => {
                let (path, source) = pending[idx];
                let compiled = compile_one(path, source)?;
                Arc::new(ModuleSlot::precompiled(
                    path.clone(),
                    source.clone(),
                    compiled,
                ))
            }
        };
        out.push((pending[idx].0.clone(), slot));
    }
    Ok(out)
}

#[cfg(target_arch = "wasm32")]
fn compile_batch_parallel(
    pending: &[(&String, &Arc<str>)],
) -> Result<Vec<(String, Arc<ModuleSlot>)>, ScriptError> {
    compile_batch_sequential(pending)
}

/// Whether `path` is a runnable JS, JSX, TS, or TSX module (skipping `.d.ts` declaration files).
pub(crate) fn is_script_path(path: &str) -> bool {
    path.ends_with(".js")
        || path.ends_with(".jsx")
        || path.ends_with(".tsx")
        || (path.ends_with(".ts") && !path.ends_with(".d.ts"))
}

/// Wraps a module body in a CommonJS-compatible function expression without adding a leading
/// newline so 1-based line numbers in stack traces match the module file directly.
pub(crate) fn wrap_module_source(source: &str) -> String {
    let mut out = String::with_capacity(source.len() + 64);
    out.push_str("return (function(require, module, exports) {");
    out.push_str(source);
    out.push_str("\n});");
    out
}

/// Precompiled (or lazily compiled) script module bundle ready to execute inside one or more VMs.
///
/// Cheap to clone (`Arc`-backed) and `Send + Sync`: compile once (eagerly via
/// [`Sources::compile_parallel`] or on-demand via [`Sources::compile_lazy`]) and share across
/// multiple halves or windows via [`Compiled::with_entry`] and [`Script::with_compiled`](crate::Script::with_compiled).
#[derive(Clone, Debug)]
pub struct Compiled {
    bundle: Arc<Bundle>,
    pub(crate) entry: String,
}

#[derive(Debug)]
struct Bundle {
    modules: BTreeMap<String, Arc<ModuleSlot>>,
    json_files: BTreeMap<String, Arc<str>>,
    folder: Option<String>,
}

#[derive(Debug)]
pub(crate) struct ModuleSlot {
    pub(crate) path: String,
    pub(crate) source: Arc<str>,
    compiled: OnceLock<Result<psychoscript::CompiledModule, ScriptError>>,
}

impl ModuleSlot {
    fn lazy(path: String, source: Arc<str>) -> Self {
        ModuleSlot {
            path,
            source,
            compiled: OnceLock::new(),
        }
    }

    fn precompiled(path: String, source: Arc<str>, compiled: psychoscript::CompiledModule) -> Self {
        ModuleSlot {
            path,
            source,
            compiled: OnceLock::from(Ok(compiled)),
        }
    }

    pub(crate) fn is_compiled(&self) -> bool {
        self.compiled.get().is_some()
    }

    pub(crate) fn get_or_compile(&self) -> Result<psychoscript::CompiledModule, ScriptError> {
        self.compiled
            .get_or_init(|| compile_one(&self.path, &self.source))
            .clone()
    }
}

impl Compiled {
    /// The script folder's name, if known.
    pub fn folder(&self) -> Option<&str> {
        self.bundle.folder.as_deref()
    }

    /// The entry module path configured for this handle.
    pub fn entry(&self) -> &str {
        &self.entry
    }

    /// Returns a cheap clone of this bundle targeting another entry module (e.g. `"app.js"` vs
    /// `"init.js"`), sharing every precompiled and lazily compiled module slot via `Arc`.
    pub fn with_entry(&self, path: impl AsRef<str>) -> Result<Compiled, ScriptError> {
        let entry = normalize(path.as_ref());
        let Some(slot) = self.bundle.modules.get(&entry) else {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                format!("the script has no {entry}"),
            ));
        };
        slot.get_or_compile()?;
        Ok(Compiled {
            bundle: self.bundle.clone(),
            entry,
        })
    }

    /// Number of script modules in this bundle that have been compiled so far.
    pub fn compiled_module_count(&self) -> usize {
        self.bundle
            .modules
            .values()
            .filter(|m| m.is_compiled())
            .count()
    }

    /// Whether `file` is present in this compiled bundle without copying its text.
    pub fn has_source(&self, file: &str) -> bool {
        let key = normalize(file);
        self.bundle.modules.contains_key(&key) || self.bundle.json_files.contains_key(&key)
    }

    /// The original source text of `file` (before any TypeScript/ESM transform).
    pub fn source_text(&self, file: &str) -> Option<&str> {
        let key = normalize(file);
        self.bundle
            .modules
            .get(&key)
            .map(|m| &*m.source)
            .or_else(|| self.bundle.json_files.get(&key).map(|s| &**s))
    }

    pub(crate) fn module(&self, path: &str) -> Option<&Arc<ModuleSlot>> {
        self.bundle.modules.get(path)
    }

    pub(crate) fn json(&self, path: &str) -> Option<&str> {
        self.bundle.json_files.get(path).map(|s| &**s)
    }
}

pub(crate) fn normalize(path: &str) -> String {
    path.replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_owned()
}
