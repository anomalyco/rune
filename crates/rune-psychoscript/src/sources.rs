//! [`Sources`] and [`Compiled`]: a script's in-memory files, precompiled off the UI thread into
//! [`psychoscript::CompiledModule`]s (or decoded directly from build-time `.psbc` bytecode via
//! [`precompile_module`] + [`Sources::with_psbc`]) so a reload with a syntax error keeps the
//! running VM intact and module loading on the UI thread never parses or compiles JS.

mod compiled;

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::collections::btree_map::Keys;
use std::iter::Peekable;
use std::sync::Arc;

pub use compiled::Compiled;
pub(crate) use compiled::ModuleSlot;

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

    #[cfg(feature = "runtime")]
    pub(super) fn retained_bytes_dedup(
        &self,
        seen_shared: &mut std::collections::HashSet<usize>,
    ) -> usize {
        match self {
            PsbcBytes::Static(_) => 0,
            PsbcBytes::Shared(arc) => {
                if seen_shared.insert(Arc::as_ptr(arc) as *const u8 as usize) {
                    (2 * std::mem::size_of::<usize>()).saturating_add(arc.len())
                } else {
                    0
                }
            }
        }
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
    #[inline]
    pub fn from_dir(dir: impl AsRef<std::path::Path>) -> std::io::Result<Self> {
        Self::from_dir_inner(dir.as_ref())
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    fn from_dir_inner(dir: &std::path::Path) -> std::io::Result<Self> {
        fn walk(
            dir: &std::path::Path,
            prefix: &mut String,
            out: &mut Sources,
        ) -> std::io::Result<()> {
            let base_len = prefix.len();
            for entry in std::fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();
                let is_dir = match entry.file_type() {
                    Ok(ft) if ft.is_dir() => true,
                    Ok(ft) if ft.is_symlink() => path.is_dir(),
                    Ok(_) => false,
                    Err(_) => path.is_dir(),
                };
                if is_dir {
                    if let Some(file_name) = path.file_name() {
                        if !prefix.is_empty() {
                            prefix.push('/');
                        }
                        prefix.push_str(&file_name.to_string_lossy());
                    }
                    let res = walk(&path, prefix, out);
                    prefix.truncate(base_len);
                    res?;
                } else {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or_default();
                    if is_script_path(name) || name.ends_with(".json") {
                        if !prefix.is_empty() {
                            prefix.push('/');
                        }
                        prefix.push_str(name);
                        let source = std::fs::read_to_string(&path)?;
                        out.insert(prefix.as_str(), source);
                        prefix.truncate(base_len);
                    }
                }
            }
            Ok(())
        }
        let mut out = Sources::new();
        out.folder = dir.file_name().map(|n| n.to_string_lossy().into_owned());
        let mut prefix = String::new();
        walk(dir, &mut prefix, &mut out)?;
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

    /// Approximate Rust-heap bytes owned by this source map, deduplicating shared `Arc<str>` and
    /// heap-owned `.psbc` `Arc<[u8]>` buffers via `seen_shared` (static `&'static [u8]` bytes are
    /// excluded because they do not reside on the Rust heap).
    #[cfg(feature = "runtime")]
    pub(crate) fn retained_bytes_dedup(
        &self,
        seen_shared: &mut std::collections::HashSet<usize>,
    ) -> usize {
        const RC_HEADER: usize = 2 * std::mem::size_of::<usize>();
        let mut bytes = self
            .folder
            .as_ref()
            .map_or(0, String::capacity)
            .saturating_add(self.entry.as_ref().map_or(0, String::capacity));
        for (k, v) in &self.files {
            bytes = bytes
                .saturating_add(k.capacity())
                .saturating_add(std::mem::size_of::<(String, Arc<str>)>());
            if !v.is_empty() && seen_shared.insert(Arc::as_ptr(v) as *const u8 as usize) {
                bytes = bytes.saturating_add(RC_HEADER).saturating_add(v.len());
            }
        }
        for (k, v) in &self.psbc {
            bytes = bytes
                .saturating_add(k.capacity())
                .saturating_add(std::mem::size_of::<(String, PsbcBytes)>())
                .saturating_add(v.retained_bytes_dedup(seen_shared));
        }
        bytes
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
        self.compile_bundle(None, Some(ParallelMode::Auto))
    }

    /// Like [`Sources::compile`], reusing compiled bytecode for unchanged modules from `previous`.
    pub fn compile_from(&self, previous: &Compiled) -> Result<Compiled, ScriptError> {
        self.compile_bundle(Some(previous), Some(ParallelMode::Auto))
    }

    /// Precompiles (or decodes `.psbc` for) every uncached script module in parallel across
    /// available CPU cores using `std::thread::scope` (falling back to sequential execution on
    /// `wasm32`).
    pub fn compile_parallel(&self) -> Result<Compiled, ScriptError> {
        self.compile_bundle(None, Some(ParallelMode::Force))
    }

    /// Like [`Sources::compile_parallel`], reusing unchanged modules from `previous`.
    pub fn compile_parallel_from(&self, previous: &Compiled) -> Result<Compiled, ScriptError> {
        self.compile_bundle(Some(previous), Some(ParallelMode::Force))
    }

    /// Compiles (or decodes `.psbc` for) only the entry module immediately and defers non-entry
    /// script modules until their first `require()`. Each module's compiled bytecode is cached
    /// inside an `Arc` shared across all clones and [`Compiled::with_entry`] views of the returned
    /// bundle.
    pub fn compile_lazy(&self) -> Result<Compiled, ScriptError> {
        self.compile_bundle(None, None)
    }

    /// Like [`Sources::compile_lazy`], reusing unchanged module slots (compiled or lazy) from `previous`.
    pub fn compile_lazy_from(&self, previous: &Compiled) -> Result<Compiled, ScriptError> {
        self.compile_bundle(Some(previous), None)
    }

    fn compile_bundle(
        &self,
        previous: Option<&Compiled>,
        eager_mode: Option<ParallelMode>,
    ) -> Result<Compiled, ScriptError> {
        let entry = self.entry_path();
        if !self.files.contains_key(entry) && !self.psbc.contains_key(entry) {
            return Err(missing_module(entry));
        }
        let eager = eager_mode.is_some();
        let (mut modules, mut json_files) = (BTreeMap::new(), BTreeMap::new());
        let mut pending: Vec<PendingModule<'_>> = if eager && previous.is_none() {
            Vec::with_capacity(self.files.len().max(self.psbc.len()))
        } else {
            Vec::new()
        };
        let (mut pending_source_bytes, mut pending_psbc_bytes) = (0usize, 0usize);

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
            let (source, psbc) = (self.files.get(path), self.psbc.get(path));
            if let Some(same) = previous
                .and_then(|p| p.slot(path))
                .filter(|m| m.matches_inputs(source, psbc) && (!eager || m.is_cached()))
            {
                if eager {
                    // Propagate cached syntax error if any, otherwise reuse compiled slot directly.
                    same.get_or_compile()?;
                }
                modules.insert(path.to_owned(), same.clone());
                continue;
            }
            if eager {
                if let Some(bytes) = psbc {
                    pending_psbc_bytes += bytes.len();
                } else if let Some(src) = source {
                    pending_source_bytes += src.len();
                }
                pending.push(PendingModule { path, source, psbc });
            } else {
                let slot = ModuleSlot::lazy(path.to_owned(), source.cloned(), psbc.cloned());
                modules.insert(path.to_owned(), Arc::new(slot));
            }
        }

        if let Some(mode) = eager_mode {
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
            modules.extend(compiled_batch);
        } else if let Some(entry_slot) = modules.get(entry) {
            entry_slot.get_or_compile()?;
        }

        Ok(Compiled::new(
            modules,
            json_files,
            self.folder.clone(),
            entry.to_owned(),
        ))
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

fn missing_module(path: &str) -> ScriptError {
    ScriptError::new(ErrorKind::Missing, format!("the script has no {path}"))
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
        None => Err(missing_module(path)),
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
    pending
        .iter()
        .map(|item| Ok((item.path.to_owned(), item.build_slot()?)))
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
fn compile_batch_parallel(
    pending: &[PendingModule<'_>],
) -> Result<Vec<(String, Arc<ModuleSlot>)>, ScriptError> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(pending.len());
    if workers <= 1 {
        return compile_batch_sequential(pending);
    }

    // Longest-processing-time-first dispatch keeps large entry files from tail-stalling.
    let mut order: Vec<usize> = (0..pending.len()).collect();
    order.sort_unstable_by(|&a, &b| {
        pending[b]
            .schedule_weight()
            .cmp(&pending[a].schedule_weight())
    });

    let next = AtomicUsize::new(0);
    let (order_ref, next_ref) = (&order, &next);

    type WorkerItem = (usize, Result<Arc<ModuleSlot>, ScriptError>);
    let run_worker = || -> Vec<WorkerItem> {
        let mut local = Vec::with_capacity(pending.len().div_ceil(workers));
        loop {
            let slot = next_ref.fetch_add(1, Ordering::Relaxed);
            if slot >= order_ref.len() {
                break;
            }
            let idx = order_ref[slot];
            local.push((idx, pending[idx].build_slot()));
        }
        local
    };

    let mut per_worker: Vec<Vec<WorkerItem>> = Vec::with_capacity(workers);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (1..workers).map(|_| scope.spawn(run_worker)).collect();
        per_worker.push(run_worker());
        per_worker.extend(handles.into_iter().filter_map(|h| h.join().ok()));
    });

    // Reassemble in original sorted path order so diagnostics remain deterministic.
    let mut results: Vec<Option<Result<Arc<ModuleSlot>, ScriptError>>> =
        (0..pending.len()).map(|_| None).collect();
    for (idx, res) in per_worker.into_iter().flatten() {
        results[idx] = Some(res);
    }
    results
        .into_iter()
        .enumerate()
        .map(|(idx, item)| {
            let slot = item.unwrap_or_else(|| pending[idx].build_slot())?;
            Ok((pending[idx].path.to_owned(), slot))
        })
        .collect()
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

pub(crate) fn normalize(path: &str) -> String {
    path.replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_owned()
}

#[cfg(test)]
#[path = "sources_tests.rs"]
mod tests;
