mod trash;

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub use trash::{
    TrashCall, TrashDone, TrashDoneFn, TrashError, TrashFailure, TrashQueue, TrashReply,
    TrashRequest, make_trash_paths, trash_done,
};

/// Why a local path was refused or couldn't be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenPathError {
    /// Nothing to open: the path was empty.
    Empty,
    /// Not a valid path (for example, contains an embedded NUL byte).
    Invalid,
    /// This platform cannot open or reveal local paths (for example, `wasm32` or mobile).
    Unsupported,
    /// The system couldn't open or reveal the path.
    Failed(String),
}

impl std::fmt::Display for OpenPathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("empty path"),
            Self::Invalid => f.write_str("not a valid path"),
            Self::Unsupported => f.write_str("opening local paths is not supported on this platform"),
            Self::Failed(why) => write!(f, "couldn't open the path: {why}"),
        }
    }
}
impl std::error::Error for OpenPathError {}

/// What a handler asked the system to do with a local path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathAction {
    /// Open the file or folder in its default application ([`crate::Tx::open_path`]).
    Open,
    /// Show the item selected in the system file manager ([`crate::Tx::reveal_path`]).
    Reveal,
}

impl PathAction {
    #[doc(hidden)] pub fn verb(self) -> &'static str {
        match self {
            Self::Open => "open_path",
            Self::Reveal => "reveal_path",
        }
    }
}

/// A local path request queued by [`crate::Tx::open_path`] or [`crate::Tx::reveal_path`],
/// captured by headless runs and tests via [`crate::Runtime::take_path_requests`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathRequest {
    /// The path passed to `open_path` or `reveal_path`.
    pub path: PathBuf,
    /// Whether to open the path or reveal it in the file manager.
    pub action: PathAction,
}

/// A request to open one or more local paths in a chosen application, queued by
/// [`crate::Tx::open_paths_with`], [`crate::Tx::open_paths_with_then`], or [`crate::Tx::open_with`],
/// and captured by headless runs and tests via [`crate::Runtime::take_open_with_requests`].
///
/// On direct executables, `args_before` are placed before `paths` and `args_after` after `paths`.
/// On macOS `.app` bundles, launches stay on `NSWorkspace`: `paths` are delivered as Apple-event
/// URLs rather than positional `argv` entries, and `args_before` followed by `args_after` are
/// passed via `NSWorkspaceOpenConfiguration.arguments` (which macOS applies only when launching a
/// fresh instance, and which requires valid UTF-8).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct OpenWithRequest {
    /// The executable path/name or macOS `.app` bundle path.
    pub application: PathBuf,
    /// The non-empty list of local paths to open in `application`.
    pub paths: Vec<PathBuf>,
    /// Extra arguments placed before `paths` on direct executables (or forwarded via
    /// `NSWorkspaceOpenConfiguration.arguments` on macOS `.app` bundles).
    pub args_before: Vec<OsString>,
    /// Extra arguments placed after `paths` on direct executables (or forwarded after
    /// `args_before` via `NSWorkspaceOpenConfiguration.arguments` on macOS `.app` bundles).
    pub args_after: Vec<OsString>,
}

impl OpenWithRequest {
    /// Creates a request to open `paths` in `application` with no extra arguments.
    pub fn new(
        application: impl AsRef<OsStr>,
        paths: impl IntoIterator<Item = impl AsRef<Path>>,
    ) -> Self {
        Self {
            application: PathBuf::from(application.as_ref()),
            paths: paths.into_iter().map(|p| p.as_ref().to_path_buf()).collect(),
            args_before: Vec::new(),
            args_after: Vec::new(),
        }
    }

    /// Appends one leading argument (alias for [`Self::arg_before`]).
    pub fn arg(self, arg: impl AsRef<OsStr>) -> Self {
        self.arg_before(arg)
    }

    /// Appends leading arguments (alias for [`Self::args_before`]).
    pub fn args(self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Self {
        self.args_before(args)
    }

    /// Appends one argument placed before `paths` on direct executables.
    pub fn arg_before(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args_before.push(arg.as_ref().to_os_string());
        self
    }

    /// Appends arguments placed before `paths` on direct executables (and forwarded via
    /// `NSWorkspaceOpenConfiguration.arguments` on macOS `.app` bundles).
    pub fn args_before(mut self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Self {
        self.args_before.extend(args.into_iter().map(|a| a.as_ref().to_os_string()));
        self
    }

    /// Appends one argument placed after `paths` on direct executables.
    pub fn arg_after(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args_after.push(arg.as_ref().to_os_string());
        self
    }

    /// Appends arguments placed after `paths` on direct executables (and forwarded after
    /// `args_before` via `NSWorkspaceOpenConfiguration.arguments` on macOS `.app` bundles).
    pub fn args_after(mut self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Self {
        self.args_after.extend(args.into_iter().map(|a| a.as_ref().to_os_string()));
        self
    }
}

/// What [`crate::Tx::open_paths_with_then`] / [`crate::Tx::open_with`] runs with the launch result.
#[doc(hidden)]
pub type OpenWithFn =
    Box<dyn FnOnce(crate::states::States<'_>, Result<(), OpenPathError>, &mut crate::Tx)>;

/// Thread-safe, one-shot completion guard invoked from a background launcher worker (or macOS
/// `NSWorkspace` completion block) with the outcome of an [`OpenWithRequest`].
///
/// Dropping the guard without calling [`Self::send`] delivers
/// `Err(OpenPathError::Failed("open request cancelled"))` and wakes the host so callbacks are
/// never leaked.
#[doc(hidden)]
pub struct OpenWithReply {
    send: Option<Box<dyn FnOnce(Result<(), OpenPathError>) + Send + 'static>>,
}

impl OpenWithReply {
    /// Wraps a one-shot reply closure in a drop-safe guard.
    pub fn new(send: impl FnOnce(Result<(), OpenPathError>) + Send + 'static) -> Self {
        Self { send: Some(Box::new(send)) }
    }

    /// Delivers `result` once and disarms the [`Drop`] fallback.
    pub fn send(mut self, result: Result<(), OpenPathError>) {
        if let Some(f) = self.send.take() {
            f(result);
        }
    }
}

impl Drop for OpenWithReply {
    fn drop(&mut self) {
        if let Some(f) = self.send.take() {
            f(Err(OpenPathError::Failed("open request cancelled".into())));
        }
    }
}

/// Single-take callback wrapper; `Tx` is `Clone`, so clones share it and the runtime takes it once.
#[derive(Clone)]
#[doc(hidden)]
pub struct OpenWithCallback(std::rc::Rc<std::cell::Cell<Option<OpenWithFn>>>);

impl OpenWithCallback {
    #[doc(hidden)] pub fn take(&self) -> Option<OpenWithFn> {
        self.0.take()
    }
}

impl std::fmt::Debug for OpenWithCallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpenWithCallback")
    }
}

impl PartialEq for OpenWithCallback {
    fn eq(&self, other: &Self) -> bool {
        std::rc::Rc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for OpenWithCallback {}

/// Queued [`OpenWithRequest`] plus its optional one-shot launch-result callback.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct OpenWithCall {
    pub request: OpenWithRequest,
    pub on_result: Option<OpenWithCallback>,
}

/// Wraps a typed `on_result` closure into an [`OpenWithCallback`].
#[doc(hidden)]
pub fn open_with_callback<S: 'static>(
    on_result: impl FnOnce(&mut S, Result<(), OpenPathError>, &mut crate::Tx) + 'static,
) -> OpenWithCallback {
    let f: OpenWithFn = Box::new(move |s, result, tx| {
        if let Some(s) = s.cast::<S>() {
            on_result(s, result, tx);
        }
    });
    OpenWithCallback(std::rc::Rc::new(std::cell::Cell::new(Some(f))))
}

/// Runtime-side coordinator mapping in-flight off-thread `open_paths_with` launches to their
/// single-take UI-thread callbacks and optional headless simulated-failure override.
#[doc(hidden)]
#[derive(Default)]
pub struct OpenWithPending {
    next_id: u64,
    callbacks: Vec<(u64, OpenWithFn)>,
    completed: Arc<Mutex<Vec<(u64, Result<(), OpenPathError>)>>>,
    wake: Option<rune_core::Waker>,
    headless_error: Option<OpenPathError>,
}

impl OpenWithPending {
    pub fn set_waker(&mut self, wake: rune_core::Waker) {
        self.wake = Some(wake);
    }

    pub fn set_headless_error(&mut self, error: Option<OpenPathError>) {
        self.headless_error = error;
    }

    pub fn headless_result(&self) -> Result<(), OpenPathError> {
        self.headless_error.clone().map_or(Ok(()), Err)
    }

    pub fn register(&mut self, f: OpenWithFn) -> (u64, OpenWithReply) {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.callbacks.push((id, f));
        let completed = Arc::clone(&self.completed);
        let wake = self.wake.clone();
        let reply = OpenWithReply::new(move |result| {
            completed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((id, result));
            if let Some(wake) = wake {
                wake();
            }
        });
        (id, reply)
    }

    pub fn take_callback(&mut self, id: u64) -> Option<OpenWithFn> {
        let pos = self.callbacks.iter().position(|(k, _)| *k == id)?;
        Some(self.callbacks.remove(pos).1)
    }

    /// Removes a pending callback and discards any already-queued completion for `id`.
    pub fn cancel(&mut self, id: u64) -> Option<OpenWithFn> {
        let cb = self.take_callback(id);
        let mut guard = self
            .completed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.is_empty() {
            guard.retain(|(k, _)| *k != id);
        }
        cb
    }

    pub fn has_completed(&self) -> bool {
        !self.callbacks.is_empty()
            && !self
                .completed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
    }

    pub fn drain_completed(
        &mut self,
        mut push: impl FnMut(OpenWithFn, Result<(), OpenPathError>),
    ) -> bool {
        if self.callbacks.is_empty() {
            return false;
        }
        let done = {
            let mut guard = self
                .completed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.is_empty() {
                return false;
            }
            std::mem::take(&mut *guard)
        };
        let mut any = false;
        for (id, result) in done {
            if let Some(f) = self.take_callback(id) {
                push(f, result);
                any = true;
            }
        }
        any
    }
}

#[doc(hidden)] pub const SUPPORTED_PLATFORM: bool = cfg!(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android"))),
));

#[doc(hidden)] pub const QUICK_LOOK_SUPPORTED_PLATFORM: bool = cfg!(target_os = "macos");

#[cfg(feature = "desktop-shell")]
impl crate::Tx {
    /// Open a local file or folder in the system's default application once this handler's frame
    /// is done.
    ///
    /// Unlike [`crate::Tx::open_url`], which accepts only `http:`, `https:` and `mailto:` links, this
    /// handles local filesystem paths on desktop platforms (macOS, Windows, Linux). Only syntax is
    /// checked here (`Empty`, embedded NUL -> `Invalid`, web/mobile -> `Unsupported`); the
    /// filesystem is never touched on the UI thread. Headless runs and tests open nothing; read
    /// the requests with [`crate::Runtime::take_path_requests`].
    ///
    /// ```no_run
    /// use std::path::Path;
    /// use rune::{el, Tx};
    ///
    /// let _ = el().on_press(|_: &mut (), tx: &mut Tx| {
    ///     let _ = tx.open_path(Path::new("/tmp/notes.txt"));
    /// });
    /// ```
    pub fn open_path(&mut self, path: impl AsRef<Path>) -> Result<(), OpenPathError> {
        self.queue_path(path.as_ref(), PathAction::Open)
    }

    /// Reveal a local file or folder selected in the system file manager (Finder on macOS,
    /// Explorer on Windows, the session file manager or OpenURI portal on Linux) once this
    /// handler's frame is done.
    ///
    /// Only syntax is checked here (`Empty`, embedded NUL -> `Invalid`, web/mobile ->
    /// `Unsupported`); the filesystem is never touched on the UI thread. Headless runs and tests
    /// launch nothing; read the requests with [`crate::Runtime::take_path_requests`].
    ///
    /// ```no_run
    /// use std::path::Path;
    /// use rune::{el, Tx};
    ///
    /// let _ = el().on_press(|_: &mut (), tx: &mut Tx| {
    ///     let _ = tx.reveal_path(Path::new("/tmp/notes.txt"));
    /// });
    /// ```
    pub fn reveal_path(&mut self, path: impl AsRef<Path>) -> Result<(), OpenPathError> {
        self.queue_path(path.as_ref(), PathAction::Reveal)
    }

    /// Preview a local file or folder in macOS Quick Look (`QLPreviewPanel`) once this handler's
    /// frame is done.
    ///
    /// Syntax is validated up front on every target (`Empty`, embedded NUL -> `Invalid`) without
    /// touching the filesystem on the UI thread. On live macOS windows the path is resolved and
    /// `stat`ed on a background worker thread, then presented via `QLPreviewPanel` on the main
    /// thread (`QuickLookUI.framework` is loaded lazily on first use). On live non-macOS windows
    /// (Windows, Linux, web, mobile) this returns `Err(OpenPathError::Unsupported)`. Headless runs
    /// and tests record every valid request cross-platform without opening Quick Look; read them
    /// with [`crate::Runtime::take_quick_look_requests`].
    ///
    /// ```no_run
    /// use std::path::Path;
    /// use rune::{el, Tx};
    ///
    /// let _ = el().on_press(|_: &mut (), tx: &mut Tx| {
    ///     let _ = tx.quick_look_path(Path::new("/tmp/notes.pdf"));
    /// });
    /// ```
    pub fn quick_look_path(&mut self, path: impl AsRef<Path>) -> Result<(), OpenPathError> {
        let validated = check_quick_look_path(path.as_ref())?;
        if self.open_urls_natively && !QUICK_LOOK_SUPPORTED_PLATFORM {
            return Err(OpenPathError::Unsupported);
        }
        self.cold_mut().quick_look_paths.push(validated);
        Ok(())
    }

    /// Open one or more local files or folders in a chosen application once this handler's frame
    /// is done.
    ///
    /// `application` must be an executable path/name (or, on macOS, a `.app` bundle directory
    /// path); bare macOS app names are never resolved via `open -a`. Only syntax is checked here
    /// (`Empty` if `application` is empty, `paths` is empty, or any path is empty; embedded NUL ->
    /// `Invalid`; web/mobile -> `Unsupported`); the filesystem is never touched on the UI thread.
    /// Headless runs and tests launch nothing; read the requests with
    /// [`crate::Runtime::take_open_with_requests`].
    ///
    /// Use [`Self::open_paths_with_then`] to observe asynchronous launch failures, or
    /// [`Self::open_with`] to also pass arguments via [`OpenWithRequest`].
    ///
    /// ```no_run
    /// use std::path::Path;
    /// use rune::{el, Tx};
    ///
    /// let _ = el().on_press(|_: &mut (), tx: &mut Tx| {
    ///     let _ = tx.open_paths_with("/usr/bin/code", [Path::new("/tmp/notes.txt")]);
    /// });
    /// ```
    pub fn open_paths_with(
        &mut self,
        application: impl AsRef<OsStr>,
        paths: impl IntoIterator<Item = impl AsRef<Path>>,
    ) -> Result<(), OpenPathError> {
        let request = OpenWithRequest::new(application, paths);
        self.queue_open_with(request, None)
    }

    /// Like [`Self::open_paths_with`], and runs `on_result` as an update on a later frame with the
    /// off-thread launch outcome (`Ok(())` once spawned/accepted, or [`OpenPathError::Failed`]).
    ///
    /// Synchronous validation errors return `Err` immediately without calling `on_result`. Headless
    /// runs record the request in [`crate::Runtime::take_open_with_requests`] and report `Ok(())`
    /// unless overridden with [`crate::Runtime::set_headless_open_with_error`].
    ///
    /// ```no_run
    /// use rune::{Tx, el};
    ///
    /// struct App { error: Option<String> }
    /// let _ = el().on_press(|_: &mut App, tx: &mut Tx| {
    ///     let _ = tx.open_paths_with_then("missing-editor", ["/tmp/notes.txt"], |s: &mut App, res, _| {
    ///         s.error = res.err().map(|e| e.to_string());
    ///     });
    /// });
    /// ```
    pub fn open_paths_with_then<S: 'static>(
        &mut self,
        application: impl AsRef<OsStr>,
        paths: impl IntoIterator<Item = impl AsRef<Path>>,
        on_result: impl FnOnce(&mut S, Result<(), OpenPathError>, &mut crate::Tx) + 'static,
    ) -> Result<(), OpenPathError> {
        let request = OpenWithRequest::new(application, paths);
        self.queue_open_with(request, Some(open_with_callback(on_result)))
    }

    /// Queues an [`OpenWithRequest`] (supporting `args_before` / `args_after`) and runs `on_result`
    /// as an update on a later frame with the off-thread launch outcome.
    ///
    /// Synchronous validation errors return `Err` immediately without calling `on_result` (empty
    /// string arguments are allowed; embedded NUL bytes return [`OpenPathError::Invalid`]). See
    /// [`OpenWithRequest`] for macOS `.app` bundle `NSWorkspace` argument semantics.
    ///
    /// ```no_run
    /// use rune::{OpenWithRequest, Tx, el};
    ///
    /// struct App { error: Option<String> }
    /// let _ = el().on_press(|_: &mut App, tx: &mut Tx| {
    ///     let req = OpenWithRequest::new("/usr/bin/code", ["/tmp/notes.txt"]).arg("--reuse-window");
    ///     let _ = tx.open_with(req, |s: &mut App, res, _| {
    ///         s.error = res.err().map(|e| e.to_string());
    ///     });
    /// });
    /// ```
    pub fn open_with<S: 'static>(
        &mut self,
        request: OpenWithRequest,
        on_result: impl FnOnce(&mut S, Result<(), OpenPathError>, &mut crate::Tx) + 'static,
    ) -> Result<(), OpenPathError> {
        self.queue_open_with(request, Some(open_with_callback(on_result)))
    }

    fn queue_path(&mut self, path: &Path, action: PathAction) -> Result<(), OpenPathError> {
        self.cold_mut().open_paths.push(make_request(path, action, SUPPORTED_PLATFORM)?);
        Ok(())
    }

    fn queue_open_with(
        &mut self,
        request: OpenWithRequest,
        on_result: Option<OpenWithCallback>,
    ) -> Result<(), OpenPathError> {
        let request = validate_open_with_request(request, SUPPORTED_PLATFORM)?;
        self.cold_mut().open_with_paths.push(OpenWithCall { request, on_result });
        Ok(())
    }
}

#[cfg(not(feature = "desktop-shell"))]
impl crate::Tx {
    #[inline(always)]
    pub fn open_path(&mut self, _path: impl AsRef<Path>) -> Result<(), OpenPathError> {
        if crate::hooks::offscreen_dialogs_suppressed() {
            Ok(())
        } else {
            Err(OpenPathError::Unsupported)
        }
    }

    #[inline(always)]
    pub fn reveal_path(&mut self, _path: impl AsRef<Path>) -> Result<(), OpenPathError> {
        if crate::hooks::offscreen_dialogs_suppressed() {
            Ok(())
        } else {
            Err(OpenPathError::Unsupported)
        }
    }

    #[inline(always)]
    pub fn quick_look_path(&mut self, path: impl AsRef<Path>) -> Result<(), OpenPathError> {
        let _ = check_quick_look_path(path.as_ref())?;
        if crate::hooks::offscreen_dialogs_suppressed() {
            Ok(())
        } else {
            Err(OpenPathError::Unsupported)
        }
    }

    #[inline(always)]
    pub fn open_paths_with(
        &mut self,
        _application: impl AsRef<OsStr>,
        _paths: impl IntoIterator<Item = impl AsRef<Path>>,
    ) -> Result<(), OpenPathError> {
        if crate::hooks::offscreen_dialogs_suppressed() {
            Ok(())
        } else {
            Err(OpenPathError::Unsupported)
        }
    }

    #[inline(always)]
    pub fn open_paths_with_then<S: 'static>(
        &mut self,
        _application: impl AsRef<OsStr>,
        _paths: impl IntoIterator<Item = impl AsRef<Path>>,
        _on_result: impl FnOnce(&mut S, Result<(), OpenPathError>, &mut crate::Tx) + 'static,
    ) -> Result<(), OpenPathError> {
        Err(OpenPathError::Unsupported)
    }

    #[inline(always)]
    pub fn open_with<S: 'static>(
        &mut self,
        _request: OpenWithRequest,
        _on_result: impl FnOnce(&mut S, Result<(), OpenPathError>, &mut crate::Tx) + 'static,
    ) -> Result<(), OpenPathError> {
        Err(OpenPathError::Unsupported)
    }
}

#[doc(hidden)] pub fn make_request(
    path: &Path,
    action: PathAction,
    supported: bool,
) -> Result<PathRequest, OpenPathError> {
    Ok(PathRequest { path: check_for_platform(path, supported)?, action })
}

#[doc(hidden)] pub fn validate_open_with_request(
    request: OpenWithRequest,
    supported: bool,
) -> Result<OpenWithRequest, OpenPathError> {
    if !supported {
        return Err(OpenPathError::Unsupported);
    }
    let app = request.application.as_os_str();
    if app.is_empty() {
        return Err(OpenPathError::Empty);
    }
    if has_embedded_nul(app) {
        return Err(OpenPathError::Invalid);
    }
    if request.paths.is_empty() {
        return Err(OpenPathError::Empty);
    }
    for path in &request.paths {
        let os = path.as_os_str();
        if os.is_empty() {
            return Err(OpenPathError::Empty);
        }
        if has_embedded_nul(os) {
            return Err(OpenPathError::Invalid);
        }
    }
    for arg in request.args_before.iter().chain(request.args_after.iter()) {
        if has_embedded_nul(arg.as_os_str()) {
            return Err(OpenPathError::Invalid);
        }
    }
    Ok(request)
}

#[doc(hidden)] pub fn make_open_with_request(
    application: &OsStr,
    next_path: &mut dyn FnMut() -> Option<PathBuf>,
    supported: bool,
) -> Result<OpenWithRequest, OpenPathError> {
    if !supported {
        return Err(OpenPathError::Unsupported);
    }
    if application.is_empty() {
        return Err(OpenPathError::Empty);
    }
    if has_embedded_nul(application) {
        return Err(OpenPathError::Invalid);
    }
    let mut paths = Vec::new();
    while let Some(path) = next_path() {
        let os = path.as_os_str();
        if os.is_empty() {
            return Err(OpenPathError::Empty);
        }
        if has_embedded_nul(os) {
            return Err(OpenPathError::Invalid);
        }
        paths.push(path);
    }
    validate_open_with_request(
        OpenWithRequest {
            application: PathBuf::from(application),
            paths,
            args_before: Vec::new(),
            args_after: Vec::new(),
        },
        true,
    )
}

#[doc(hidden)] pub fn check_quick_look_path(path: &Path) -> Result<PathBuf, OpenPathError> {
    check_for_platform(path, true)
}

#[doc(hidden)] pub fn check_for_platform(path: &Path, supported: bool) -> Result<PathBuf, OpenPathError> {
    if !supported {
        return Err(OpenPathError::Unsupported);
    }
    let os = path.as_os_str();
    if os.is_empty() {
        return Err(OpenPathError::Empty);
    }
    if has_embedded_nul(os) {
        return Err(OpenPathError::Invalid);
    }
    Ok(path.to_path_buf())
}

pub(crate) fn has_embedded_nul(os: &OsStr) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        os.as_bytes().contains(&0)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        os.encode_wide().any(|u| u == 0)
    }
    #[cfg(not(any(unix, windows)))]
    {
        os.to_string_lossy().contains('\0')
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    #[test]
    fn open_with_reply_drop_delivers_cancelled_and_wakes_once() {
        let mut pending = OpenWithPending::default();
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        pending.set_waker(Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        }));

        let (id, reply) = pending.register(Box::new(|_, _, _| {}));
        assert!(!pending.has_completed());
        drop(reply);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert!(pending.has_completed());

        let mut drained = Vec::new();
        assert!(pending.drain_completed(|_, res| drained.push(res)));
        assert_eq!(drained, vec![Err(OpenPathError::Failed("open request cancelled".into()))]);
        assert!(!pending.has_completed());
        assert!(!pending.drain_completed(|_, _| unreachable!("must deliver once")));
        assert!(pending.take_callback(id).is_none());

        // Calling `send()` disarms the `Drop` fallback and delivers once.
        let (_, reply2) = pending.register(Box::new(|_, _, _| {}));
        reply2.send(Ok(()));
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
        let mut drained2 = Vec::new();
        assert!(pending.drain_completed(|_, res| drained2.push(res)));
        assert_eq!(drained2, vec![Ok(())]);
        assert!(!pending.drain_completed(|_, _| unreachable!("must not fire on drop after send")));

        // Cancelling removes both the callback and any queued completion entry.
        let (id3, reply3) = pending.register(Box::new(|_, _, _| {}));
        reply3.send(Err(OpenPathError::Failed("early".into())));
        assert!(pending.cancel(id3).is_some());
        assert!(pending.cancel(id3).is_none());
        assert!(!pending.has_completed());
        assert!(!pending.drain_completed(|_, _| unreachable!("cancelled callback must not drain")));
    }

    #[cfg(not(feature = "desktop-shell"))]
    #[test]
    fn non_desktop_shell_callback_stubs_return_unsupported_without_invoking_callback() {
        let mut tx = crate::Tx::default();
        let called = Arc::new(AtomicUsize::new(0));
        #[cfg(not(target_arch = "wasm32"))]
        let _guard = rune_core::offscreen_latch::suppress_offscreen_dialogs();

        let c1 = Arc::clone(&called);
        assert_eq!(
            tx.open_paths_with_then("/usr/bin/code", ["/tmp/a.txt"], move |_: &mut (), _, _| {
                c1.fetch_add(1, Ordering::SeqCst);
            }),
            Err(OpenPathError::Unsupported),
        );
        let c2 = Arc::clone(&called);
        let req = OpenWithRequest::new("/usr/bin/code", ["/tmp/a.txt"]).arg("--reuse-window");
        assert_eq!(
            tx.open_with(req, move |_: &mut (), _, _| {
                c2.fetch_add(1, Ordering::SeqCst);
            }),
            Err(OpenPathError::Unsupported),
        );
        assert_eq!(called.load(Ordering::SeqCst), 0);
    }
}
