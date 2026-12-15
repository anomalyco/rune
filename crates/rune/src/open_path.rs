//! Open a local file or folder in its default application ([`crate::Tx::open_path`], [`open_path`]),
//! open one or more local paths in a chosen application ([`crate::Tx::open_paths_with`],
//! [`open_paths_with`]), or reveal an item selected in the system file manager
//! ([`crate::Tx::reveal_path`], [`reveal_path`]).
//!
//! Only syntax is checked synchronously: empty paths return [`OpenPathError::Empty`], paths with
//! embedded NUL bytes return [`OpenPathError::Invalid`], and non-desktop targets (`wasm32`, iOS,
//! Android) return [`OpenPathError::Unsupported`]. Product-specific confinement, root allowlists,
//! and executable/script extension blocking remain the caller's responsibility. No filesystem calls
//! run on the UI thread; desktop hosts execute the request off the UI thread:
//!
//! - macOS: `NSWorkspace` (`openURL:configuration:completionHandler:` / `openURL:` and
//!   `activateFileViewerSelectingURLs:`), resolving and checking the path on a background worker
//!   thread first so the UI thread never stats the filesystem.
//! - Windows: a background STA worker thread running `ShellExecuteExW` (explicit `"open"` verb,
//!   `SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC`) for open and `ILCreateFromPathW` + `SHOpenFolderAndSelectItems` for
//!   reveal.
//! - Linux: the shared portal worker (`org.freedesktop.portal.OpenURI.OpenFile` for open,
//!   `org.freedesktop.FileManager1.ShowItems` then `OpenURI.OpenDirectory` for reveal), falling
//!   back to `xdg-open` when D-Bus or the portal is unavailable.
//!
//! Headless runs and tests never launch external apps: `Tx` calls record each request for
//! [`crate::Runtime::take_path_requests`] or [`crate::Runtime::take_open_with_requests`], and
//! standalone [`open_path`] / [`reveal_path`] / [`open_paths_with`] validate and return `Ok(())`.

use std::ffi::OsStr;
#[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))), test))]
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
mod freedesktop;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows_shell;

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
use freedesktop::{dispatch_native, dispatch_open_with_native};
#[cfg(target_os = "macos")]
use macos::{dispatch_native, dispatch_open_with_native};
#[cfg(target_os = "windows")]
use windows_shell::{dispatch_native, dispatch_open_with_native};

#[cfg(all(test, target_os = "macos"))]
use macos::build_macos_file_url;
#[cfg(all(test, target_os = "windows"))]
use windows_shell::build_shell_execute_info;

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
    pub(crate) fn verb(self) -> &'static str {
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
/// [`crate::Tx::open_paths_with`] and captured by headless runs and tests via
/// [`crate::Runtime::take_open_with_requests`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenWithRequest {
    /// The executable path/name or macOS `.app` bundle path passed to `open_paths_with`.
    pub application: PathBuf,
    /// The non-empty list of local paths to open in `application`.
    pub paths: Vec<PathBuf>,
}

const SUPPORTED_PLATFORM: bool = cfg!(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android"))),
));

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
        let mut iter = paths.into_iter();
        let mut next = || iter.next().map(|p| p.as_ref().to_path_buf());
        self.queue_open_paths_with(application.as_ref(), &mut next)
    }

    fn queue_path(&mut self, path: &Path, action: PathAction) -> Result<(), OpenPathError> {
        self.cold_mut().open_paths.push(make_request(path, action, SUPPORTED_PLATFORM)?);
        Ok(())
    }

    fn queue_open_paths_with(
        &mut self,
        application: &OsStr,
        next_path: &mut dyn FnMut() -> Option<PathBuf>,
    ) -> Result<(), OpenPathError> {
        let request = make_open_with_request(application, next_path, SUPPORTED_PLATFORM)?;
        self.cold_mut().open_with_paths.push(request);
        Ok(())
    }
}

/// Open a local file or folder in the system's default application without a [`crate::Tx`], for
/// windowless app-half services and background worker callers.
///
/// Validates `path` syntactically (`Empty`, embedded NUL -> `Invalid`, web/mobile -> `Unsupported`)
/// and dispatches through the same off-UI-thread OS launcher as [`crate::Tx::open_path`]. Does
/// **not** enforce application-level root confinement or executable blocking — callers must verify
/// untrusted paths before calling this function.
///
/// Returning `Ok(())` means the request was queued for off-thread launch (not that the target
/// existed or opened successfully); on macOS, `NSWorkspace` dispatch requires a running main queue.
/// Under headless runs (including background worker threads while any scoped headless `try_run*` is
/// active), tests, and offscreen dialog suppression, this validates `path` and returns `Ok(())`
/// without launching an external program. When a [`crate::Tx`] is available, prefer
/// [`crate::Tx::open_path`] so headless runtimes record requests for [`crate::Runtime::take_path_requests`].
pub fn open_path(path: impl AsRef<Path>) -> Result<(), OpenPathError> {
    dispatch_path_for_platform(
        path.as_ref(),
        PathAction::Open,
        SUPPORTED_PLATFORM,
        headless(),
        dispatch_native,
    )
}

/// Reveal a local file or folder selected in the system file manager without a [`crate::Tx`], for
/// windowless app-half services and background worker callers.
///
/// Shares the exact syntax validation, caller confinement responsibility, headless no-op, and
/// off-thread OS launcher guarantees of [`open_path`] and [`crate::Tx::reveal_path`].
pub fn reveal_path(path: impl AsRef<Path>) -> Result<(), OpenPathError> {
    dispatch_path_for_platform(
        path.as_ref(),
        PathAction::Reveal,
        SUPPORTED_PLATFORM,
        headless(),
        dispatch_native,
    )
}

/// Open one or more local files or folders in a chosen application without a [`crate::Tx`], for
/// windowless app-half services and background worker callers.
///
/// Validates `application` and `paths` syntactically (`Empty` if `application` is empty, `paths`
/// is empty, or any path is empty; embedded NUL -> `Invalid`; web/mobile -> `Unsupported`) and
/// dispatches through the same off-UI-thread OS launcher as [`crate::Tx::open_paths_with`].
/// `application` must be an executable path/name (or, on macOS, a `.app` bundle directory path);
/// bare macOS app names are never resolved via `open -a`.
///
/// Under headless runs (including background worker threads while any scoped headless `try_run*`
/// is active), tests, and offscreen dialog suppression, this validates and returns `Ok(())`
/// without launching an external program. When a [`crate::Tx`] is available, prefer
/// [`crate::Tx::open_paths_with`] so headless runtimes record requests for
/// [`crate::Runtime::take_open_with_requests`].
pub fn open_paths_with(
    application: impl AsRef<OsStr>,
    paths: impl IntoIterator<Item = impl AsRef<Path>>,
) -> Result<(), OpenPathError> {
    let mut iter = paths.into_iter();
    let mut next = || iter.next().map(|p| p.as_ref().to_path_buf());
    dispatch_open_with_for_platform(
        application.as_ref(),
        &mut next,
        SUPPORTED_PLATFORM,
        headless(),
        dispatch_open_with_native,
    )
}

fn headless() -> bool {
    cfg!(test)
        || crate::credentials::headless_runtime_noted()
        || crate::credentials::any_scoped_headless_active()
        || crate::tooling::headless_run().is_some()
        || crate::is_headless()
        || crate::compose::offscreen_dialogs_suppressed()
}

fn make_request(
    path: &Path,
    action: PathAction,
    supported: bool,
) -> Result<PathRequest, OpenPathError> {
    Ok(PathRequest { path: check_for_platform(path, supported)?, action })
}

fn dispatch_path_for_platform(
    path: &Path,
    action: PathAction,
    supported: bool,
    is_headless: bool,
    launch: impl FnOnce(PathRequest) -> Result<(), OpenPathError>,
) -> Result<(), OpenPathError> {
    let request = make_request(path, action, supported)?;
    if is_headless {
        return Ok(());
    }
    launch(request)
}

fn make_open_with_request(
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
    if paths.is_empty() {
        return Err(OpenPathError::Empty);
    }
    Ok(OpenWithRequest { application: PathBuf::from(application), paths })
}

fn dispatch_open_with_for_platform(
    application: &OsStr,
    next_path: &mut dyn FnMut() -> Option<PathBuf>,
    supported: bool,
    is_headless: bool,
    launch: impl FnOnce(OpenWithRequest) -> Result<(), OpenPathError>,
) -> Result<(), OpenPathError> {
    let request = make_open_with_request(application, next_path, supported)?;
    if is_headless {
        return Ok(());
    }
    launch(request)
}

fn check_for_platform(path: &Path, supported: bool) -> Result<PathBuf, OpenPathError> {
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

fn has_embedded_nul(os: &OsStr) -> bool {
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

impl crate::runtime::HostState {
    pub(crate) fn open_paths(&mut self, requests: Vec<PathRequest>) {
        self.dispatch_paths(requests, dispatch_native);
    }

    pub(crate) fn dispatch_paths(
        &mut self,
        requests: Vec<PathRequest>,
        mut launch: impl FnMut(PathRequest) -> Result<(), OpenPathError>,
    ) {
        for request in requests {
            if self.open_urls_natively {
                let verb = request.action.verb();
                let display = request.path.display().to_string();
                if let Err(e) = launch(request) {
                    eprintln!("rune: {verb}({display}): {e}");
                }
            } else {
                self.push_path_request(request);
            }
        }
    }

    pub(crate) fn open_paths_with(&mut self, requests: Vec<OpenWithRequest>) {
        self.dispatch_open_with(requests, dispatch_open_with_native);
    }

    pub(crate) fn dispatch_open_with(
        &mut self,
        requests: Vec<OpenWithRequest>,
        mut launch: impl FnMut(OpenWithRequest) -> Result<(), OpenPathError>,
    ) {
        for request in requests {
            if self.open_urls_natively {
                let app = request.application.display().to_string();
                if let Err(e) = launch(request) {
                    eprintln!("rune: open_paths_with({app}): {e}");
                }
            } else {
                self.push_open_with_request(request);
            }
        }
    }
}

impl crate::runtime::RuntimeCore {
    #[inline]
    pub(crate) fn open_paths(&mut self, requests: Vec<PathRequest>) {
        if crate::compose::offscreen_dialogs_suppressed() { return; }
        self.host.open_paths(requests);
    }

    #[inline]
    pub(crate) fn open_paths_with(&mut self, requests: Vec<OpenWithRequest>) {
        if crate::compose::offscreen_dialogs_suppressed() { return; }
        self.host.open_paths_with(requests);
    }
}

/// Encodes an absolute Unix path's raw bytes as an RFC 8089 `file://` URI for
/// `org.freedesktop.FileManager1.ShowItems`. Returns `None` if `bytes` is empty, does not
/// start with `/`, or contains an interior NUL byte.
#[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "dbus"), test))]
fn file_uri_from_bytes(bytes: &[u8]) -> Option<String> {
    if !bytes.starts_with(b"/") || bytes.contains(&0) {
        return None;
    }
    let mut out = String::with_capacity("file://".len() + bytes.len() + 16);
    out.push_str("file://");
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            write!(out, "%{b:02X}").ok();
        }
    }
    Some(out)
}

/// The directory to open with `xdg-open` when `reveal_path` falls back without `FileManager1`
/// or the `OpenURI` portal.
#[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))), test))]
fn reveal_fallback_target(path: &Path) -> PathBuf {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        Some(_) => PathBuf::from("."),
        None => path.to_path_buf(),
    }
}

/// Guards a path passed to `xdg-open` so it never starts with `-` (which `xdg-open` parses as
/// an option flag and cannot escape with `--`).
#[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))), test))]
fn xdg_open_arg(path: &Path) -> OsString {
    #[cfg(unix)]
    let starts_with_dash = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().starts_with(b"-")
    };
    #[cfg(not(unix))]
    let starts_with_dash = path.to_string_lossy().starts_with('-');
    if starts_with_dash {
        let mut out = OsString::from("./");
        out.push(path.as_os_str());
        out
    } else {
        path.as_os_str().to_os_string()
    }
}

/// Explicit NUL-terminated UTF-16 `"open"` verb passed to `ShellExecuteExW` (matching downstream
/// safe-launch policy) so Windows never invokes arbitrary non-open default Shell verbs such as
/// `runas`, `install`, `print`, or `edit`. File types without a registered `"open"` verb (such as
/// `.ttf`, `.otf`, `.iso`, or `.icc`) return `ERROR_NO_ASSOCIATION` instead of running a custom
/// default verb.
#[cfg(any(target_os = "windows", test))]
static WINDOWS_OPEN_VERB: [u16; 5] = [b'o' as u16, b'p' as u16, b'e' as u16, b'n' as u16, 0];

/// Converts UTF-16 path units for Windows Shell APIs (`ShellExecuteExW`, `ILCreateFromPathW`):
/// strips `\\?\` from drive paths, turns `\\?\UNC\` into `\\`, normalizes `/` to `\`,
/// and appends a terminating NUL.
#[cfg(any(target_os = "windows", test))]
fn windows_shell_wide_from_units(units: &[u16]) -> Vec<u16> {
    const SLASH: u16 = b'/' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    const QUESTION: u16 = b'?' as u16;
    const COLON: u16 = b':' as u16;

    let norm = |u: u16| if u == SLASH { BACKSLASH } else { u };
    let eq_ascii_ci = |u: u16, ch: u8| u < 0x80 && (u as u8).eq_ignore_ascii_case(&ch);

    let has_verbatim = units.len() >= 4
        && units[0] == BACKSLASH
        && units[1] == BACKSLASH
        && units[2] == QUESTION
        && units[3] == BACKSLASH;

    let mut out = Vec::with_capacity(units.len() + 1);
    if has_verbatim
        && units.len() >= 8
        && eq_ascii_ci(units[4], b'U')
        && eq_ascii_ci(units[5], b'N')
        && eq_ascii_ci(units[6], b'C')
        && norm(units[7]) == BACKSLASH
    {
        out.push(BACKSLASH);
        out.push(BACKSLASH);
        out.extend(units[8..].iter().map(|&u| norm(u)));
    } else if has_verbatim
        && units.len() >= 6
        && units[4] < 0x80
        && (units[4] as u8).is_ascii_alphabetic()
        && units[5] == COLON
    {
        out.extend(units[4..].iter().map(|&u| norm(u)));
    } else {
        out.extend(units.iter().map(|&u| norm(u)));
    }
    out.push(0);
    out
}

/// Resolves relative paths on a background worker thread without touching the UI thread.
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android"))),
    test,
))]
fn resolve_path(path: &Path) -> PathBuf {
    if path.is_relative() {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    }
}

#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android"))),
    test,
))]
fn has_path_separator(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().contains(&b'/')
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str()
            .encode_wide()
            .any(|u| u == b'/' as u16 || u == b'\\' as u16 || u == b':' as u16)
    }
    #[cfg(not(any(unix, windows)))]
    {
        path.components().count() > 1
    }
}

/// Resolves an application path with separators relative to CWD while keeping bare executable names
/// untouched so `Command::new` can locate them on `PATH`.
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android"))),
    test,
))]
fn resolve_application_path(application: &Path) -> PathBuf {
    if has_path_separator(application) {
        resolve_path(application)
    } else {
        application.to_path_buf()
    }
}

#[cfg(any(target_os = "macos", test))]
fn is_macos_app_bundle_extension(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
}

/// Returns the resolved `.app` bundle directory path when `application` has a `.app` extension
/// and exists on disk as a directory; otherwise returns `None` so callers fall through to
/// executable `Command::new` (`PATH` lookup or direct path) without ever invoking `open -a`.
#[cfg(any(target_os = "macos", all(test, not(target_arch = "wasm32"))))]
pub(super) fn macos_app_bundle_dir(application: &Path) -> Option<PathBuf> {
    if !is_macos_app_bundle_extension(application) {
        return None;
    }
    let resolved = resolve_path(application);
    std::fs::metadata(&resolved).is_ok_and(|m| m.is_dir()).then_some(resolved)
}

/// Spawns an executable with resolved target paths, detached stdio, and a guaranteed reaper thread.
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android"))),
))]
pub(super) fn spawn_application(request: &OpenWithRequest) -> Result<(), OpenPathError> {
    let resolved_app = resolve_application_path(&request.application);
    let resolved_paths: Vec<PathBuf> = request.paths.iter().map(|p| resolve_path(p)).collect();
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), OpenPathError>>(1);
    // Spawn the reaper thread first so `Command::spawn` is always paired with a guaranteed
    // `child.wait()` and never leaves a zombie if thread creation fails.
    std::thread::Builder::new()
        .name("rune-open-with-reap".into())
        .spawn(move || {
            match std::process::Command::new(&resolved_app)
                .args(&resolved_paths)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                Ok(mut child) => {
                    tx.send(Ok(())).ok();
                    child.wait().ok();
                }
                Err(e) => {
                    tx.send(Err(OpenPathError::Failed(e.to_string()))).ok();
                }
            }
        })
        .map_err(|e| OpenPathError::Failed(e.to_string()))?;
    rx.recv()
        .unwrap_or_else(|_| Err(OpenPathError::Failed("open_paths_with launcher stopped".into())))
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android"))),
)))]
fn dispatch_native(_: PathRequest) -> Result<(), OpenPathError> {
    Err(OpenPathError::Unsupported)
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android"))),
)))]
fn dispatch_open_with_native(_: OpenWithRequest) -> Result<(), OpenPathError> {
    Err(OpenPathError::Unsupported)
}

#[cfg(test)]
#[path = "open_path_tests.rs"]
mod tests;
