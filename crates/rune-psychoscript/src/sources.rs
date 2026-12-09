//! [`Sources`] and [`Compiled`]: a script's in-memory files, precompiled off the UI thread into
//! [`psychoscript::CompiledModule`]s (or decoded directly from build-time `.psbc` bytecode via
//! [`precompile_module`] + [`Sources::with_psbc`]) so a reload with a syntax error keeps the
//! running VM intact and module loading on the UI thread never parses or compiles JS.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::collections::btree_map::Keys;
use std::iter::Peekable;
use std::sync::{Arc, Mutex, MutexGuard};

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

/// Minimum combined uncached JS/TS source bytes (for modules without `.psbc` bytecode) before
/// [`Sources::compile`] automatically fans out across worker threads (avoids OS thread-spawn
/// overhead on tiny scripts).
#[cfg(not(target_arch = "wasm32"))]
const AUTO_PARALLEL_MIN_SOURCE_BYTES: usize = 16 * 1024;

/// Minimum combined uncached `.psbc` bytes before [`Sources::compile`] automatically fans out
/// decoding across worker threads (decoding `.psbc` is ~20-50x faster than parsing and compiling
/// JS/TS, so small and medium `.psbc` bundles decode faster sequentially with zero thread-spawn
/// overhead).
#[cfg(not(target_arch = "wasm32"))]
const AUTO_PARALLEL_MIN_PSBC_BYTES: usize = 256 * 1024;

/// Relative LPT scheduling weight of un-precompiled JS/TS source bytes vs `.psbc` bytes when
/// sorting mixed batches for [`compile_batch_parallel`].
#[cfg(not(target_arch = "wasm32"))]
const SOURCE_TO_PSBC_WEIGHT: usize = 32;

/// Stored precompiled `.psbc` bytecode: zero-copy for `&'static [u8]` (e.g. `include_bytes!`),
/// reference-counted for owned `Vec<u8>` so [`Sources::clone`] stays O(1).
#[derive(Clone)]
enum PsbcBytes {
    Static(&'static [u8]),
    Shared(Arc<[u8]>),
}

impl std::fmt::Debug for PsbcBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PsbcBytes({} bytes)", self.len())
    }
}

impl PsbcBytes {
    fn as_slice(&self) -> &[u8] {
        match self {
            PsbcBytes::Static(b) => b,
            PsbcBytes::Shared(b) => b,
        }
    }

    fn len(&self) -> usize {
        self.as_slice().len()
    }
}

impl PartialEq for PsbcBytes {
    fn eq(&self, other: &Self) -> bool {
        let (a, b) = (self.as_slice(), other.as_slice());
        (std::ptr::eq(a.as_ptr(), b.as_ptr()) && a.len() == b.len()) || a == b
    }
}

impl Eq for PsbcBytes {}

impl From<Cow<'static, [u8]>> for PsbcBytes {
    fn from(bytes: Cow<'static, [u8]>) -> Self {
        match bytes {
            Cow::Borrowed(b) => PsbcBytes::Static(b),
            Cow::Owned(v) => PsbcBytes::Shared(Arc::from(v)),
        }
    }
}

/// Transforms and compiles a single `.js`, `.jsx`, `.ts`, or `.tsx` module into portable `.psbc`
/// bytecode bytes via [`psychoscript::CompiledModule::to_bytes`].
///
/// Runs the exact same pipeline as [`Sources::compile`] (path normalization, TypeScript/JSX/ESM
/// transform, CommonJS wrapper, and [`psychoscript::Runtime::compile_module`]), preserving line
/// numbers, module name, and source text so stack traces and `Function.prototype.toString` match
/// runtime compilation identically.
///
/// Intended for build-time precompilation (e.g. `build.rs` or an offline packager); attach the
/// returned bytes to [`Sources`] via [`Sources::with_psbc`] or [`Sources::insert_psbc`].
pub fn precompile_module(path: &str, source: &str) -> Result<Vec<u8>, ScriptError> {
    let path = normalize(path);
    if !is_script_path(&path) {
        return Err(ScriptError::new(
            ErrorKind::Syntax,
            format!("{path}: precompile_module only supports .js, .jsx, .ts, or .tsx modules"),
        ));
    }
    compile_one(&path, source).map(|m| m.to_bytes())
}

/// A script's files by `/`-separated path relative to its folder (`init.js`, `init.ts`, `init.tsx`, `init.jsx`, `views/Card.tsx`, `data.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sources {
    files: BTreeMap<String, Arc<str>>,
    psbc: BTreeMap<String, PsbcBytes>,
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
    ///
    /// Clears any previously attached `.psbc` bytecode for `path` so updated source text is never
    /// shadowed by stale precompiled bytes.
    pub fn with(mut self, path: impl AsRef<str>, source: impl Into<Arc<str>>) -> Self {
        self.insert(path, source);
        self
    }

    /// Adds or replaces the file at `path`, clearing any previously attached `.psbc` bytecode for `path`.
    pub fn insert(&mut self, path: impl AsRef<str>, source: impl Into<Arc<str>>) {
        let key = normalize(path.as_ref());
        self.psbc.remove(&key);
        self.files.insert(key, source.into());
    }

    /// Attaches precompiled `.psbc` bytecode (produced by [`precompile_module`]) for `path`.
    ///
    /// Accepts `&'static [u8]` (stored zero-copy) or owned `Vec<u8>` (shared via `Arc`).
    /// When `path` also has source text via [`Sources::with`] or [`Sources::insert`], invalid or
    /// version-mismatched bytecode transparently falls back to compiling the source text.
    /// Calling [`Sources::with`] or [`Sources::insert`] on `path` later clears its `.psbc` bytes.
    pub fn with_psbc(
        mut self,
        path: impl AsRef<str>,
        bytes: impl Into<Cow<'static, [u8]>>,
    ) -> Self {
        self.insert_psbc(path, bytes);
        self
    }

    /// Attaches or replaces host-trusted precompiled `.psbc` bytecode for `path`.
    ///
    /// `.psbc` artifacts are intended for build-time or host-controlled caches only; untrusted
    /// third-party scripts should always be compiled from source.
    pub fn insert_psbc(&mut self, path: impl AsRef<str>, bytes: impl Into<Cow<'static, [u8]>>) {
        self.psbc
            .insert(normalize(path.as_ref()), PsbcBytes::from(bytes.into()));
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
            if self.files.contains_key(candidate) || self.psbc.contains_key(candidate) {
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
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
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

    /// The attached precompiled `.psbc` bytecode at `path`, if any.
    pub fn psbc(&self, path: &str) -> Option<&[u8]> {
        self.psbc.get(path).map(PsbcBytes::as_slice)
    }

    /// Every file's path, sorted (covering both source files and `.psbc`-only modules).
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        MergedKeys {
            a: self.files.keys().peekable(),
            b: self.psbc.keys().peekable(),
        }
    }

    /// Precompiles every `.js`, `.jsx`, `.ts`, and `.tsx` file off-thread into [`psychoscript::CompiledModule`]s,
    /// decoding attached `.psbc` bytecode directly when present.
    /// Runs safely on any thread and fans out across CPU cores on native targets for large bundles.
    pub fn compile(&self) -> Result<Compiled, ScriptError> {
        self.compile_eager(None, ParallelMode::Auto)
    }

    /// Like [`Sources::compile`], reusing compiled bytecode for unchanged modules from `previous`.
    pub fn compile_from(&self, previous: &Compiled) -> Result<Compiled, ScriptError> {
        self.compile_eager(Some(previous), ParallelMode::Auto)
    }

    /// Precompiles (or decodes `.psbc` for) every uncached script module in parallel across
    /// available CPU cores using `std::thread::scope` (falling back to sequential execution on
    /// `wasm32`).
    pub fn compile_parallel(&self) -> Result<Compiled, ScriptError> {
        self.compile_eager(None, ParallelMode::Force)
    }

    /// Like [`Sources::compile_parallel`], reusing unchanged modules from `previous`.
    pub fn compile_parallel_from(&self, previous: &Compiled) -> Result<Compiled, ScriptError> {
        self.compile_eager(Some(previous), ParallelMode::Force)
    }

    /// Compiles (or decodes `.psbc` for) only the entry module immediately and defers non-entry
    /// script modules until their first `require()`. Each module's compiled bytecode is cached
    /// inside an `Arc` shared across all clones and [`Compiled::with_entry`] views of the returned
    /// bundle.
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
        if !self.files.contains_key(entry) && !self.psbc.contains_key(entry) {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                format!("the script has no {entry}"),
            ));
        }
        let mut modules = BTreeMap::new();
        let mut json_files = BTreeMap::new();
        let mut pending: Vec<PendingModule<'_>> = Vec::new();
        let mut pending_source_bytes = 0usize;
        let mut pending_psbc_bytes = 0usize;

        for path in self.paths() {
            if path.ends_with(".json") {
                if let Some(source) = self.files.get(path) {
                    json_files.insert(path.to_owned(), source.clone());
                }
                continue;
            }
            if !is_script_path(path) {
                continue;
            }
            let source = self.files.get(path);
            let psbc = self.psbc.get(path);
            if let Some(same) = previous
                .and_then(|p| p.bundle.modules.get(path))
                .filter(|m| m.matches_inputs(source, psbc) && m.is_cached())
            {
                // Propagate cached syntax error if any, otherwise reuse compiled slot directly.
                same.get_or_compile()?;
                modules.insert(path.to_owned(), same.clone());
                continue;
            }
            if let Some(bytes) = psbc {
                pending_psbc_bytes += bytes.len();
            } else if let Some(src) = source {
                pending_source_bytes += src.len();
            }
            pending.push(PendingModule { path, source, psbc });
        }

        let compiled_batch = match mode {
            ParallelMode::Force if pending.len() >= 2 => compile_batch_parallel(&pending)?,
            #[cfg(not(target_arch = "wasm32"))]
            ParallelMode::Auto
                if pending.len() >= 2
                    && (pending_source_bytes >= AUTO_PARALLEL_MIN_SOURCE_BYTES
                        || pending_psbc_bytes >= AUTO_PARALLEL_MIN_PSBC_BYTES) =>
            {
                compile_batch_parallel(&pending)?
            }
            _ => {
                let _ = (pending_source_bytes, pending_psbc_bytes);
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
        if !self.files.contains_key(entry) && !self.psbc.contains_key(entry) {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                format!("the script has no {entry}"),
            ));
        }
        let mut modules = BTreeMap::new();
        let mut json_files = BTreeMap::new();

        for path in self.paths() {
            if path.ends_with(".json") {
                if let Some(source) = self.files.get(path) {
                    json_files.insert(path.to_owned(), source.clone());
                }
                continue;
            }
            if !is_script_path(path) {
                continue;
            }
            let source = self.files.get(path);
            let psbc = self.psbc.get(path);
            if let Some(same) = previous
                .and_then(|p| p.bundle.modules.get(path))
                .filter(|m| m.matches_inputs(source, psbc))
            {
                modules.insert(path.to_owned(), same.clone());
                continue;
            }
            modules.insert(
                path.to_owned(),
                Arc::new(ModuleSlot::lazy(
                    path.to_owned(),
                    source.cloned(),
                    psbc.cloned(),
                )),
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

struct MergedKeys<'a, A, B> {
    a: Peekable<Keys<'a, String, A>>,
    b: Peekable<Keys<'a, String, B>>,
}

impl<'a, A, B> Iterator for MergedKeys<'a, A, B> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        match (self.a.peek(), self.b.peek()) {
            (Some(ak), Some(bk)) => match ak.cmp(bk) {
                Ordering::Less => self.a.next().map(String::as_str),
                Ordering::Greater => self.b.next().map(String::as_str),
                Ordering::Equal => {
                    self.b.next();
                    self.a.next().map(String::as_str)
                }
            },
            (Some(_), None) => self.a.next().map(String::as_str),
            (None, Some(_)) => self.b.next().map(String::as_str),
            (None, None) => None,
        }
    }
}

#[derive(Clone, Copy)]
enum ParallelMode {
    Auto,
    Force,
}

#[derive(Clone, Copy)]
struct PendingModule<'a> {
    path: &'a str,
    source: Option<&'a Arc<str>>,
    psbc: Option<&'a PsbcBytes>,
}

impl PendingModule<'_> {
    #[cfg(not(target_arch = "wasm32"))]
    fn schedule_weight(&self) -> usize {
        match (self.psbc, self.source) {
            (Some(bytes), _) => bytes.len(),
            (None, Some(src)) => src.len().saturating_mul(SOURCE_TO_PSBC_WEIGHT),
            (None, None) => 0,
        }
    }

    fn build_slot(&self) -> Result<Arc<ModuleSlot>, ScriptError> {
        let compiled = decode_or_compile(
            self.path,
            self.source.map(|s| &**s),
            self.psbc.map(PsbcBytes::as_slice),
        )?;
        Ok(Arc::new(ModuleSlot::precompiled(
            self.path.to_owned(),
            self.source.cloned(),
            self.psbc.cloned(),
            compiled,
        )))
    }
}

fn decode_or_compile(
    path: &str,
    source: Option<&str>,
    psbc: Option<&[u8]>,
) -> Result<psychoscript::CompiledModule, ScriptError> {
    if let Some(bytes) = psbc {
        let has_fallback = source.is_some_and(|s| !s.is_empty());
        match psychoscript::CompiledModule::from_bytes(bytes) {
            Ok(compiled) if compiled.name() == path => return Ok(compiled),
            Ok(compiled) if !has_fallback => {
                return Err(ScriptError::new(
                    ErrorKind::Syntax,
                    format!(
                        "{path}: precompiled module name '{}' does not match path",
                        compiled.name()
                    ),
                ));
            }
            Err(err) if !has_fallback => {
                return Err(ScriptError::new(
                    ErrorKind::Syntax,
                    format!("{path}: invalid precompiled module: {err}"),
                ));
            }
            Ok(_) | Err(_) => {
                // Invalid, stale-version, or path-mismatched `.psbc` falls back seamlessly to
                // compiling the non-empty accompanying source text.
            }
        }
    }
    match source {
        Some(src) => compile_one(path, src),
        None => Err(ScriptError::new(
            ErrorKind::Missing,
            format!("the script has no {path}"),
        )),
    }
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
    pending: &[PendingModule<'_>],
) -> Result<Vec<(String, Arc<ModuleSlot>)>, ScriptError> {
    let mut out = Vec::with_capacity(pending.len());
    for item in pending {
        let slot = item.build_slot()?;
        out.push((item.path.to_owned(), slot));
    }
    Ok(out)
}

#[cfg(not(target_arch = "wasm32"))]
fn compile_batch_parallel(
    pending: &[PendingModule<'_>],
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
    order.sort_by(|&a, &b| {
        pending[b]
            .schedule_weight()
            .cmp(&pending[a].schedule_weight())
    });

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
            let res = pending[idx].build_slot();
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
            None => pending[idx].build_slot()?,
        };
        out.push((pending[idx].path.to_owned(), slot));
    }
    Ok(out)
}

#[cfg(target_arch = "wasm32")]
fn compile_batch_parallel(
    pending: &[PendingModule<'_>],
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
enum SlotState {
    /// Not yet compiled or decoded.
    Uncompiled,
    /// Decoded/compiled `CompiledModule` (or syntax error) currently retained in memory.
    Cached(Result<psychoscript::CompiledModule, ScriptError>),
    /// Decoded successfully from `.psbc` earlier, then dropped after VM loading; re-decoded from
    /// `psbc` on demand if another VM or dynamic `require()` needs it.
    #[cfg(any(feature = "runtime", test))]
    Released,
}

#[derive(Debug)]
pub(crate) struct ModuleSlot {
    pub(crate) path: String,
    pub(crate) source: Option<Arc<str>>,
    psbc: Option<PsbcBytes>,
    state: Mutex<SlotState>,
}

impl ModuleSlot {
    fn lazy(path: String, source: Option<Arc<str>>, psbc: Option<PsbcBytes>) -> Self {
        ModuleSlot {
            path,
            source,
            psbc,
            state: Mutex::new(SlotState::Uncompiled),
        }
    }

    fn precompiled(
        path: String,
        source: Option<Arc<str>>,
        psbc: Option<PsbcBytes>,
        compiled: psychoscript::CompiledModule,
    ) -> Self {
        ModuleSlot {
            path,
            source,
            psbc,
            state: Mutex::new(SlotState::Cached(Ok(compiled))),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn matches_inputs(&self, source: Option<&Arc<str>>, psbc: Option<&PsbcBytes>) -> bool {
        self.source.as_ref() == source && self.psbc.as_ref() == psbc
    }

    #[cfg(any(feature = "runtime", test))]
    fn can_release(&self) -> bool {
        // Restrict release to `.psbc`-backed slots: re-decoding `.psbc` is fast and read-only bytes
        // stay mapped, whereas source-only dev/watch bundles keep their compiled bytecode cached
        // for zero-UI-compile dynamic `require()` and incremental `compile_from` reuse.
        self.psbc.is_some()
    }

    pub(crate) fn is_compiled(&self) -> bool {
        match *self.lock_state() {
            SlotState::Cached(_) => true,
            #[cfg(any(feature = "runtime", test))]
            SlotState::Released => true,
            SlotState::Uncompiled => false,
        }
    }

    fn is_cached(&self) -> bool {
        matches!(*self.lock_state(), SlotState::Cached(_))
    }

    #[cfg(test)]
    pub(crate) fn has_cached_module(&self) -> bool {
        matches!(*self.lock_state(), SlotState::Cached(Ok(_)))
    }

    pub(crate) fn get_or_compile(&self) -> Result<psychoscript::CompiledModule, ScriptError> {
        if let SlotState::Cached(ref cached) = *self.lock_state() {
            return cached.clone();
        }
        let res = decode_or_compile(
            &self.path,
            self.source.as_deref(),
            self.psbc.as_ref().map(PsbcBytes::as_slice),
        );
        let mut guard = self.lock_state();
        if let SlotState::Cached(ref cached) = *guard {
            return cached.clone();
        }
        *guard = SlotState::Cached(res.clone());
        res
    }

    /// Drops the retained `CompiledModule` once loaded into a VM for `.psbc`-backed slots, keeping
    /// `Err` diagnostics and source-only/owned-only slots cached.
    #[cfg(any(feature = "runtime", test))]
    pub(crate) fn release_compiled(&self) -> bool {
        if !self.can_release() {
            return false;
        }
        let dropped = {
            let mut guard = self.lock_state();
            if matches!(*guard, SlotState::Cached(Ok(_))) {
                Some(std::mem::replace(&mut *guard, SlotState::Released))
            } else {
                None
            }
        };
        dropped.is_some()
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

    /// Number of script modules in this bundle that have been compiled or decoded so far.
    pub fn compiled_module_count(&self) -> usize {
        self.bundle
            .modules
            .values()
            .filter(|m| m.is_compiled())
            .count()
    }

    /// Whether `file` has original source text in this compiled bundle without copying its text.
    pub fn has_source(&self, file: &str) -> bool {
        let key = normalize(file);
        self.bundle
            .modules
            .get(&key)
            .is_some_and(|m| m.source.is_some())
            || self.bundle.json_files.contains_key(&key)
    }

    /// The original source text of `file` (before any TypeScript/ESM transform).
    pub fn source_text(&self, file: &str) -> Option<&str> {
        let key = normalize(file);
        self.bundle
            .modules
            .get(&key)
            .and_then(|m| m.source.as_deref())
            .or_else(|| self.bundle.json_files.get(&key).map(|s| &**s))
    }

    /// Releases decoded `CompiledModule` caches for every `.psbc`-backed slot.
    #[cfg(feature = "runtime")]
    pub(crate) fn release_compiled(&self) {
        for slot in self.bundle.modules.values() {
            slot.release_compiled();
        }
    }

    #[cfg(all(test, feature = "runtime"))]
    pub(crate) fn cached_module_count(&self) -> usize {
        self.bundle
            .modules
            .values()
            .filter(|m| m.has_cached_module())
            .count()
    }

    #[cfg(feature = "runtime")]
    pub(crate) fn module(&self, path: &str) -> Option<&Arc<ModuleSlot>> {
        self.bundle.modules.get(path)
    }

    #[cfg(feature = "runtime")]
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

#[cfg(test)]
#[path = "sources_tests.rs"]
mod tests;
