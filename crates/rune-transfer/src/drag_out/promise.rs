#![forbid(unsafe_code)]

//! Lazy promised files carried by [`super::DragItem`]: filenames are sanitized immediately, while
//! writer closures execute at most once after the user actually drops onto a target.

mod name;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

pub use self::name::{sanitize_promise_name, unique_sanitized_names};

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
    /// MIME type hint marking a promised entry as a folder (`"inode/directory"`).
    ///
    /// Pass this to [`PromisedFile::mime`] when the writer closure creates a directory at the
    /// destination path so macOS advertises `public.folder` on `NSFilePromiseProvider` instead of
    /// a `public.data`-conforming dynamic UTI.
    ///
    /// ```
    /// # use rune_transfer::PromisedFile;
    /// let folder = PromisedFile::new("photos", |dest| std::fs::create_dir(dest))
    ///     .mime(PromisedFile::FOLDER_MIME);
    /// assert_eq!(folder.mime_type(), Some(PromisedFile::FOLDER_MIME));
    /// ```
    pub const FOLDER_MIME: &str = "inode/directory";

    /// Promises a file named `name` (sanitized to a safe leaf filename) whose contents are written
    /// to the destination path supplied to `write` when the user drops the drag.
    #[inline]
    pub fn new(
        name: impl AsRef<str>,
        write: impl FnOnce(&Path) -> io::Result<()> + Send + 'static,
    ) -> Self {
        Self::new_owned(name.as_ref(), Box::new(write))
    }

    fn new_owned(name: &str, write: WriteFn) -> Self {
        Self {
            name: sanitize_promise_name(name),
            mime: None,
            size_hint: None,
            inner: Arc::new(PromiseInner {
                slot: Mutex::new(PromiseSlot::Ready {
                    write,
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
    /// from the previously written file or directory rather than re-invoking the writer.
    #[cfg_attr(not(any(test, target_os = "macos", target_os = "ios", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub fn fulfill_to(&self, dest: &Path) -> io::Result<()> {
        let normalized_dest: PathBuf = dest.components().collect();
        if std::fs::symlink_metadata(&normalized_dest).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "destination is a symlink",
            ));
        }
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
                        copy_fulfilled(&prev, dest)?;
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

/// Copies an already-fulfilled regular file or directory from `src` into `dest`, rejecting
/// symlinked or non-regular sources, symlinked destination roots or children, and overlapping
/// directory copies.
#[cfg_attr(not(any(test, target_os = "macos", target_os = "ios", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
fn copy_fulfilled(src: &Path, dest: &Path) -> io::Result<()> {
    let src: PathBuf = src.components().collect();
    let dest: PathBuf = dest.components().collect();
    let meta = std::fs::symlink_metadata(&src)?;
    if meta.file_type().is_symlink() || (!meta.is_file() && !meta.is_dir()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to copy non-regular or symlinked promised source",
        ));
    }
    if meta.is_dir() {
        copy_dir_no_symlinks(&src, &dest)
    } else {
        copy_file_no_symlinks(&src, &dest)
    }
}

/// Maximum directory nesting depth permitted when copying a promised directory tree.
#[cfg_attr(not(any(test, target_os = "macos", target_os = "ios", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
const MAX_COPY_DIR_DEPTH: usize = 64;

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

#[cfg(windows)]
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg_attr(not(any(test, target_os = "macos", target_os = "ios", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
fn is_regular_non_link(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() || !meta.is_file() {
        return false;
    }
    #[cfg(windows)]
    if is_reparse_point(meta) {
        return false;
    }
    true
}

/// Copies a regular file from `src` to `dest` without following symlinks, refusing to read or
/// overwrite a symlink, reparse point, or non-regular entry.
#[cfg_attr(not(any(test, target_os = "macos", target_os = "ios", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
fn copy_file_no_symlinks(src: &Path, dest: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(dest) {
        Ok(meta) if !is_regular_non_link(&meta) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to overwrite symlink or non-regular destination",
            ));
        }
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    let mut src_opts = std::fs::OpenOptions::new();
    src_opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        src_opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        src_opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut src_file = src_opts.open(src).map_err(map_nofollow_err)?;
    let src_meta = src_file.metadata()?;
    if !is_regular_non_link(&src_meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to copy symlink or non-regular source",
        ));
    }

    let mut dest_opts = std::fs::OpenOptions::new();
    dest_opts.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        dest_opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        dest_opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut dest_file = dest_opts.open(dest).map_err(map_nofollow_err)?;
    let dest_meta = dest_file.metadata()?;
    if !is_regular_non_link(&dest_meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to overwrite symlink or non-regular destination",
        ));
    }
    dest_file.set_len(0)?;
    io::copy(&mut src_file, &mut dest_file)?;
    dest_file.set_permissions(src_meta.permissions()).ok();
    Ok(())
}

#[cfg_attr(not(any(test, target_os = "macos", target_os = "ios", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
fn map_nofollow_err(err: io::Error) -> io::Error {
    #[cfg(unix)]
    if err.raw_os_error() == Some(libc::ELOOP) {
        return io::Error::new(io::ErrorKind::InvalidInput, "refusing to follow symlink");
    }
    err
}

/// Recursively copies a directory tree from `src` into `dest`, rejecting symlinks and other
/// non-regular entries on both sides as well as destinations inside `src`.
#[cfg_attr(not(any(test, target_os = "macos", target_os = "ios", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
fn copy_dir_no_symlinks(src: &Path, dest: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(dest) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to copy promised directory into symlink",
            ));
        }
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let canon_src = std::fs::canonicalize(src)?;
    let canon_dest = resolve_with_existing_ancestor(dest)?;
    if canon_dest.starts_with(&canon_src) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "destination is inside source directory",
        ));
    }
    copy_dir_inner(src, dest)
}

#[cfg_attr(not(any(test, target_os = "macos", target_os = "ios", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
fn copy_dir_inner(src: &Path, dest: &Path) -> io::Result<()> {
    let mut stack = vec![(src.to_path_buf(), dest.to_path_buf(), 0usize)];
    while let Some((cur_src, cur_dest, depth)) = stack.pop() {
        ensure_dest_dir(&cur_dest)?;
        for entry in std::fs::read_dir(&cur_src)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "refusing to copy symlink inside promised directory",
                ));
            }
            let from = entry.path();
            let to = cur_dest.join(entry.file_name());
            if file_type.is_dir() {
                if depth >= MAX_COPY_DIR_DEPTH {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "promised directory exceeds maximum nesting depth",
                    ));
                }
                stack.push((from, to, depth + 1));
            } else if file_type.is_file() {
                copy_file_no_symlinks(&from, &to)?;
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "refusing to copy non-regular entry inside promised directory",
                ));
            }
        }
    }
    Ok(())
}

/// Creates `dest` with `fs::create_dir`, or accepts an existing non-symlink directory while
/// rejecting symlinks and non-directory entries.
#[cfg_attr(not(any(test, target_os = "macos", target_os = "ios", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
fn ensure_dest_dir(dest: &Path) -> io::Result<()> {
    match std::fs::create_dir(dest) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            let meta = std::fs::symlink_metadata(dest)?;
            if meta.file_type().is_symlink() {
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "refusing to copy promised directory into symlink",
                ))
            } else if meta.is_dir() {
                Ok(())
            } else {
                Err(err)
            }
        }
        Err(err) => Err(err),
    }
}

/// Canonicalizes `path` or its nearest existing ancestor joined with any trailing missing
/// components, rejecting dangling symlinks along the missing suffix.
#[cfg_attr(not(any(test, target_os = "macos", target_os = "ios", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
fn resolve_with_existing_ancestor(path: &Path) -> io::Result<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut existing = abs.as_path();
    let mut missing = Vec::new();
    let mut resolved = loop {
        match std::fs::canonicalize(existing) {
            Ok(canon) => break canon,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if std::fs::symlink_metadata(existing)
                    .is_ok_and(|meta| meta.file_type().is_symlink())
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "refusing to copy promised directory into symlink",
                    ));
                }
                let Some(name) = existing.file_name() else {
                    return Err(err);
                };
                missing.push(name);
                let Some(parent) = existing.parent() else {
                    return Err(err);
                };
                existing = parent;
            }
            Err(err) => return Err(err),
        }
    };
    for name in missing.into_iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

/// Returns collision-free leaf filenames matching `promises` order.
#[cfg_attr(not(any(test, target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub fn unique_promise_names(promises: &[PromisedFile]) -> Vec<String> {
    unique_sanitized_names(promises.iter().map(PromisedFile::name))
}

/// Verifies that `dir` is a real (non-symlink, non-reparse-point) directory and, on Unix, is owned
/// by the current effective UID with no group or other permissions (`0o700`-compatible).
#[cfg(not(target_arch = "wasm32"))]
fn verify_private_dir(dir: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "staging directory must be a non-symlink directory",
        ));
    }
    #[cfg(windows)]
    if is_reparse_point(&meta) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "staging directory must not be a reparse point",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if meta.uid() != super::effective_uid() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "staging directory is not owned by the current user",
            ));
        }
        if (meta.mode() & 0o077) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "staging directory must not be accessible to other users",
            ));
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn staging_root_path() -> PathBuf {
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    if let Some(runtime_dir) = rune_core::env::var_os("XDG_RUNTIME_DIR") {
        let runtime_path = PathBuf::from(runtime_dir);
        if runtime_path.is_absolute() && verify_private_dir(&runtime_path).is_ok() {
            return runtime_path.join(STAGING_ROOT_NAME);
        }
    }
    #[cfg(unix)]
    {
        std::env::temp_dir().join(format!("{STAGING_ROOT_NAME}-{}", super::effective_uid()))
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir().join(STAGING_ROOT_NAME)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn ensure_private_staging_root(root: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    match builder.create(root) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    verify_private_dir(root)
}

/// Creates a fresh private staging directory under a per-user staging root (`$XDG_RUNTIME_DIR` on
/// desktop Unix when private, otherwise `temp_dir()/rune-drag-promises-<uid>` on Unix or
/// `temp_dir()/rune-drag-promises` on Windows) for one drop, sweeping stale directories from
/// previous runs (best-effort) on first use.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, target_os = "ios", target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub fn create_staging_dir() -> io::Result<PathBuf> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static NEXT_SEQ: AtomicU64 = AtomicU64::new(0);
    static SWEPT: AtomicBool = AtomicBool::new(false);

    let root = staging_root_path();
    ensure_private_staging_root(&root)?;
    let now = rune_core::time::system_now();
    if !SWEPT.swap(true, Ordering::Relaxed) {
        sweep_stale_staging_dirs_in(&root, now, STALE_STAGING_AGE);
    }

    let stamp = now
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    for _ in 0..64 {
        let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("{}-{stamp}-{seq}", std::process::id()));
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique drag-promise staging directory",
    ))
}

/// Removes non-symlink subdirectories inside `root` whose modification time is older than
/// `now - max_age`, refusing to touch `root` unless it is a verified private non-symlink directory.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, target_os = "ios", target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub fn sweep_stale_staging_dirs_in(
    root: &Path,
    now: std::time::SystemTime,
    max_age: std::time::Duration,
) {
    if verify_private_dir(root).is_err() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else { continue };
        if file_type.is_symlink() || !file_type.is_dir() {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        #[cfg(windows)]
        if is_reparse_point(&meta) {
            continue;
        }
        let Ok(modified) = meta.modified() else { continue };
        let Ok(age) = now.duration_since(modified) else { continue };
        if age >= max_age {
            std::fs::remove_dir_all(path).ok();
        }
    }
}

/// Fulfills each promise in `promises` into collision-free sanitized paths inside `dir`, removing
/// any partial file or directory newly created by a failing writer while preserving pre-existing
/// entries. Returns the successfully written paths in order.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
pub fn stage_promises_in(dir: &Path, promises: &[PromisedFile]) -> Vec<PathBuf> {
    let names = unique_promise_names(promises);
    let mut written = Vec::with_capacity(promises.len());
    for (promise, name) in promises.iter().zip(names) {
        let dest = dir.join(name);
        let created_here = match std::fs::symlink_metadata(&dest) {
            Ok(m) if m.file_type().is_symlink() => continue,
            Ok(_) => false,
            Err(e) if e.kind() == io::ErrorKind::NotFound => true,
            Err(_) => continue,
        };
        match promise.fulfill_to(&dest) {
            Ok(()) => written.push(dest),
            Err(_) => {
                if created_here
                    && std::fs::remove_file(&dest).is_err()
                    && std::fs::symlink_metadata(&dest)
                        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
                {
                    std::fs::remove_dir_all(&dest).ok();
                }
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