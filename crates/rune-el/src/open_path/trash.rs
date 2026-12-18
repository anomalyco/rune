//! Move local files and folders to the OS Trash or Recycle Bin via [`crate::Tx::trash_paths`].

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune_core::Waker;

use super::{SUPPORTED_PLATFORM, has_embedded_nul};

/// A single path that failed to move to the OS Trash or Recycle Bin inside a batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashFailure {
    /// The path that could not be moved to the Trash or Recycle Bin.
    pub path: PathBuf,
    /// Human-readable reason reported by the OS or backend.
    pub reason: String,
}

/// Why a trash request was refused or one or more paths could not be moved to the OS Trash or
/// Recycle Bin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrashError {
    /// Nothing to trash: the path list was empty, or an entry was empty.
    Empty,
    /// Not a valid path (for example, contains an embedded NUL byte, or names a filesystem root,
    /// `.`, or `..`).
    Invalid,
    /// Moving local paths to the Trash or Recycle Bin is not supported on this platform.
    Unsupported,
    /// The request could not be completed as a whole (for example, worker startup failed,
    /// offscreen rendering suppressed the call, or a test injected a failure).
    Failed(String),
    /// One or more paths in a batch failed to move to the Trash or Recycle Bin; every other path
    /// in the batch was still attempted, and Rune never falls back to permanent deletion.
    Batch {
        /// Paths from the batch that were moved to the Trash or Recycle Bin.
        succeeded: Vec<PathBuf>,
        /// Paths from the batch that failed, each paired with its error reason.
        failed: Vec<TrashFailure>,
    },
}

impl std::fmt::Display for TrashError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("empty path"),
            Self::Invalid => f.write_str("not a valid path"),
            Self::Unsupported => f.write_str(
                "moving paths to the Trash or Recycle Bin is not supported on this platform",
            ),
            Self::Failed(why) => write!(f, "couldn't move path to the Trash or Recycle Bin: {why}"),
            Self::Batch { succeeded, failed } => match failed.as_slice() {
                [] => f.write_str("couldn't move paths to the Trash or Recycle Bin"),
                [only] if succeeded.is_empty() => write!(
                    f,
                    "couldn't move {} to the Trash or Recycle Bin: {}",
                    only.path.display(),
                    only.reason
                ),
                [first, ..] => write!(
                    f,
                    "couldn't move {} of {} paths to the Trash or Recycle Bin (first: {}: {})",
                    failed.len(),
                    succeeded.len() + failed.len(),
                    first.path.display(),
                    first.reason
                ),
            },
        }
    }
}
impl std::error::Error for TrashError {}

/// A validated trash request queued by [`crate::Tx::trash_paths`], captured in headless runs and
/// tests via [`crate::Runtime::take_trash_requests`] and settled with
/// [`crate::Runtime::complete_trash`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashRequest {
    /// Monotonic identifier passed back to [`crate::Runtime::complete_trash`].
    pub id: u64,
    /// Non-empty list of validated paths to move to the Trash or Recycle Bin.
    pub paths: Vec<PathBuf>,
}

/// Callback delivered on a later frame with the outcome of [`crate::Tx::trash_paths`].
#[doc(hidden)]
pub type TrashDoneFn =
    Box<dyn FnOnce(crate::states::States<'_>, Result<(), TrashError>, &mut crate::Tx)>;

/// Single-take wrapper around [`TrashDoneFn`] so [`crate::Tx`] remains `Clone`.
#[derive(Clone)]
#[doc(hidden)]
pub struct TrashDone(Rc<Cell<Option<TrashDoneFn>>>);

impl TrashDone {
    #[doc(hidden)]
    pub fn take(&self) -> Option<TrashDoneFn> {
        self.0.take()
    }
}

impl std::fmt::Debug for TrashDone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TrashDone")
    }
}

impl PartialEq for TrashDone {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for TrashDone {}

/// A validated [`crate::Tx::trash_paths`] request queued inside `TxCold`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct TrashCall {
    pub paths: Vec<PathBuf>,
    pub done: TrashDone,
}

struct TrashReplyInner {
    id: u64,
    answered: Arc<Mutex<Vec<(u64, Result<(), TrashError>)>>>,
    wake: Waker,
    settled: AtomicBool,
}

impl TrashReplyInner {
    fn settle(&self, result: Result<(), TrashError>) {
        if self.settled.swap(true, Ordering::AcqRel) {
            return;
        }
        self.answered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((self.id, result));
        (self.wake)();
    }
}

impl Drop for TrashReplyInner {
    fn drop(&mut self) {
        if !*self.settled.get_mut() {
            self.settle(Err(TrashError::Failed(
                "trash worker dropped request without replying".into(),
            )));
        }
    }
}

/// Thread-safe, exactly-once reply handle handed to off-thread native trash workers so finished
/// requests enqueue their outcome and wake the owning host event loop. Dropping the final clone
/// without calling [`Self::send`] or [`Self::disarm`] delivers [`TrashError::Failed`] once.
#[derive(Clone)]
#[doc(hidden)]
pub struct TrashReply(Arc<TrashReplyInner>);

impl TrashReply {
    #[doc(hidden)]
    pub fn send(&self, result: Result<(), TrashError>) {
        self.0.settle(result);
    }

    /// Marks this handle settled without enqueueing a result or waking the host (used for manual
    /// headless settlement and synchronous dispatch errors).
    #[doc(hidden)]
    pub fn disarm(&self) {
        self.0.settled.store(true, Ordering::Release);
    }
}

struct TrashQueueInner {
    next_id: u64,
    pending: Vec<TrashRequest>,
    callbacks: Vec<(u64, TrashDoneFn)>,
    answered: Arc<Mutex<Vec<(u64, Result<(), TrashError>)>>>,
    wake: Waker,
}

/// Per-runtime coordinator for pending headless trash requests and in-flight trash callbacks.
///
/// Allocates nothing until a handler calls [`crate::Tx::trash_paths`].
#[derive(Default)]
#[doc(hidden)]
pub struct TrashQueue {
    wake: Option<Waker>,
    inner: Option<Box<TrashQueueInner>>,
}

impl TrashQueue {
    #[doc(hidden)]
    pub fn connect(&mut self, wake: Waker) {
        if let Some(inner) = self.inner.as_deref_mut() {
            inner.wake = Arc::clone(&wake);
        }
        self.wake = Some(wake);
    }

    fn ensure_inner(&mut self) -> &mut TrashQueueInner {
        let wake = self
            .wake
            .as_ref()
            .cloned()
            .unwrap_or_else(|| Arc::new(|| {}));
        self.inner.get_or_insert_with(|| {
            Box::new(TrashQueueInner {
                next_id: 0,
                pending: Vec::new(),
                callbacks: Vec::new(),
                answered: Arc::new(Mutex::new(Vec::new())),
                wake,
            })
        })
    }

    #[doc(hidden)]
    pub fn alloc(&mut self, done: TrashDoneFn) -> (u64, TrashReply) {
        let inner = self.ensure_inner();
        inner.next_id = inner.next_id.wrapping_add(1).max(1);
        let id = inner.next_id;
        inner.callbacks.push((id, done));
        let reply = TrashReply(Arc::new(TrashReplyInner {
            id,
            answered: Arc::clone(&inner.answered),
            wake: Arc::clone(&inner.wake),
            settled: AtomicBool::new(false),
        }));
        (id, reply)
    }

    #[doc(hidden)]
    pub fn push_pending(&mut self, id: u64, paths: Vec<PathBuf>) {
        self.ensure_inner().pending.push(TrashRequest { id, paths });
    }

    #[doc(hidden)]
    pub fn take_requests(&mut self) -> Vec<TrashRequest> {
        self.inner
            .as_deref_mut()
            .map_or_else(Vec::new, |inner| std::mem::take(&mut inner.pending))
    }

    #[doc(hidden)]
    pub fn complete(&mut self, id: u64) -> Option<TrashDoneFn> {
        let inner = self.inner.as_deref_mut()?;
        if inner.pending.iter().any(|req| req.id == id) {
            return None;
        }
        let pos = inner.callbacks.iter().position(|(cb_id, _)| *cb_id == id)?;
        inner
            .answered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(answered_id, _)| *answered_id != id);
        Some(inner.callbacks.swap_remove(pos).1)
    }

    #[doc(hidden)]
    pub fn has_answers(&self) -> bool {
        let Some(inner) = self.inner.as_deref() else {
            return false;
        };
        !inner
            .answered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    #[doc(hidden)]
    pub fn take_answers(
        &mut self,
        mut enqueue: impl FnMut(TrashDoneFn, Result<(), TrashError>),
    ) -> bool {
        let Some(inner) = self.inner.as_deref_mut() else {
            return false;
        };
        let drained = {
            let mut guard = inner
                .answered
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.is_empty() {
                return false;
            }
            std::mem::take(&mut *guard)
        };
        let mut any = false;
        for (id, result) in drained {
            if inner.pending.iter().any(|req| req.id == id) {
                continue;
            }
            if let Some(pos) = inner.callbacks.iter().position(|(cb_id, _)| *cb_id == id) {
                let (_, done) = inner.callbacks.swap_remove(pos);
                enqueue(done, result);
                any = true;
            }
        }
        any
    }
}

#[doc(hidden)]
pub fn trash_done<S: 'static>(
    on_result: impl FnOnce(&mut S, Result<(), TrashError>, &mut crate::Tx) + 'static,
) -> TrashDone {
    let f: TrashDoneFn = Box::new(move |s, result, tx| {
        if let Some(s) = s.cast::<S>() {
            on_result(s, result, tx);
        }
    });
    TrashDone(Rc::new(Cell::new(Some(f))))
}

fn is_disallowed_trash_path(path: &Path) -> bool {
    if path.file_name().is_none() {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let bytes = path.as_os_str().as_bytes();
        let mut end = bytes.len();
        while end > 0 && bytes[end - 1] == b'/' {
            end -= 1;
        }
        if end == 0 {
            return true;
        }
        let trimmed = &bytes[..end];
        let last = match trimmed.iter().rposition(|&b| b == b'/') {
            Some(idx) => &trimmed[idx + 1..],
            None => trimmed,
        };
        if last == b"." || last == b".." {
            return true;
        }
    }
    let Some(s) = path.to_str() else {
        return false;
    };
    let trimmed = s.trim_end_matches(['/', '\\']);
    if trimmed.is_empty()
        || trimmed
            .rsplit(['/', '\\'])
            .next()
            .is_some_and(|seg| seg == "." || seg == "..")
    {
        return true;
    }
    let bytes = s.as_bytes();
    // Reject Windows drive roots and drive-relative dot paths (`C:`, `C:\`, `C:/`, `C:\\\`, `C:.`).
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = s[2..].trim_end_matches(['/', '\\']);
        if matches!(rest, "" | "." | "..") {
            return true;
        }
    }
    // Reject Windows UNC and verbatim/device roots (`\\server\share`, `\\?\C:\`, `\\?\UNC\server\share`).
    if s.starts_with("\\\\") {
        let mut parts = trimmed
            .trim_start_matches('\\')
            .split(['/', '\\'])
            .filter(|seg| !seg.is_empty());
        match parts.next() {
            None => return true,
            Some("?" | ".") => match parts.next() {
                None => return true,
                Some(seg) if seg.eq_ignore_ascii_case("unc") => {
                    let _ = parts.next();
                    let _ = parts.next();
                    if parts.next().is_none() {
                        return true;
                    }
                }
                Some(_) => {
                    if parts.next().is_none() {
                        return true;
                    }
                }
            },
            Some(_) => {
                let _ = parts.next();
                if parts.next().is_none() {
                    return true;
                }
            }
        }
    }
    false
}

#[doc(hidden)]
pub fn make_trash_paths(
    next_path: &mut dyn FnMut() -> Option<PathBuf>,
    supported: bool,
) -> Result<Vec<PathBuf>, TrashError> {
    if !supported {
        return Err(TrashError::Unsupported);
    }
    let mut paths = Vec::new();
    while let Some(path) = next_path() {
        let os = path.as_os_str();
        if os.is_empty() {
            return Err(TrashError::Empty);
        }
        if has_embedded_nul(os) || is_disallowed_trash_path(&path) {
            return Err(TrashError::Invalid);
        }
        paths.push(path);
    }
    if paths.is_empty() {
        return Err(TrashError::Empty);
    }
    Ok(paths)
}

#[cfg(feature = "desktop-shell")]
impl crate::Tx {
    /// Move one or more local files or folders to the OS Trash or Recycle Bin off the UI thread,
    /// delivering `Result<(), TrashError>` to `on_result` on a later frame.
    ///
    /// Only syntax is checked synchronously (`Empty` if `paths` is empty or any entry is empty;
    /// embedded NUL, filesystem/drive/UNC roots, `.`, or `..` -> `Invalid`; web/mobile ->
    /// `Unsupported`), and `on_result` never runs when a
    /// call is refused here. On desktop platforms (macOS via `NSFileManager`, Windows via
    /// `IFileOperation` with `FOFX_RECYCLEONDELETE`, Unix/Linux via the FreeDesktop Trash spec
    /// and `org.freedesktop.portal.Trash` when sandboxed), every path in the batch is attempted
    /// even if an earlier path fails, reporting [`TrashError::Batch`] with both succeeded and
    /// failed paths; Rune never falls back to permanent deletion.
    ///
    /// Headless runs and tests never touch disk: drain requests with
    /// [`crate::Runtime::take_trash_requests`] and settle each one with
    /// [`crate::Runtime::complete_trash`].
    ///
    /// ```no_run
    /// use std::path::Path;
    /// use rune::{el, Tx};
    ///
    /// let _ = el().on_press(|_: &mut (), tx: &mut Tx| {
    ///     tx.trash_paths([Path::new("/tmp/photo.jpg")], |_: &mut (), _res, _| {}).ok();
    /// });
    /// ```
    pub fn trash_paths<S: 'static>(
        &mut self,
        paths: impl IntoIterator<Item = impl AsRef<Path>>,
        on_result: impl FnOnce(&mut S, Result<(), TrashError>, &mut crate::Tx) + 'static,
    ) -> Result<(), TrashError> {
        let mut iter = paths.into_iter();
        let mut next = || iter.next().map(|p| p.as_ref().to_path_buf());
        let paths = make_trash_paths(&mut next, SUPPORTED_PLATFORM)?;
        self.queue_trash_paths(paths, trash_done(on_result));
        Ok(())
    }

    fn queue_trash_paths(&mut self, paths: Vec<PathBuf>, done: TrashDone) {
        self.cold_mut().trash_paths.push(TrashCall { paths, done });
    }
}

#[cfg(not(feature = "desktop-shell"))]
impl crate::Tx {
    #[inline(always)]
    pub fn trash_paths<S: 'static>(
        &mut self,
        _paths: impl IntoIterator<Item = impl AsRef<Path>>,
        _on_result: impl FnOnce(&mut S, Result<(), TrashError>, &mut crate::Tx) + 'static,
    ) -> Result<(), TrashError> {
        Err(TrashError::Unsupported)
    }
}
