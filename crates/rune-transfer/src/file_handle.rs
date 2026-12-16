//! Platform-neutral file handles returned by file-picker and drag-and-drop APIs
//! (`Tx::pick_file`, `Tx::pick_files`, `Tx::pick_save_file`, and `El::on_drop_file_handles`).

#![forbid(unsafe_code)]

use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
#[cfg(target_arch = "wasm32")]
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};

/// Backend for a platform- or host-supplied [`FileHandle`] that has no local filesystem path
/// (for example an Android `content://` document opened through a detached file descriptor or
/// an iOS security-scoped bookmark).
pub trait FileHandleProvider: Send + Sync {
    /// Opens a fresh stream positioned at the start of the file.
    fn reader(&self) -> io::Result<Box<dyn Read + Send>>;

    /// Opens a fresh stream that replaces the file's contents (truncating write, `"wt"`).
    /// Read-only providers inherit the default `Unsupported` error.
    fn writer(&self) -> io::Result<Box<dyn Write + Send>> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "this file handle is read-only"))
    }

    /// The file's MIME type when known (for example `"image/png"`), or `None` when unknown.
    fn mime(&self) -> Option<&str> {
        None
    }

    /// The file's size in bytes when known without reading, or `None` when unknown.
    fn size(&self) -> Option<u64> {
        None
    }

    /// Reads up to `len` bytes starting at byte `offset` from the start of the file.
    ///
    /// Returns fewer than `len` bytes (or an empty `Vec`) when `offset` reaches or passes EOF,
    /// and an empty `Vec` when `len == 0`.
    ///
    /// The default implementation opens [`reader`](Self::reader), discards up to `offset` bytes
    /// into [`io::sink`], and reads at most `len` bytes. Providers backed by seekable files or
    /// random-access handles should override this to seek directly without reading skipped bytes.
    fn read_range(&self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        read_stream_range(self.reader()?, offset, len)
    }
}

/// A platform-neutral handle to a file chosen through `Tx::pick_file`,
/// `Tx::pick_files`, `Tx::pick_save_file`,
/// or `FileDialogs::pick_file` /
/// `FileDialogs::pick_files` /
/// `FileDialogs::pick_save_file`.
///
/// Desktop hosts and headless path fixtures return path-backed handles whose [`path`](Self::path)
/// is `Some`. Document providers (Android Storage Access Framework `content://` URIs) and web
/// pickers (`<input type="file">`, File System Access handles) return handles whose
/// [`path`](Self::path) is `None` without copying into app cache.
///
/// Handles are cheaply [`Clone`]able, [`Send`] + [`Sync`], and scoped to the current session/task
/// (not persisted across launches). Run blocking I/O ([`reader`](Self::reader),
/// [`writer`](Self::writer), [`read_bytes`](Self::read_bytes),
/// [`read_range_bytes`](Self::read_range_bytes), [`write_bytes`](Self::write_bytes))
/// on a worker thread (`Latest` or `task::spawn`), never
/// on the UI thread. Async [`read`](Self::read), [`read_range`](Self::read_range), and
/// [`write`](Self::write) work on every target, including browsers without JSPI.
#[derive(Clone)]
pub struct FileHandle(Arc<Inner>);

struct Inner {
    name: String,
    mime: Option<String>,
    size: Option<u64>,
    backend: Backend,
}

#[cfg(target_arch = "wasm32")]
struct WebPickedFile(u32);

#[cfg(target_arch = "wasm32")]
impl Drop for WebPickedFile {
    fn drop(&mut self) {
        if let Some(ops) = web_ops() {
            (ops.release_picked_file)(self.0);
        }
    }
}

#[derive(Clone)]
enum Backend {
    Path(PathBuf),
    Memory(Arc<Mutex<Vec<u8>>>),
    Provider(Arc<dyn FileHandleProvider>),
    #[cfg(target_arch = "wasm32")]
    Web(Arc<WebPickedFile>),
}

impl FileHandle {
    /// Creates a path-backed handle for a local filesystem path.
    ///
    /// `name()` returns the path's final component (lossy UTF-8), falling back to the path's
    /// display string when it has no file name component.
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        Self(Arc::new(Inner { name, mime: None, size: None, backend: Backend::Path(path) }))
    }

    /// Creates an in-memory handle with no filesystem path, for tests and headless fixtures.
    /// Clones share the same underlying buffer, so writing through one clone is visible to reads
    /// from another.
    pub fn from_bytes(name: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        Self(Arc::new(Inner {
            name: name.into(),
            mime: None,
            size: None,
            backend: Backend::Memory(Arc::new(Mutex::new(bytes.into()))),
        }))
    }

    /// Creates a handle backed by a custom [`FileHandleProvider`] (for example an Android
    /// `content://` document opened through a detached file descriptor).
    pub fn from_provider(name: impl Into<String>, provider: impl FileHandleProvider + 'static) -> Self {
        Self(Arc::new(Inner {
            name: name.into(),
            mime: None,
            size: None,
            backend: Backend::Provider(Arc::new(provider)),
        }))
    }

    /// Wraps a browser-picked file slot; caller must invoke [`register_web_ops`] first (debug-asserted).
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)]
    pub fn from_web(id: u32, name: String, mime: Option<String>, size: Option<u64>) -> Self {
        debug_assert!(WEB_OPS.get().is_some(), "FileHandleWebOps must be registered before FileHandle::from_web");
        let mime = mime.filter(|m| !m.is_empty());
        Self(Arc::new(Inner {
            name,
            mime,
            size,
            backend: Backend::Web(Arc::new(WebPickedFile(id))),
        }))
    }

    /// Returns a handle sharing the same backing file with its MIME type set to `mime`
    /// (or cleared to `None` when `mime` is empty).
    pub fn with_mime(self, mime: impl Into<String>) -> Self {
        let mime = mime.into();
        let mime = (!mime.is_empty()).then_some(mime);
        Self(Arc::new(Inner {
            name: self.0.name.clone(),
            mime,
            size: self.0.size,
            backend: self.0.backend.clone(),
        }))
    }

    /// The file's display name (for example `"export.csv"`), without any directory prefix when
    /// known.
    pub fn name(&self) -> &str {
        &self.0.name
    }

    /// The file's extension from [`name`](Self::name) (without a leading `.`), or `None` when
    /// the name has no extension.
    pub fn extension(&self) -> Option<&str> {
        Path::new(&self.0.name).extension().and_then(|e| e.to_str())
    }

    /// The file's MIME type when known (for example `"image/png"`), or `None` when unknown.
    ///
    /// On web, populated from the browser `File.type` when non-empty. Custom providers report
    /// [`FileHandleProvider::mime`]. Path-backed and in-memory handles return `None` unless
    /// annotated with [`with_mime`](Self::with_mime).
    pub fn mime(&self) -> Option<&str> {
        self.0.mime.as_deref().filter(|m| !m.is_empty()).or_else(|| match &self.0.backend {
            Backend::Provider(provider) => provider.mime().filter(|m| !m.is_empty()),
            _ => None,
        })
    }

    /// The file's size in bytes when known, or `None` when unavailable.
    ///
    /// Browser handles return `File.size`, in-memory handles return the current buffer length,
    /// custom providers return [`FileHandleProvider::size`], and desktop path-backed handles
    /// query filesystem metadata.
    pub fn size(&self) -> Option<u64> {
        if let Some(size) = self.0.size {
            return Some(size);
        }
        match &self.0.backend {
            Backend::Memory(buf) => Some(buf.lock().unwrap_or_else(|e| e.into_inner()).len() as u64),
            Backend::Provider(provider) => provider.size(),
            Backend::Path(path) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    std::fs::metadata(path).ok().map(|m| m.len())
                }
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = path;
                    None
                }
            }
            #[cfg(target_arch = "wasm32")]
            Backend::Web(_) => None,
        }
    }

    /// The local filesystem path when this handle is path-backed (desktop hosts, headless path
    /// fixtures), or `None` for document-provider, browser, and in-memory handles.
    pub fn path(&self) -> Option<&Path> {
        match &self.0.backend {
            Backend::Path(path) => Some(path.as_path()),
            Backend::Memory(_) | Backend::Provider(_) => None,
            #[cfg(target_arch = "wasm32")]
            Backend::Web(_) => None,
        }
    }

    /// On web (`wasm32`), returns the underlying browser `File` or `FileSystemFileHandle`
    /// without copying it into Wasm memory, if this handle was created by the web file picker or
    /// canvas file drop.
    #[cfg(target_arch = "wasm32")]
    pub fn js_file(&self) -> Option<wasm_bindgen::JsValue> {
        match &self.0.backend {
            Backend::Web(web) => web_ops().map(|ops| (ops.picked_file)(web.0)).filter(|v| !v.is_undefined()),
            _ => None,
        }
    }

    /// Opens a fresh blocking stream for reading from byte 0. Run on a worker thread
    /// (`Latest` or `task::spawn`), never on the UI thread.
    ///
    /// On `wasm32`, browser-picked handles require JSPI task work (`rune_core::task::can_wait`)
    /// for blocking I/O; use async [`read`](Self::read) on non-JSPI browsers.
    pub fn reader(&self) -> io::Result<Box<dyn Read + Send>> {
        match &self.0.backend {
            Backend::Path(path) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    Ok(Box::new(std::fs::File::open(path)?))
                }
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = path;
                    Err(io::Error::new(io::ErrorKind::Unsupported, "local filesystem paths are unsupported on web"))
                }
            }
            Backend::Memory(buf) => {
                let bytes = buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
                Ok(Box::new(io::Cursor::new(bytes)))
            }
            Backend::Provider(provider) => provider.reader(),
            #[cfg(target_arch = "wasm32")]
            Backend::Web(web) => Ok(Box::new(io::Cursor::new(web_read_blocking(web.0)?))),
        }
    }

    /// Opens a fresh blocking stream that replaces the file's contents (truncating write,
    /// matching `std::fs::File::create`, Android `"wt"`, and
    /// `FileSystemFileHandle.createWritable()`). Run on a worker thread, never on the UI thread.
    ///
    /// On `wasm32`, browser save handles require JSPI task work for blocking writes; use async
    /// [`write`](Self::write) on non-JSPI browsers.
    pub fn writer(&self) -> io::Result<Box<dyn Write + Send>> {
        match &self.0.backend {
            Backend::Path(path) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    Ok(Box::new(std::fs::File::create(path)?))
                }
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = path;
                    Err(io::Error::new(io::ErrorKind::Unsupported, "local filesystem paths are unsupported on web"))
                }
            }
            Backend::Memory(buf) => {
                buf.lock().unwrap_or_else(|e| e.into_inner()).clear();
                Ok(Box::new(MemoryWriter(Arc::clone(buf))))
            }
            Backend::Provider(provider) => provider.writer(),
            #[cfg(target_arch = "wasm32")]
            Backend::Web(web) => {
                if !rune_core::task::can_wait() {
                    return Err(web_non_jspi_error());
                }
                Ok(Box::new(WebWriter { id: web.0, buf: Vec::new(), dirty: true }))
            }
        }
    }

    /// Reads the entire file into memory, blocking the calling worker thread.
    ///
    /// On `wasm32`, browser-picked handles require JSPI task work; use async [`read`](Self::read)
    /// when JSPI is unavailable.
    pub fn read_bytes(&self) -> io::Result<Vec<u8>> {
        match &self.0.backend {
            Backend::Path(path) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    std::fs::read(path)
                }
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = path;
                    Err(io::Error::new(io::ErrorKind::Unsupported, "local filesystem paths are unsupported on web"))
                }
            }
            Backend::Memory(buf) => Ok(buf.lock().unwrap_or_else(|e| e.into_inner()).clone()),
            Backend::Provider(provider) => {
                let mut r = provider.reader()?;
                let mut out = Vec::new();
                r.read_to_end(&mut out)?;
                Ok(out)
            }
            #[cfg(target_arch = "wasm32")]
            Backend::Web(web) => web_read_blocking(web.0),
        }
    }

    /// Reads up to `len` bytes starting at byte `offset`, blocking the calling worker thread.
    ///
    /// Returns fewer than `len` bytes (or an empty `Vec`) when `offset` reaches or passes EOF,
    /// and an empty `Vec` when `len == 0`. On `wasm32`, slices only the requested byte range via
    /// `Blob.slice` instead of loading the entire file into memory; browser-picked handles require
    /// JSPI task work for blocking I/O (use async [`read_range`](Self::read_range) when JSPI is
    /// unavailable), and `offset + len` must fit within JavaScript's safe integer range
    /// (`<= 2^53 - 1`).
    pub fn read_range_bytes(&self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        match &self.0.backend {
            #[cfg(not(target_arch = "wasm32"))]
            Backend::Path(path) => {
                let mut file = std::fs::File::open(path)?;
                read_file_range(&mut file, offset, len)
            }
            #[cfg(target_arch = "wasm32")]
            Backend::Path(_) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "local filesystem paths are unsupported on web",
            )),
            Backend::Memory(buf) => {
                let guard = buf.lock().unwrap_or_else(|e| e.into_inner());
                Ok(read_slice_range(&guard, offset, len))
            }
            Backend::Provider(provider) => provider.read_range(offset, len),
            #[cfg(target_arch = "wasm32")]
            Backend::Web(web) => web_read_range_blocking(web.0, offset, len),
        }
    }

    /// Replaces the file's entire contents with `bytes`, blocking the calling worker thread.
    ///
    /// On `wasm32`, browser save handles require JSPI task work; use async [`write`](Self::write)
    /// when JSPI is unavailable.
    pub fn write_bytes(&self, bytes: &[u8]) -> io::Result<()> {
        match &self.0.backend {
            Backend::Path(path) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    std::fs::write(path, bytes)
                }
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = (path, bytes);
                    Err(io::Error::new(io::ErrorKind::Unsupported, "local filesystem paths are unsupported on web"))
                }
            }
            Backend::Memory(buf) => {
                let mut guard = buf.lock().unwrap_or_else(|e| e.into_inner());
                guard.clear();
                guard.extend_from_slice(bytes);
                Ok(())
            }
            Backend::Provider(provider) => {
                let mut w = provider.writer()?;
                w.write_all(bytes)?;
                w.flush()
            }
            #[cfg(target_arch = "wasm32")]
            Backend::Web(web) => web_write_blocking(web.0, bytes),
        }
    }

    /// Asynchronously reads the entire file into memory.
    ///
    /// On native targets this runs on Rune's background task pool so it does not block the caller's
    /// thread or UI event loop. On `wasm32` it awaits the browser `File` / `FileSystemFileHandle`
    /// directly and works both with and without JSPI. For large files (especially on web, where
    /// whole-file reads copy the entire file into Wasm memory), prefer
    /// [`read_range`](Self::read_range) to stream in fixed-size chunks.
    pub async fn read(&self) -> io::Result<Vec<u8>> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let handle = self.clone();
            spawn_io(move || handle.read_bytes()).await
        }
        #[cfg(target_arch = "wasm32")]
        {
            match &self.0.backend {
                Backend::Web(web) => web_read_async(web.0).await,
                _ => self.read_bytes(),
            }
        }
    }

    /// Asynchronously reads up to `len` bytes starting at byte `offset` without loading the entire
    /// file into memory.
    ///
    /// Returns fewer than `len` bytes (or an empty `Vec`) when `offset` reaches or passes EOF,
    /// and an empty `Vec` when `len == 0`. Call in a loop advancing
    /// `offset = offset.saturating_add(chunk.len() as u64)` until an empty `Vec` is returned to
    /// stream large files in fixed-size chunks with peak memory proportional to one chunk.
    ///
    /// On native targets this runs on Rune's background task pool so it does not block the caller's
    /// thread or UI event loop. On `wasm32` it slices only the requested byte window via
    /// `Blob.slice(offset, offset + len)` and awaits `arrayBuffer()` on that slice alone, working
    /// both with and without JSPI (`offset + len` must fit within `2^53 - 1`).
    pub async fn read_range(&self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let handle = self.clone();
            spawn_io(move || handle.read_range_bytes(offset, len)).await
        }
        #[cfg(target_arch = "wasm32")]
        {
            match &self.0.backend {
                Backend::Web(web) => web_read_range_async(web.0, offset, len).await,
                _ => self.read_range_bytes(offset, len),
            }
        }
    }

    /// Asynchronously replaces the file's entire contents with `bytes`.
    ///
    /// On native targets this runs on Rune's background task pool. On `wasm32` it writes to a
    /// `FileSystemFileHandle` when available or triggers a browser download of `bytes` with
    /// [`name`](Self::name), working both with and without JSPI.
    pub async fn write(&self, bytes: &[u8]) -> io::Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let handle = self.clone();
            let owned = bytes.to_vec();
            spawn_io(move || handle.write_bytes(&owned)).await
        }
        #[cfg(target_arch = "wasm32")]
        {
            match &self.0.backend {
                Backend::Web(web) => web_write_async(web.0, bytes).await,
                _ => self.write_bytes(bytes),
            }
        }
    }
}

impl fmt::Debug for FileHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = f.debug_struct("FileHandle");
        s.field("name", &self.0.name);
        if let Some(mime) = self.mime() {
            s.field("mime", &mime);
        }
        if let Some(size) = self.0.size {
            s.field("size", &size);
        }
        if let Some(path) = self.path() {
            s.field("path", &path);
        }
        s.finish()
    }
}

const _: fn() = || {
    fn assert_send_sync_clone<T: Send + Sync + Clone>() {}
    assert_send_sync_clone::<FileHandle>();
};

fn read_slice_range(bytes: &[u8], offset: u64, len: usize) -> Vec<u8> {
    if len == 0 {
        return Vec::new();
    }
    let Ok(start) = usize::try_from(offset) else {
        return Vec::new();
    };
    if start >= bytes.len() {
        return Vec::new();
    }
    let end = start.saturating_add(len).min(bytes.len());
    bytes[start..end].to_vec()
}

fn read_stream_range(mut reader: impl Read, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    if len == 0 {
        return Ok(Vec::new());
    }
    if offset > 0 {
        let skipped = io::copy(&mut reader.by_ref().take(offset), &mut io::sink())?;
        if skipped < offset {
            return Ok(Vec::new());
        }
    }
    let mut out = Vec::new();
    reader.take(len as u64).read_to_end(&mut out)?;
    Ok(out)
}

#[cfg(not(target_arch = "wasm32"))]
const MAX_RANGE_PREALLOC: usize = 16 * 1024 * 1024;

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn read_file_range(
    file: &mut std::fs::File,
    offset: u64,
    len: usize,
) -> io::Result<Vec<u8>> {
    use std::io::Seek;

    if len == 0 || offset >= i64::MAX as u64 {
        return Ok(Vec::new());
    }
    let cap = match file.metadata().ok().filter(|m| m.is_file()).map(|m| m.len()) {
        // Pseudo-files like Linux `/proc/self/status` report `is_file() == true` and
        // `st_size == 0` even when readable content exists, so treat `0` as unknown length
        // and let `seek` + `read` determine EOF.
        Some(0) | None => 0,
        Some(file_len) if offset >= file_len => return Ok(Vec::new()),
        Some(file_len) => {
            let remaining = file_len - offset;
            usize::try_from(remaining.min(len as u64))
                .unwrap_or(len)
                .min(MAX_RANGE_PREALLOC)
        }
    };
    if offset > 0 {
        match file.seek(io::SeekFrom::Start(offset)) {
            Ok(_) => {}
            Err(err)
                if matches!(err.kind(), io::ErrorKind::NotSeekable | io::ErrorKind::Unsupported) =>
            {
                return read_stream_range(file, offset, len);
            }
            Err(err) => return Err(err),
        }
    }
    let mut out = Vec::with_capacity(cap);
    file.take(len as u64).read_to_end(&mut out)?;
    Ok(out)
}

#[doc(hidden)]
pub const MAX_JS_SAFE_INT: u64 = (1u64 << 53) - 1;

#[doc(hidden)]
pub fn web_slice_bounds(offset: u64, len: usize) -> io::Result<(f64, f64)> {
    if offset > MAX_JS_SAFE_INT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "byte range offset exceeds JavaScript safe integer limit (2^53 - 1)",
        ));
    }
    if len > isize::MAX as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "byte range length exceeds maximum allocation size (isize::MAX)",
        ));
    }
    let end = offset.saturating_add(len as u64);
    if end > MAX_JS_SAFE_INT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "byte range end exceeds JavaScript safe integer limit (2^53 - 1)",
        ));
    }
    Ok((offset as f64, end as f64))
}

struct MemoryWriter(Arc<Mutex<Vec<u8>>>);

impl Write for MemoryWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_io<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> Oneshot<io::Result<T>> {
    use std::task::Waker;
    #[allow(clippy::type_complexity)]
    let state: Arc<Mutex<(Option<io::Result<T>>, Option<Waker>)>> = Arc::new(Mutex::new((None, None)));
    let writer = Arc::clone(&state);
    if let Err(err) = rune_core::task::spawn("rune-file-handle", move || {
        let res = work();
        let waker = {
            let mut guard = writer.lock().unwrap_or_else(|e| e.into_inner());
            guard.0 = Some(res);
            guard.1.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }) {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        guard.0 = Some(Err(err));
    }
    Oneshot(state)
}

#[cfg(not(target_arch = "wasm32"))]
struct Oneshot<T>(Arc<Mutex<(Option<T>, Option<std::task::Waker>)>>);

#[cfg(not(target_arch = "wasm32"))]
impl<T> std::future::Future for Oneshot<T> {
    type Output = T;

    fn poll(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Self::Output> {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(val) = guard.0.take() {
            std::task::Poll::Ready(val)
        } else {
            guard.1 = Some(cx.waker().clone());
            std::task::Poll::Pending
        }
    }
}

#[cfg(target_arch = "wasm32")]
#[cold]
#[inline(never)]
fn web_non_jspi_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "blocking file handle I/O on web requires JSPI task work; use async FileHandle::read/read_range/write instead",
    )
}

#[cfg(target_arch = "wasm32")]
#[cold]
#[inline(never)]
fn js_error_io(err: wasm_bindgen::JsValue) -> io::Error {
    let msg = err
        .as_string()
        .or_else(|| {
            js_sys::Reflect::get(&err, &"message".into())
                .ok()
                .and_then(|v| v.as_string())
        })
        .unwrap_or_else(|| format!("{err:?}"));
    io::Error::other(msg)
}

#[cfg(target_arch = "wasm32")]
fn bytes_from_js(val: wasm_bindgen::JsValue) -> io::Result<Vec<u8>> {
    use wasm_bindgen::JsCast;
    val.dyn_into::<js_sys::Uint8Array>()
        .map(|arr| arr.to_vec())
        .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "browser file handle is no longer available"))
}

#[cfg(target_arch = "wasm32")]
fn web_read_blocking(id: u32) -> io::Result<Vec<u8>> {
    if !rune_core::task::can_wait() {
        return Err(web_non_jspi_error());
    }
    let promise = (web_ops_or_err()?.read_picked_file)(id);
    match rune_core::task::wait(&promise) {
        Some(Ok(val)) => bytes_from_js(val),
        Some(Err(err)) => Err(js_error_io(err)),
        None => Err(web_non_jspi_error()),
    }
}

#[cfg(target_arch = "wasm32")]
fn web_read_range_blocking(id: u32, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    if !rune_core::task::can_wait() {
        return Err(web_non_jspi_error());
    }
    let (start, end) = web_slice_bounds(offset, len)?;
    let promise = (web_ops_or_err()?.read_picked_file_range)(id, start, end);
    match rune_core::task::wait(&promise) {
        Some(Ok(val)) => bytes_from_js(val),
        Some(Err(err)) => Err(js_error_io(err)),
        None => Err(web_non_jspi_error()),
    }
}

#[cfg(target_arch = "wasm32")]
fn web_write_blocking(id: u32, bytes: &[u8]) -> io::Result<()> {
    if !rune_core::task::can_wait() {
        return Err(web_non_jspi_error());
    }
    let arr = js_sys::Uint8Array::from(bytes);
    let promise = (web_ops_or_err()?.write_picked_file)(id, &arr);
    match rune_core::task::wait(&promise) {
        Some(Ok(_)) => Ok(()),
        Some(Err(err)) => Err(js_error_io(err)),
        None => Err(web_non_jspi_error()),
    }
}

#[cfg(target_arch = "wasm32")]
async fn web_read_async(id: u32) -> io::Result<Vec<u8>> {
    let promise = (web_ops_or_err()?.read_picked_file)(id);
    let val = rune_core::web_promise::JsFuture::from(promise).await.map_err(js_error_io)?;
    bytes_from_js(val)
}

#[cfg(target_arch = "wasm32")]
async fn web_read_range_async(id: u32, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    let (start, end) = web_slice_bounds(offset, len)?;
    let promise = (web_ops_or_err()?.read_picked_file_range)(id, start, end);
    let val = rune_core::web_promise::JsFuture::from(promise).await.map_err(js_error_io)?;
    bytes_from_js(val)
}

#[cfg(target_arch = "wasm32")]
async fn web_write_async(id: u32, bytes: &[u8]) -> io::Result<()> {
    let arr = js_sys::Uint8Array::from(bytes);
    let promise = (web_ops_or_err()?.write_picked_file)(id, &arr);
    rune_core::web_promise::JsFuture::from(promise).await.map_err(js_error_io)?;
    Ok(())
}

#[cfg(target_arch = "wasm32")]
struct WebWriter {
    id: u32,
    buf: Vec<u8>,
    dirty: bool,
}

#[cfg(target_arch = "wasm32")]
impl Write for WebWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(buf);
        self.dirty = true;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.dirty {
            web_write_blocking(self.id, &self.buf)?;
            self.dirty = false;
        }
        Ok(())
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for WebWriter {
    fn drop(&mut self) {
        if self.dirty {
            web_write_blocking(self.id, &self.buf).ok();
            self.dirty = false;
        }
    }
}

/// Host-provided JavaScript bridge operations for [`FileHandle`] on `wasm32`.
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct FileHandleWebOps {
    pub picked_file: fn(u32) -> wasm_bindgen::JsValue,
    pub release_picked_file: fn(u32),
    pub read_picked_file: fn(u32) -> js_sys::Promise,
    pub read_picked_file_range: fn(u32, f64, f64) -> js_sys::Promise,
    pub write_picked_file: fn(u32, &js_sys::Uint8Array) -> js_sys::Promise,
}

#[cfg(target_arch = "wasm32")]
static WEB_OPS: OnceLock<FileHandleWebOps> = OnceLock::new();

/// Registers the browser bridge operations used by [`FileHandle`] on `wasm32`.
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub fn register_web_ops(ops: FileHandleWebOps) { WEB_OPS.set(ops).ok(); }

#[cfg(target_arch = "wasm32")]
#[inline]
fn web_ops() -> Option<&'static FileHandleWebOps> { WEB_OPS.get() }

#[cfg(target_arch = "wasm32")]
fn web_ops_or_err() -> io::Result<&'static FileHandleWebOps> {
    web_ops().ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "browser file handle bridge not registered"))
}
