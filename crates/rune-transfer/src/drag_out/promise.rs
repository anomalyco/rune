#![forbid(unsafe_code)]

//! Lazy promised files carried by [`super::DragItem`]: filenames are sanitized immediately, while
//! writer closures execute at most once after the user actually drops onto a target.

use std::borrow::Cow;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use rustc_hash::FxHashSet;

/// Maximum leaf filename size enforced in both UTF-8 bytes (POSIX `NAME_MAX`) and UTF-16 code
/// units (Windows `FILEDESCRIPTORW::cFileName` holds 260 units including the NUL terminator).
const MAX_FILENAME_UNITS: usize = 255;

/// Maximum extension length (in UTF-8 bytes, including the leading `.`) preserved during
/// filename truncation so pathological all-extension names still keep room for a stem.
const MAX_PRESERVED_EXT_BYTES: usize = 64;

/// Default filename substituted when a caller supplies an empty, traversal-only, or invalid name.
const FALLBACK_FILENAME: &str = "file";

/// Name of the Rune-managed temporary staging root under `std::env::temp_dir()`.
#[cfg(not(target_arch = "wasm32"))]
const STAGING_ROOT_NAME: &str = "rune-drag-promises";

/// Stale staged drop directories older than this are swept on subsequent promise staging.
#[cfg(not(target_arch = "wasm32"))]
const STALE_STAGING_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

type WriteFn = Box<dyn FnOnce(&Path) -> io::Result<()> + Send>;
type ErrorFn = Box<dyn FnOnce(&io::Error) + Send>;

enum PromiseSlot {
    /// Not yet executed; holds the one-shot writer and optional error callback.
    Ready {
        write: WriteFn,
        on_error: Option<ErrorFn>,
    },
    /// Currently executing on a worker thread; concurrent callers wait on `ready`.
    Running,
    /// Completed successfully to the recorded path.
    Written(PathBuf),
    /// Failed or panicked; cached so repeated requests never re-run the writer.
    Failed(io::ErrorKind, String),
}

struct PromiseInner {
    slot: Mutex<PromiseSlot>,
    ready: Condvar,
}

/// Ensures `PromiseSlot::Running` can never stay stuck if something aborts before settling.
struct RunningGuard<'a> {
    inner: &'a PromiseInner,
    settled: bool,
}

impl Drop for RunningGuard<'_> {
    fn drop(&mut self) {
        if !self.settled {
            let mut guard = self.inner.slot.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(*guard, PromiseSlot::Running) {
                *guard = PromiseSlot::Failed(
                    io::ErrorKind::Other,
                    "promised file writer aborted".to_owned(),
                );
            }
            self.inner.ready.notify_all();
        }
    }
}

/// A file promised by a [`super::DragItem`] whose contents are written lazily after a drop.
///
/// Use [`PromisedFile::new`] (writes directly to a destination [`Path`]) or
/// [`PromisedFile::bytes`] (produces bytes in memory), or the shorthands
/// [`super::DragItem::promise`] and [`super::DragItem::promise_bytes`].
///
/// The filename is sanitized at construction time so it is always a single safe leaf component
/// with no path separators (`/` or `\`), traversal segments (`..`), NUL/control bytes, bidi
/// override characters, or Windows reserved device names.
///
/// The writer closure runs **at most once**, off the UI thread where the platform allows (macOS
/// `NSOperationQueue`, Windows async `IDataObjectAsyncCapability`, Linux Wayland and X11 worker
/// threads), and is **never called** if the drag is cancelled before drop. Cloning a
/// `PromisedFile` shares the underlying one-shot writer and cached result.
///
/// ```
/// # use rune_transfer::PromisedFile;
/// let promise = PromisedFile::bytes("../../report.pdf", || Ok(b"%PDF-1.7".to_vec()))
///     .mime("application/pdf")
///     .size_hint(8);
/// assert_eq!(promise.name(), "report.pdf");
/// assert_eq!(promise.mime_type(), Some("application/pdf"));
/// assert_eq!(promise.size(), Some(8));
/// ```
#[derive(Clone)]
pub struct PromisedFile {
    name: String,
    mime: Option<String>,
    size_hint: Option<u64>,
    inner: Arc<PromiseInner>,
}

impl std::fmt::Debug for PromisedFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromisedFile")
            .field("name", &self.name)
            .field("mime", &self.mime)
            .field("size_hint", &self.size_hint)
            .finish_non_exhaustive()
    }
}

impl PartialEq for PromisedFile {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.mime == other.mime
            && self.size_hint == other.size_hint
            && Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl PromisedFile {
    /// Promises a file named `name` (sanitized to a safe leaf filename) whose contents are written
    /// to the destination path supplied to `write` when the user drops the drag.
    pub fn new(
        name: impl AsRef<str>,
        write: impl FnOnce(&Path) -> io::Result<()> + Send + 'static,
    ) -> Self {
        Self {
            name: sanitize_promise_name(name.as_ref()),
            mime: None,
            size_hint: None,
            inner: Arc::new(PromiseInner {
                slot: Mutex::new(PromiseSlot::Ready {
                    write: Box::new(write),
                    on_error: None,
                }),
                ready: Condvar::new(),
            }),
        }
    }

    /// Promises a file named `name` (sanitized to a safe leaf filename) whose contents are
    /// produced lazily as bytes when the user drops the drag.
    pub fn bytes(
        name: impl AsRef<str>,
        produce: impl FnOnce() -> io::Result<Vec<u8>> + Send + 'static,
    ) -> Self {
        Self::new(name, move |dest| {
            let bytes = produce()?;
            std::fs::write(dest, bytes)
        })
    }

    /// Optional MIME type hint (for example `"application/pdf"` or `"image/png"`), used on macOS
    /// to choose the `NSFilePromiseProvider` Uniform Type Identifier. Invalid MIME strings
    /// (empty, > 255 bytes, non-ASCII, control characters, or leading/trailing spaces) are
    /// ignored.
    pub fn mime(mut self, mime: impl Into<String>) -> Self {
        let mime = mime.into();
        if super::valid_mime(&mime) {
            self.mime = Some(mime);
        }
        self
    }

    /// Optional known byte length hint, advertised up front on platforms whose virtual-file
    /// descriptors carry a file size (Windows `FILEDESCRIPTORW::FD_FILESIZE`).
    pub fn size_hint(mut self, bytes: u64) -> Self {
        self.size_hint = Some(bytes);
        self
    }

    /// Optional callback invoked at most once if the writer returns an error (or panics),
    /// alongside the receiver's own failure UI where the platform provides one. Not invoked on
    /// success or when a drag is cancelled.
    pub fn on_error(self, f: impl FnOnce(&io::Error) + Send + 'static) -> Self {
        let mut guard = self.inner.slot.lock().unwrap_or_else(|e| e.into_inner());
        if let PromiseSlot::Ready { on_error, .. } = &mut *guard {
            *on_error = Some(Box::new(f));
        }
        drop(guard);
        self
    }

    /// The sanitized leaf filename presented to drop targets.
    pub fn name(&self) -> &str { &self.name }

    /// The optional MIME type hint attached via [`PromisedFile::mime`].
    pub fn mime_type(&self) -> Option<&str> { self.mime.as_deref() }

    /// The optional byte length hint attached via [`PromisedFile::size_hint`].
    pub fn size(&self) -> Option<u64> { self.size_hint }

    /// Fulfills this promise into `dest` at most once. Concurrent callers wait for the first
    /// execution to finish and reuse its outcome; if already written to a different path, copies
    /// from the previously written file rather than re-invoking the writer.
    #[cfg_attr(not(any(test, target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub fn fulfill_to(&self, dest: &Path) -> io::Result<()> {
        let (write, on_error) = {
            let mut guard = self.inner.slot.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                match &*guard {
                    PromiseSlot::Running => {
                        guard = self.inner.ready.wait(guard).unwrap_or_else(|e| e.into_inner());
                    }
                    PromiseSlot::Written(prev) => {
                        if prev == dest {
                            return Ok(());
                        }
                        let prev = prev.clone();
                        drop(guard);
                        std::fs::copy(&prev, dest)?;
                        return Ok(());
                    }
                    PromiseSlot::Failed(kind, msg) => {
                        return Err(io::Error::new(*kind, msg.clone()));
                    }
                    PromiseSlot::Ready { .. } => {
                        let prev = std::mem::replace(&mut *guard, PromiseSlot::Running);
                        let PromiseSlot::Ready { write, on_error } = prev else {
                            unreachable!();
                        };
                        break (write, on_error);
                    }
                }
            }
        };

        let mut running_guard = RunningGuard { inner: &self.inner, settled: false };
        let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| write(dest))) {
            Ok(res) => res,
            Err(_) => Err(io::Error::other("promised file writer panicked")),
        };

        if let Err(ref err) = result
            && let Some(cb) = on_error
            && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(err))).is_err()
        {
            eprintln!("rune: promised file error callback panicked");
        }

        let mut guard = self.inner.slot.lock().unwrap_or_else(|e| e.into_inner());
        *guard = match &result {
            Ok(()) => PromiseSlot::Written(dest.to_path_buf()),
            Err(err) => PromiseSlot::Failed(err.kind(), err.to_string()),
        };
        running_guard.settled = true;
        self.inner.ready.notify_all();
        drop(guard);
        result
    }
}

/// Sanitizes a caller-provided promised filename into a single safe leaf filename across macOS,
/// Windows, and Linux.
///
/// Strips NUL, control, and Unicode bidirectional override characters; discards directory prefixes
/// separated by `/` or `\`; rejects empty, `.`, `..`, and dot-only names; replaces Windows-illegal
/// characters (`< > : " | ? *`) with `_`; trims leading whitespace and trailing dots/spaces;
/// prefixes Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`..`COM9`,
/// `LPT1`..`LPT9`, `CONIN$`, `CONOUT$`) with `_`; and truncates cleanly within 255 UTF-8 bytes
/// and 255 UTF-16 code units while preserving a reasonable extension.
pub fn sanitize_promise_name(raw: &str) -> String {
    let cleaned: Cow<'_, str> = if raw.chars().any(|c| c.is_control() || is_bidi_control(c)) {
        Cow::Owned(
            raw.chars()
                .filter(|&c| !c.is_control() && !is_bidi_control(c))
                .collect(),
        )
    } else {
        Cow::Borrowed(raw)
    };
    let trimmed_slashes = cleaned.trim_end_matches(['/', '\\']);
    let leaf = trimmed_slashes.rsplit(['/', '\\']).next().unwrap_or("");
    let replaced: Cow<'_, str> = if leaf
        .bytes()
        .any(|b| matches!(b, b'<' | b'>' | b':' | b'"' | b'|' | b'?' | b'*'))
    {
        Cow::Owned(
            leaf.chars()
                .map(|c| match c {
                    '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
                    other => other,
                })
                .collect(),
        )
    } else {
        Cow::Borrowed(leaf)
    };
    let trimmed = replaced
        .trim_start()
        .trim_end_matches(|c: char| c.is_whitespace() || c == '.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." || trimmed.chars().all(|c| c == '.') {
        return FALLBACK_FILENAME.to_owned();
    }
    let prefixed: Cow<'_, str> = if is_windows_reserved(trimmed) {
        let mut s = String::with_capacity(trimmed.len() + 1);
        s.push('_');
        s.push_str(trimmed);
        Cow::Owned(s)
    } else {
        Cow::Borrowed(trimmed)
    };
    let name = truncate_filename(prefixed, MAX_FILENAME_UNITS);
    let final_len = {
        let final_trimmed = name.trim_end_matches(|c: char| c.is_whitespace() || c == '.');
        if final_trimmed.is_empty()
            || final_trimmed == "."
            || final_trimmed == ".."
            || final_trimmed.chars().all(|c| c == '.')
            || !is_single_normal_component(final_trimmed)
        {
            return FALLBACK_FILENAME.to_owned();
        }
        final_trimmed.len()
    };
    match name {
        Cow::Owned(mut s) => {
            s.truncate(final_len);
            s
        }
        Cow::Borrowed(s) => s[..final_len].to_owned(),
    }
}

/// Returns collision-free leaf filenames (case-insensitively deduplicated with `" (2)"`, `" (3)"`,
/// etc., preserving extensions and staying within `MAX_FILENAME_UNITS`) preserving input order.
#[cfg_attr(not(any(test, target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[inline]
pub fn unique_sanitized_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    unique_sanitized_names_inner(&mut names.into_iter())
}

/// Non-generic body of [`unique_sanitized_names`], compiled once for every caller's iterator.
#[cfg_attr(not(any(test, target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
fn unique_sanitized_names_inner<'a>(iter: &mut dyn Iterator<Item = &'a str>) -> Vec<String> {
    use std::fmt::Write as _;
    #[inline]
    fn lowercase_key(s: &str) -> String {
        if s.is_ascii() {
            s.to_ascii_lowercase()
        } else {
            s.to_lowercase()
        }
    }
    let cap = iter.size_hint().0;
    let mut seen: FxHashSet<String> = FxHashSet::with_capacity_and_hasher(cap, Default::default());
    let mut out = Vec::with_capacity(cap);
    let mut suffix = String::new();
    for base in iter {
        let key = lowercase_key(base);
        if seen.insert(key) {
            out.push(base.to_owned());
            continue;
        }
        let (stem, ext) = split_stem_ext(base);
        let mut n = 2usize;
        loop {
            suffix.clear();
            write!(suffix, " ({n})").ok();
            let candidate = format_with_suffix(stem, &suffix, ext, MAX_FILENAME_UNITS);
            if seen.insert(lowercase_key(&candidate)) {
                out.push(candidate);
                break;
            }
            n = n.saturating_add(1);
        }
    }
    out
}

/// Returns collision-free leaf filenames matching `promises` order.
#[cfg_attr(not(any(test, target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub fn unique_promise_names(promises: &[PromisedFile]) -> Vec<String> {
    unique_sanitized_names(promises.iter().map(PromisedFile::name))
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let bytes = stem.as_bytes();
    if bytes.len() < 3 || bytes.len() > 7 || !stem.is_ascii() {
        return false;
    }
    let mut upper = [0u8; 7];
    for (dst, &b) in upper.iter_mut().zip(bytes) {
        *dst = b.to_ascii_uppercase();
    }
    matches!(
        &upper[..bytes.len()],
        b"CON" | b"PRN" | b"AUX" | b"NUL" | b"CONIN$" | b"CONOUT$"
            | b"COM1" | b"COM2" | b"COM3" | b"COM4" | b"COM5" | b"COM6" | b"COM7" | b"COM8" | b"COM9"
            | b"LPT1" | b"LPT2" | b"LPT3" | b"LPT4" | b"LPT5" | b"LPT6" | b"LPT7" | b"LPT8" | b"LPT9"
    )
}

fn is_single_normal_component(name: &str) -> bool {
    let mut comps = Path::new(name).components();
    matches!((comps.next(), comps.next()), (Some(Component::Normal(_)), None))
}

fn split_stem_ext(name: &str) -> (&str, &str) {
    if let Some(dot) = name.rfind('.')
        && dot > 0
    {
        let ext = &name[dot..];
        if ext.len() > 1 && ext.len() <= MAX_PRESERVED_EXT_BYTES {
            return (&name[..dot], ext);
        }
    }
    (name, "")
}

/// Every char takes at most as many UTF-16 units as UTF-8 bytes (1/2/3/4 bytes -> 1/1/1/2
/// units), so the byte length bounds the UTF-16 length too: no `encode_utf16()` pass needed.
fn fits_limit(s: &str, max_units: usize) -> bool {
    s.len() <= max_units
}

fn truncate_prefix(s: &str, max_bytes: usize, max_utf16: usize) -> &str {
    let mut bytes = 0usize;
    let mut utf16 = 0usize;
    for (idx, ch) in s.char_indices() {
        let cb = ch.len_utf8();
        let cu = ch.len_utf16();
        if bytes + cb > max_bytes || utf16 + cu > max_utf16 {
            return &s[..idx];
        }
        bytes += cb;
        utf16 += cu;
    }
    s
}

fn truncate_filename(name: Cow<'_, str>, max_units: usize) -> Cow<'_, str> {
    if fits_limit(&name, max_units) {
        return name;
    }
    let (stem, ext) = split_stem_ext(&name);
    let ext_utf16 = ext.encode_utf16().count();
    if !ext.is_empty() && ext.len() < max_units && ext_utf16 < max_units {
        let prefix = truncate_prefix(stem, max_units - ext.len(), max_units - ext_utf16);
        if !prefix.is_empty() {
            let mut out = String::with_capacity(prefix.len() + ext.len());
            out.push_str(prefix);
            out.push_str(ext);
            return Cow::Owned(out);
        }
    }
    Cow::Owned(truncate_prefix(&name, max_units, max_units).to_owned())
}

fn format_with_suffix(stem: &str, suffix: &str, ext: &str, max_units: usize) -> String {
    let tail_bytes = suffix.len().saturating_add(ext.len());
    let tail_utf16 = suffix.encode_utf16().count().saturating_add(ext.encode_utf16().count());
    let avail_bytes = max_units.saturating_sub(tail_bytes);
    let avail_utf16 = max_units.saturating_sub(tail_utf16);
    let prefix = truncate_prefix(stem, avail_bytes, avail_utf16);
    let mut out = String::with_capacity(prefix.len() + suffix.len() + ext.len());
    out.push_str(prefix);
    out.push_str(suffix);
    out.push_str(ext);
    out
}

/// Creates a fresh private staging directory under `temp_dir()/rune-drag-promises/` for one drop,
/// sweeping stale directories from previous runs (best-effort) on first use.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub fn create_staging_dir() -> io::Result<PathBuf> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static NEXT_SEQ: AtomicU64 = AtomicU64::new(0);
    static SWEPT: AtomicBool = AtomicBool::new(false);

    let root = std::env::temp_dir().join(STAGING_ROOT_NAME);
    let now = rune_core::time::system_now();
    if !SWEPT.swap(true, Ordering::Relaxed) {
        sweep_stale_staging_dirs_in(&root, now, STALE_STAGING_AGE);
    }

    let stamp = now
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = root.join(format!("{}-{stamp}-{seq}", std::process::id()));
    std::fs::create_dir_all(&dir)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).ok();
    }

    Ok(dir)
}

/// Removes subdirectories inside `root` whose modification time is older than `now - max_age`.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub fn sweep_stale_staging_dirs_in(
    root: &Path,
    now: std::time::SystemTime,
    max_age: std::time::Duration,
) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_dir() {
            continue;
        }
        let Ok(modified) = meta.modified() else { continue };
        let Ok(age) = now.duration_since(modified) else { continue };
        if age >= max_age {
            std::fs::remove_dir_all(entry.path()).ok();
        }
    }
}

/// Fulfills each promise in `promises` into collision-free sanitized paths inside `dir`, removing
/// any partial file left by a failing writer. Returns the successfully written paths in order.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub fn stage_promises_in(dir: &Path, promises: &[PromisedFile]) -> Vec<PathBuf> {
    let names = unique_promise_names(promises);
    let mut written = Vec::with_capacity(promises.len());
    for (promise, name) in promises.iter().zip(names) {
        let dest = dir.join(name);
        match promise.fulfill_to(&dest) {
            Ok(()) => written.push(dest),
            Err(_) => {
                std::fs::remove_file(&dest).ok();
            }
        }
    }
    written
}

/// Lazily stages `promises` into a fresh temp directory and encodes `existing` plus the written
/// staged paths as an RFC 2483 `text/uri-list`. Removes the staging directory if zero promises
/// succeeded, and returns `None` if no valid URIs were produced.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub fn stage_for_uri_list(
    existing: &[PathBuf],
    promises: &[PromisedFile],
) -> Option<Arc<[u8]>> {
    let mut all_paths = existing.to_vec();
    if !promises.is_empty() && let Ok(dir) = create_staging_dir() {
        let staged = stage_promises_in(&dir, promises);
        if staged.is_empty() {
            std::fs::remove_dir_all(&dir).ok();
        } else {
            all_paths.extend(staged);
        }
    }
    if all_paths.is_empty() {
        return None;
    }
    let encoded = crate::clipboard::uri_list::encode(&all_paths);
    (!encoded.is_empty()).then(|| Arc::from(encoded))
}