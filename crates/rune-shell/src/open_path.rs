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
#[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(any(target_os = "ios", target_os = "android"))), test, feature = "test-hooks"))]
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[doc(hidden)] pub mod freedesktop;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub mod macos;
#[cfg(target_os = "macos")]
mod quick_look_macos;
#[doc(hidden)] pub mod trash;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod windows_shell;

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
use freedesktop::{dispatch_native, dispatch_open_with_native};
#[cfg(target_os = "macos")]
use macos::{dispatch_native, dispatch_open_with_native};
#[cfg(target_os = "windows")]
use windows_shell::{dispatch_native, dispatch_open_with_native};

#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos"))]
#[allow(unused_imports)] use macos::build_macos_file_url;
#[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
#[allow(unused_imports)] use windows_shell::build_shell_execute_info;

pub use rune_el::open_path::{
    OpenPathError, OpenWithRequest, PathAction, PathRequest, TrashError, TrashFailure, TrashRequest,
};
use rune_el::open_path::TrashReply;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use rune_el::open_path::check_for_platform;
use rune_el::open_path::{
    OpenWithReply, QUICK_LOOK_SUPPORTED_PLATFORM, SUPPORTED_PLATFORM, check_quick_look_path,
    make_open_with_request, make_request,
};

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
    rune_host::app::ensure_host_hooks();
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
    rune_host::app::ensure_host_hooks();
    dispatch_path_for_platform(
        path.as_ref(),
        PathAction::Reveal,
        SUPPORTED_PLATFORM,
        headless(),
        dispatch_native,
    )
}

/// Preview a local file or folder in macOS Quick Look (`QLPreviewPanel`) without a [`crate::Tx`],
/// for windowless app-half services and background worker callers.
///
/// Validates `path` syntactically on every target (`Empty`, embedded NUL -> `Invalid`). Under
/// headless runs, tests, and offscreen dialog suppression, this validates `path` and returns
/// `Ok(())` on every platform without opening Quick Look. On live non-macOS targets it returns
/// `Err(OpenPathError::Unsupported)`. On live macOS it resolves and `stat`s `path` on the shared
/// `rune-open-path` worker thread, then lazily loads `QuickLookUI.framework` and presents
/// `QLPreviewPanel` on the main queue. When a [`crate::Tx`] is available, prefer
/// [`crate::Tx::quick_look_path`] so headless runtimes record requests for
/// [`crate::Runtime::take_quick_look_requests`].
pub fn quick_look_path(path: impl AsRef<Path>) -> Result<(), OpenPathError> {
    rune_host::app::ensure_host_hooks();
    dispatch_quick_look_for_platform(
        path.as_ref(),
        QUICK_LOOK_SUPPORTED_PLATFORM,
        headless(),
        dispatch_quick_look_native,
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
    rune_host::app::ensure_host_hooks();
    let mut iter = paths.into_iter();
    let mut next = || iter.next().map(|p| p.as_ref().to_path_buf());
    dispatch_open_with_for_platform(
        application.as_ref(),
        &mut next,
        SUPPORTED_PLATFORM,
        headless(),
        |request| dispatch_open_with_native(request, None),
    )
}

#[doc(hidden)] pub fn headless() -> bool {
    cfg!(any(test, feature = "test-hooks"))
        || crate::credentials::headless_runtime_noted()
        || crate::credentials::any_scoped_headless_active()
        || crate::app::headless_run().is_some()
        || crate::app::is_headless()
        || crate::compose::offscreen_dialogs_suppressed()
}


#[doc(hidden)] pub fn dispatch_path_for_platform(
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


#[doc(hidden)] pub fn dispatch_open_with_for_platform(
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


#[doc(hidden)] pub fn dispatch_quick_look_for_platform(
    path: &Path,
    supported: bool,
    is_headless: bool,
    launch: impl FnOnce(PathBuf) -> Result<(), OpenPathError>,
) -> Result<(), OpenPathError> {
    let validated = check_quick_look_path(path)?;
    if is_headless {
        return Ok(());
    }
    if !supported {
        return Err(OpenPathError::Unsupported);
    }
    launch(validated)
}

#[inline]
#[doc(hidden)] pub fn dispatch_quick_look_native(path: PathBuf) -> Result<(), OpenPathError> {
    #[cfg(target_os = "macos")]
    {
        macos::dispatch_quick_look_native(path)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        Err(OpenPathError::Unsupported)
    }
}

#[inline]
#[doc(hidden)] pub fn dispatch_path_native(request: PathRequest) -> Result<(), OpenPathError> {
    dispatch_native(request)
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[inline]
#[doc(hidden)] pub fn dispatch_path_native_with_token(
    request: PathRequest,
    activation_token: Option<&str>,
) -> Result<(), OpenPathError> {
    freedesktop::dispatch_native_with_token(
        request,
        activation_token.filter(|t| !t.is_empty()).map(str::to_owned),
    )
}

#[inline]
#[doc(hidden)] pub fn dispatch_open_with_path_native(
    request: OpenWithRequest,
    on_done: Option<OpenWithReply>,
) -> Result<(), OpenPathError> {
    dispatch_open_with_native(request, on_done)
}

/// Move one or more local files or folders to the OS Trash or Recycle Bin synchronously without a
/// [`crate::Tx`], for background worker threads and CLI callers.
///
/// Validates `paths` syntactically (`Empty`, embedded NUL -> `Invalid`, web/mobile ->
/// `Unsupported`), attempts every path in the batch, and never falls back to permanent deletion.
/// Under headless runs, tests, and offscreen dialog suppression, this validates and returns
/// `Ok(())` without touching disk. When a [`crate::Tx`] is available, prefer
/// [`crate::Tx::trash_paths`] so the move runs off the UI thread and headless runtimes capture
/// requests for [`crate::Runtime::take_trash_requests`].
pub fn trash_paths(
    paths: impl IntoIterator<Item = impl AsRef<Path>>,
) -> Result<(), TrashError> {
    rune_host::app::ensure_host_hooks();
    let mut iter = paths.into_iter();
    let mut next = || iter.next().map(|p| p.as_ref().to_path_buf());
    trash::dispatch_trash_for_platform(
        &mut next,
        SUPPORTED_PLATFORM,
        headless(),
        trash::trash_paths_sync,
    )
}

#[inline]
#[doc(hidden)] pub fn dispatch_trash_paths_native(
    paths: Vec<PathBuf>,
    reply: TrashReply,
) -> Result<(), TrashError> {
    if headless() {
        reply.send(Ok(()));
        return Ok(());
    }
    trash::dispatch_native(paths, reply)
}

/// Encodes an absolute Unix path's raw bytes as an RFC 8089 `file://` URI for
/// `org.freedesktop.FileManager1.ShowItems`. Returns `None` if `bytes` is empty, does not
/// start with `/`, or contains an interior NUL byte.
#[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))), test, feature = "test-hooks"))]
#[doc(hidden)] pub fn percent_encode_path_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() + 16);
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            write!(out, "%{b:02X}").ok();
        }
    }
    out
}

#[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "dbus"), test, feature = "test-hooks"))]
#[doc(hidden)] pub fn file_uri_from_bytes(bytes: &[u8]) -> Option<String> {
    if !bytes.starts_with(b"/") || bytes.contains(&0) {
        return None;
    }
    let encoded = percent_encode_path_bytes(bytes);
    let mut out = String::with_capacity("file://".len() + encoded.len());
    out.push_str("file://");
    out.push_str(&encoded);
    Some(out)
}

/// The directory to open with `xdg-open` when `reveal_path` falls back without `FileManager1`
/// or the `OpenURI` portal.
#[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))), test, feature = "test-hooks"))]
#[doc(hidden)] pub fn reveal_fallback_target(path: &Path) -> PathBuf {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        Some(_) => PathBuf::from("."),
        None => path.to_path_buf(),
    }
}

/// Guards a path passed to `xdg-open` so it never starts with `-` (which `xdg-open` parses as
/// an option flag and cannot escape with `--`).
#[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))), test, feature = "test-hooks"))]
#[doc(hidden)] pub fn xdg_open_arg(path: &Path) -> OsString {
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

/// Builds the `xdg-open` child command for `path`, guarding a leading `-` and forwarding an
/// optional Wayland `XDG_ACTIVATION_TOKEN` solely on the child process environment.
#[cfg(any(
    all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))),
    all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")),
))]
#[doc(hidden)] pub fn build_xdg_open_path_command(
    path: &Path,
    activation_token: Option<&str>,
) -> std::process::Command {
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(xdg_open_arg(path))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    crate::open_url::wayland::apply_xdg_activation_env(&mut cmd, activation_token);
    cmd
}

/// Returns the `StartupId` argument passed to `org.freedesktop.FileManager1.ShowItems`: the
/// non-empty Wayland `xdg_activation_v1` token when present, or `""` otherwise.
#[cfg(any(
    all(target_os = "linux", feature = "dbus"),
    all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")),
))]
#[inline]
#[doc(hidden)] pub fn file_manager_startup_id(activation_token: Option<&str>) -> &str {
    activation_token.filter(|t| !t.is_empty()).unwrap_or("")
}

/// Explicit NUL-terminated UTF-16 `"open"` verb passed to `ShellExecuteExW` (matching downstream
/// safe-launch policy) so Windows never invokes arbitrary non-open default Shell verbs such as
/// `runas`, `install`, `print`, or `edit`. File types without a registered `"open"` verb (such as
/// `.ttf`, `.otf`, `.iso`, or `.icc`) return `ERROR_NO_ASSOCIATION` instead of running a custom
/// default verb.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub static WINDOWS_OPEN_VERB: [u16; 5] = [b'o' as u16, b'p' as u16, b'e' as u16, b'n' as u16, 0];

/// Converts UTF-16 path units for Windows Shell APIs (`ShellExecuteExW`, `ILCreateFromPathW`):
/// strips `\\?\` from drive paths, turns `\\?\UNC\` into `\\`, normalizes `/` to `\`,
/// and appends a terminating NUL.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn windows_shell_wide_from_units(units: &[u16]) -> Vec<u16> {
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
    test, feature = "test-hooks",
))]
#[doc(hidden)] pub fn resolve_path(path: &Path) -> PathBuf {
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
    test, feature = "test-hooks",
))]
#[doc(hidden)] pub fn has_path_separator(path: &Path) -> bool {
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
    test, feature = "test-hooks",
))]
#[doc(hidden)] pub fn resolve_application_path(application: &Path) -> PathBuf {
    if has_path_separator(application) {
        resolve_path(application)
    } else {
        application.to_path_buf()
    }
}

#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn is_macos_app_bundle_extension(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
}

/// Returns the resolved `.app` bundle directory path when `application` has a `.app` extension
/// and exists on disk as a directory; otherwise returns `None` so callers fall through to
/// executable `Command::new` (`PATH` lookup or direct path) without ever invoking `open -a`.
#[cfg(any(target_os = "macos", all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
#[doc(hidden)] pub fn macos_app_bundle_dir(application: &Path) -> Option<PathBuf> {
    if !is_macos_app_bundle_extension(application) {
        return None;
    }
    let resolved = resolve_path(application);
    std::fs::metadata(&resolved).is_ok_and(|m| m.is_dir()).then_some(resolved)
}

/// Builds the direct-executable argument vector: `args_before`, resolved `paths`, `args_after`.
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android"))),
    test, feature = "test-hooks",
))]
#[doc(hidden)] pub fn build_open_with_argv(request: &OpenWithRequest) -> Vec<OsString> {
    let mut argv =
        Vec::with_capacity(request.args_before.len() + request.paths.len() + request.args_after.len());
    argv.extend(request.args_before.iter().cloned());
    argv.extend(request.paths.iter().map(|p| resolve_path(p).into_os_string()));
    argv.extend(request.args_after.iter().cloned());
    argv
}

/// Spawns an executable with ordered arguments, resolved target paths, detached stdio, and a
/// guaranteed reaper thread.
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android"))),
))]
#[doc(hidden)] pub fn spawn_application(request: &OpenWithRequest) -> Result<(), OpenPathError> {
    let resolved_app = resolve_application_path(&request.application);
    let argv = build_open_with_argv(request);
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), OpenPathError>>(1);
    // Spawn the reaper thread first so `Command::spawn` is always paired with a guaranteed
    // `child.wait()` and never leaves a zombie if thread creation fails.
    std::thread::Builder::new()
        .name("rune-open-with-reap".into())
        .spawn(move || {
            match std::process::Command::new(&resolved_app)
                .args(&argv)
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
#[doc(hidden)] pub fn dispatch_native(_: PathRequest) -> Result<(), OpenPathError> {
    Err(OpenPathError::Unsupported)
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android"))),
)))]
#[doc(hidden)] pub fn dispatch_open_with_native(
    _: OpenWithRequest,
    _: Option<OpenWithReply>,
) -> Result<(), OpenPathError> {
    Err(OpenPathError::Unsupported)
}

/// First AppKit action issued on macOS `QLPreviewPanel` after staging `CURRENT_URL`.
///
/// `QLPreviewPanel.updateController` is a no-op while `isVisible == NO`, so a hidden panel must
/// be ordered front first so AppKit walks the responder chain (`acceptsPreviewPanelControl:` ->
/// `beginPreviewPanelControl:`). An already-visible panel calls `updateController` first so an
/// active foreign controller is not disturbed.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuickLookAcquire {
    UpdateController,
    MakeKeyAndOrderFront,
}

#[cfg(any(target_os = "macos", test))]
#[inline]
const fn quick_look_acquire(was_visible: bool) -> QuickLookAcquire {
    if was_visible {
        QuickLookAcquire::UpdateController
    } else {
        QuickLookAcquire::MakeKeyAndOrderFront
    }
}

/// Follow-up action after inspecting macOS `QLPreviewPanel` ownership post-negotiation.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuickLookPostAcquire {
    /// Rune owns the panel (`accepted && dataSource == ds_ptr`). Reload and reset item index to 0;
    /// bring the panel to front only when it was already visible (hidden panels were just ordered
    /// front by `QuickLookAcquire::MakeKeyAndOrderFront`).
    Show { bring_to_front: bool },
    /// Ownership was not granted to Rune. When `order_out` is true, reverse the
    /// `makeKeyAndOrderFront:` issued on a previously hidden panel so no stray panel stays open.
    Reject { order_out: bool, reason: &'static str },
}

#[cfg(any(target_os = "macos", test))]
#[inline]
const fn quick_look_post_acquire(
    was_visible: bool,
    accepted: bool,
    matches_data_source: bool,
    has_data_source: bool,
    has_controller: bool,
) -> QuickLookPostAcquire {
    if accepted && matches_data_source {
        QuickLookPostAcquire::Show { bring_to_front: was_visible }
    } else {
        let reason = if has_data_source && !matches_data_source {
            "QLPreviewPanel is owned by another controller's data source"
        } else if has_controller {
            "QLPreviewPanel is owned by another controller"
        } else {
            "QLPreviewPanel did not accept Rune as controller"
        };
        QuickLookPostAcquire::Reject { order_out: !was_visible, reason }
    }
}

#[cfg(test)]
mod quick_look_plan_tests {
    use super::{
        QuickLookAcquire, QuickLookPostAcquire, quick_look_acquire, quick_look_post_acquire,
    };

    #[test]
    fn quick_look_negotiation_handles_hidden_visible_reject_and_reopen() {
        // Hidden (first open or after close): order front first, then reload without re-ordering.
        assert_eq!(quick_look_acquire(false), QuickLookAcquire::MakeKeyAndOrderFront);
        assert_eq!(
            quick_look_post_acquire(false, true, true, true, true),
            QuickLookPostAcquire::Show { bring_to_front: false },
        );

        // Hidden + rejected: always order out so no stray panel stays on screen.
        assert_eq!(
            quick_look_post_acquire(false, false, false, false, false),
            QuickLookPostAcquire::Reject {
                order_out: true,
                reason: "QLPreviewPanel did not accept Rune as controller",
            },
        );
        assert_eq!(
            quick_look_post_acquire(false, false, false, true, true),
            QuickLookPostAcquire::Reject {
                order_out: true,
                reason: "QLPreviewPanel is owned by another controller's data source",
            },
        );
        assert_eq!(
            quick_look_post_acquire(false, false, false, false, true),
            QuickLookPostAcquire::Reject {
                order_out: true,
                reason: "QLPreviewPanel is owned by another controller",
            },
        );
        // Stale Rune dataSource without active acceptance reports generic non-acceptance.
        assert_eq!(
            quick_look_post_acquire(false, false, true, true, false),
            QuickLookPostAcquire::Reject {
                order_out: true,
                reason: "QLPreviewPanel did not accept Rune as controller",
            },
        );

        // Already visible + Rune owns it: updateController first, then reload + bring to front.
        assert_eq!(quick_look_acquire(true), QuickLookAcquire::UpdateController);
        assert_eq!(
            quick_look_post_acquire(true, true, true, true, true),
            QuickLookPostAcquire::Show { bring_to_front: true },
        );

        // Already visible + rejected: never order out an existing panel.
        for (accepted, matches_ds, has_ds, has_ctrl, expected_reason) in [
            (false, false, true, true, "QLPreviewPanel is owned by another controller's data source"),
            (true, false, true, true, "QLPreviewPanel is owned by another controller's data source"),
            (false, false, false, true, "QLPreviewPanel is owned by another controller"),
            (false, false, false, false, "QLPreviewPanel did not accept Rune as controller"),
        ] {
            assert_eq!(
                quick_look_post_acquire(true, accepted, matches_ds, has_ds, has_ctrl),
                QuickLookPostAcquire::Reject { order_out: false, reason: expected_reason },
            );
        }

        // Repeat open after close returns to the hidden acquire path.
        assert_eq!(quick_look_acquire(false), QuickLookAcquire::MakeKeyAndOrderFront);
        assert_eq!(
            quick_look_post_acquire(false, true, true, true, true),
            QuickLookPostAcquire::Show { bring_to_front: false },
        );
    }
}
