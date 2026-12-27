//! [`Sources`] and [`Compiled`]: a script's in-memory files, precompiled off the UI thread into
//! [`psychoscript::CompiledModule`]s (or decoded directly from build-time `.psbc` bytecode via
//! `precompile_module` / `precompile_module_stripped` + [`Sources::with_psbc`]) so a reload with
//! a syntax error keeps the
//! running VM intact and module loading on the UI thread never parses or compiles JS.

mod bundle;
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

/// Maximum module source size accepted when reading or compiling plugin modules (2 MiB).
#[cfg(any(
    feature = "compiler",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
const MAX_MODULE_BYTES: usize = 2 * 1024 * 1024;

/// Maximum subdirectory nesting depth traversed by [`Sources::from_dir`].
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
const MAX_DIR_DEPTH: usize = 32;

/// Maximum number of script and JSON files loaded by [`Sources::from_dir`].
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
const MAX_DIR_FILES: usize = 4_096;

/// Maximum cumulative UTF-8 bytes loaded by [`Sources::from_dir`] (32 MiB).
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
const MAX_DIR_TOTAL_BYTES: usize = 32 * 1024 * 1024;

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
                if seen_shared.insert(Arc::as_ptr(arc).cast::<()>().addr()) {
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
#[cfg(feature = "compiler")]
pub fn precompile_module(path: &str, source: &str) -> Result<Vec<u8>, ScriptError> {
    precompile_module_inner(path, source, false)
}

/// Like [`precompile_module`], but encodes the `.psbc` artifact via
/// [`psychoscript::CompiledModule::to_bytes_stripped`] so the embedded JS source text is omitted
/// while preserving module and function names in stack traces (line/column locations collapse to
/// `:1:1` once source text is stripped, and `Function.prototype.toString` returns the
/// `[native code]` form).
///
/// Intended for size-constrained targets such as `wasm32` release builds where embedded source
/// text and durable snapshots are not required.
#[cfg(feature = "compiler")]
pub fn precompile_module_stripped(path: &str, source: &str) -> Result<Vec<u8>, ScriptError> {
    precompile_module_inner(path, source, true)
}

#[cfg(feature = "compiler")]
fn precompile_module_inner(
    path: &str,
    source: &str,
    strip_source: bool,
) -> Result<Vec<u8>, ScriptError> {
    let path = normalize(path);
    if !is_script_path(&path) {
        return Err(ScriptError::new(
            ErrorKind::Syntax,
            format!("{path}: precompile_module only supports .js, .jsx, .ts, or .tsx modules"),
        ));
    }
    compile_one(&path, source).map(|m| {
        if strip_source {
            m.to_bytes_stripped()
        } else {
            m.to_bytes()
        }
    })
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

    /// Attaches precompiled `.psbc` bytecode (produced by `precompile_module` or `precompile_module_stripped`) for `path`.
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

    /// Reads every regular `.js`, `.jsx`, `.ts`, `.tsx` (excluding `.d.ts`), and `.json` file under
    /// `dir`, iteratively.
    ///
    /// Refuses symlinks (and Windows reparse points), non-regular script/JSON files such as FIFOs,
    /// and directories exceeding built-in depth (32), file count (4,096), per-file size (2 MiB),
    /// or total loaded size (32 MiB) limits.
    #[inline]
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub fn from_dir(dir: impl AsRef<std::path::Path>) -> std::io::Result<Self> {
        Self::from_dir_with_limits(dir.as_ref(), DirLimits::DEFAULT)
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    fn from_dir_with_limits(dir: &std::path::Path, limits: DirLimits) -> std::io::Result<Self> {
        let root_meta = std::fs::symlink_metadata(dir)?;
        if is_symlink_or_reparse(&root_meta) || !root_meta.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("script root must be a non-symlink directory: {}", dir.display()),
            ));
        }

        let mut out = Sources::new();
        out.folder = dir.file_name().map(|n| n.to_string_lossy().into_owned());
        let mut stack = vec![(dir.to_path_buf(), String::new(), 0usize)];
        let mut file_count = 0usize;
        let mut total_bytes = 0usize;

        while let Some((cur_dir, prefix, depth)) = stack.pop() {
            for entry in std::fs::read_dir(&cur_dir)? {
                let entry = entry?;
                let file_type = entry.file_type()?;
                let path = entry.path();
                if file_type.is_symlink() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("refusing symlink in script directory: {}", path.display()),
                    ));
                }
                if file_type.is_dir() {
                    #[cfg(windows)]
                    if is_symlink_or_reparse(&std::fs::symlink_metadata(&path)?) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            format!(
                                "refusing reparse point in script directory: {}",
                                path.display()
                            ),
                        ));
                    }
                    if depth >= limits.max_depth {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            format!(
                                "script directory exceeds maximum depth ({})",
                                limits.max_depth
                            ),
                        ));
                    }
                    let mut next_prefix = prefix.clone();
                    if let Some(file_name) = path.file_name() {
                        if !next_prefix.is_empty() {
                            next_prefix.push('/');
                        }
                        next_prefix.push_str(&file_name.to_string_lossy());
                    }
                    stack.push((path, next_prefix, depth + 1));
                } else {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or_default();
                    if !is_script_path(name) && !name.ends_with(".json") {
                        continue;
                    }
                    if !file_type.is_file() {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            format!(
                                "refusing non-regular file in script directory: {}",
                                path.display()
                            ),
                        ));
                    }
                    if file_count >= limits.max_files {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            format!(
                                "script directory exceeds maximum file count ({})",
                                limits.max_files
                            ),
                        ));
                    }
                    let remaining = limits.max_total_bytes.saturating_sub(total_bytes);
                    let source =
                        read_regular_utf8_bounded(&path, limits.max_file_bytes, remaining)?;
                    total_bytes = total_bytes.saturating_add(source.len());
                    file_count += 1;
                    let mut key = String::with_capacity(
                        prefix.len() + usize::from(!prefix.is_empty()) + name.len(),
                    );
                    if !prefix.is_empty() {
                        key.push_str(&prefix);
                        key.push('/');
                    }
                    key.push_str(name);
                    out.insert(key, source);
                }
            }
        }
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
            if !v.is_empty() && seen_shared.insert(Arc::as_ptr(v).cast::<()>().addr()) {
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

fn missing_module(path: &str) -> ScriptError {
    ScriptError::new(ErrorKind::Missing, format!("the script has no {path}"))
}

#[cfg(feature = "compiler")]
fn has_source_fallback(source: Option<&str>) -> bool {
    source.is_some_and(|s| !s.is_empty())
}

#[cfg(not(feature = "compiler"))]
fn has_source_fallback(_source: Option<&str>) -> bool {
    false
}

fn decode_or_compile(
    path: &str,
    source: Option<&str>,
    psbc: Option<&[u8]>,
) -> Result<psychoscript::CompiledModule, ScriptError> {
    if let Some(bytes) = psbc {
        let has_fallback = has_source_fallback(source);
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
                // compiling the non-empty accompanying source text when `compiler` is enabled.
            }
        }
    }
    match source {
        Some(src) => compile_one(path, src),
        None => Err(missing_module(path)),
    }
}

#[cfg(feature = "compiler")]
fn compile_one(path: &str, source: &str) -> Result<psychoscript::CompiledModule, ScriptError> {
    if source.len() > MAX_MODULE_BYTES {
        return Err(ScriptError::new(
            ErrorKind::Syntax,
            format!("{path}: module exceeds maximum size ({MAX_MODULE_BYTES} bytes)"),
        ));
    }
    let (transformed, freeze_param) = crate::transform::transform_module(path, source)?;
    let wrapped = wrap_module_source(&transformed, freeze_param.as_deref());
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

#[cfg(not(feature = "compiler"))]
fn compile_one(path: &str, _source: &str) -> Result<psychoscript::CompiledModule, ScriptError> {
    Err(ScriptError::new(
        ErrorKind::Syntax,
        format!(
            "{path}: runtime JS compilation is disabled (compiled without `compiler` feature); attach precompiled .psbc bytecode via Sources::with_psbc"
        ),
    ))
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
#[cfg(feature = "compiler")]
pub(crate) fn wrap_module_source(source: &str, freeze_param: Option<&str>) -> String {
    let mut out = String::with_capacity(source.len() + 80);
    out.push_str("return (function(require, module, exports");
    if let Some(param) = freeze_param {
        out.push_str(", ");
        out.push_str(param);
    }
    out.push_str(") {");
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

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Clone, Copy)]
struct DirLimits {
    max_depth: usize,
    max_files: usize,
    max_file_bytes: usize,
    max_total_bytes: usize,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl DirLimits {
    const DEFAULT: Self = Self {
        max_depth: MAX_DIR_DEPTH,
        max_files: MAX_DIR_FILES,
        max_file_bytes: MAX_MODULE_BYTES,
        max_total_bytes: MAX_DIR_TOTAL_BYTES,
    };
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

#[cfg(unix)]
const fn unix_nofollow_nonblock() -> Option<i32> {
    if cfg!(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    )) {
        // BSD / Darwin ABI: O_NOFOLLOW (0x0100) | O_NONBLOCK (0x0004).
        Some(0x0100 | 0x0004)
    } else if cfg!(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86", target_arch = "x86_64", target_arch = "riscv64"),
    )) {
        // Linux / Android (x86, x86_64, riscv64): O_NOFOLLOW (0x0002_0000) | O_NONBLOCK (0x0800).
        Some(0x0002_0000 | 0x0800)
    } else if cfg!(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "arm", target_arch = "aarch64"),
    )) {
        // Linux / Android (arm, aarch64): O_NOFOLLOW (0x8000) | O_NONBLOCK (0x0800).
        Some(0x8000 | 0x0800)
    } else {
        None
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn read_regular_utf8_bounded(
    path: &std::path::Path,
    max_file_bytes: usize,
    remaining_total_bytes: usize,
) -> std::io::Result<String> {
    use std::io::Read as _;

    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    let has_nofollow = if let Some(flags) = unix_nofollow_nonblock() {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(flags);
        true
    } else {
        false
    };
    #[cfg(windows)]
    let has_nofollow = {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        true
    };
    #[cfg(not(any(unix, windows)))]
    let has_nofollow = false;

    if !has_nofollow {
        let meta = std::fs::symlink_metadata(path)?;
        if is_symlink_or_reparse(&meta) || !meta.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("refusing non-regular file in script directory: {}", path.display()),
            ));
        }
    }

    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("refusing non-regular file in script directory: {}", path.display()),
        ));
    }
    if meta.len() > max_file_bytes as u64 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "script file exceeds maximum size ({max_file_bytes} bytes): {}",
                path.display()
            ),
        ));
    }
    if meta.len() > remaining_total_bytes as u64 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "script directory exceeds maximum total size while reading {}",
                path.display()
            ),
        ));
    }

    let cap = max_file_bytes.min(remaining_total_bytes);
    let prealloc = usize::try_from(meta.len()).unwrap_or(0).min(cap);
    let mut buf = Vec::with_capacity(prealloc);
    file.take((cap as u64).saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() > max_file_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "script file exceeds maximum size ({max_file_bytes} bytes): {}",
                path.display()
            ),
        ));
    }
    if buf.len() > remaining_total_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "script directory exceeds maximum total size while reading {}",
                path.display()
            ),
        ));
    }
    String::from_utf8(buf)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod from_dir_tests;
#[cfg(test)]
#[path = "sources_tests.rs"]
mod tests;
