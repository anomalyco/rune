//! Lazy `OnceLock` hook table and shared POD/callback aliases decoupling `crate::app` (and
//! `crate::window` / `crate::overlay`) from desktop-shell modules (`power`, `spotlight`,
//! `desktop_pointer`, `session_lock`, `open_url`, `share`, `system_material`, `jump_list`,
//! `clipboard`, `shortcuts`, and `native_menu`).
//!
//! `PowerEvent`, `LaunchArgs`, `SharedContent`, `MaterialFrame`, `SessionLockEvent`,
//! `SessionLockHandle`, `MenuError`, `JumpItem`, `JumpList`, the callback type aliases, the four
//! `AppHandle` URL-scheme futures, and the type-erased `MenusHub` / `MenuGuard` / `ShortcutsHub` /
//! `ShortcutsCore` / `ShortcutsGuard` handles live here (re-exported verbatim from their original
//! shell modules so callers and public API stay unchanged). While `app` and the shell modules live
//! in the same crate, the first call invokes the lazy initializer installed via
//! [`register_bootstrap`] (falling back to `crate::ensure_el_hooks()` on targets without a pre-main
//! constructor or when called before one runs); once `rune-shell` splits out above `rune-host`, the
//! facade installs the bootstrap callback (or calls [`register`] directly, or leaves the table
//! unregistered for lean builds).

#![forbid(unsafe_code)]

use std::any::Any;
use std::borrow::Cow;
use std::ffi::OsString;
use std::future::Future;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

#[allow(unused_imports)]
#[doc(hidden)] pub use rune_el::open_url::Link;
use rune_el::open_url::scheme::{
    Slot, UrlSchemeError, UrlSchemeRestore, UrlSchemeRestoreToken, UrlSchemeStatus, poll_slot,
};
use rune_el::runtime_pods::system_material::MaterialDraw;
#[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
use rune_el::shortcuts::PhysicalKeyCode;
#[cfg(any(test, feature = "test-hooks"))]
use rune_el::shortcuts::ShortcutModifier;
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_el::shortcuts::us_char;
use rune_el::shortcuts::{
    GlobalShortcutEvent, Shortcut, ShortcutError, ShortcutId, ShortcutPhase, Trigger,
};
use rune_transfer::file_handle::FileHandle;

use super::Shared;
use crate::runtime::{RuntimeCore, Waker};
use crate::window::desktop_pointer_types::{
    DesktopPointerError, DesktopPointerEvent, DesktopPointerSubscription,
};

/// System power, screen-lock, and user-session transitions delivered to
/// [`App::on_power`](crate::App::on_power) and [`WindowSpec::on_power`](crate::WindowSpec::on_power).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PowerEvent {
    /// The machine is about to enter sleep or suspend.
    WillSleep,
    /// The machine resumed from sleep or suspend.
    ///
    /// `user` is `true` when the wake is interactive (displays awake or user-initiated resume),
    /// and `false` for an automatic background ("dark") wake such as macOS Power Nap before
    /// displays wake or Windows `PBT_APMRESUMEAUTOMATIC` without user presence.
    DidWake { user: bool },
    /// The user's screen or session was locked.
    ScreenLocked,
    /// The user's screen or session was unlocked.
    ScreenUnlocked,
    /// The user's console session became active (for example, returning via Fast User Switching).
    ///
    /// Emitted on macOS via `NSWorkspaceSessionDidBecomeActiveNotification`. Windows and Linux
    /// do not currently emit this event; headless scripts deliver it with
    /// `{"power": "session-active"}`.
    SessionActive,
    /// The user's console session resigned active status (for example, switching away via Fast
    /// User Switching).
    ///
    /// Emitted on macOS via `NSWorkspaceSessionDidResignActiveNotification`. Windows and Linux
    /// do not currently emit this event; headless scripts deliver it with
    /// `{"power": "session-inactive"}`.
    SessionInactive,
}

/// Command-line arguments and working directory forwarded from a secondary launch by
/// [`single_instance`](crate::single_instance) to [`App::on_open_args`](crate::App::on_open_args).
///
/// `args` holds every argument after the executable name (`argv[1..]`) as raw [`OsString`]s,
/// preserving non-UTF-8 Unix filenames and arbitrary flags verbatim. `cwd` holds the secondary
/// process's working directory when available, so relative paths in `args` can be resolved against
/// the caller's directory rather than the primary process's.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LaunchArgs {
    /// Raw command-line arguments after the executable name (`argv[1..]`).
    pub args: Vec<OsString>,
    /// The invoking process's working directory, when known.
    pub cwd: Option<PathBuf>,
}

impl LaunchArgs {
    /// Builds a [`LaunchArgs`] payload from raw arguments and an optional working directory.
    pub fn new(args: Vec<OsString>, cwd: Option<PathBuf>) -> Self {
        Self { args, cwd }
    }

    /// Raw command-line arguments after the executable name (`argv[1..]`).
    pub fn args(&self) -> &[OsString] {
        &self.args
    }

    /// The invoking process's working directory, when known.
    pub fn cwd(&self) -> Option<&Path> {
        self.cwd.as_deref()
    }
}

/// Content shared into the app from another app (for example via Android's `Intent.ACTION_SEND` or
/// `Intent.ACTION_SEND_MULTIPLE`), delivered to [`App::on_share`](crate::App::on_share).
///
/// Incoming payloads come from outside the app; validate text, MIME types, and files before acting.
/// Read [`files`](Self::files) on a worker thread or with async
/// [`FileHandle::read`](crate::FileHandle::read) /
/// [`FileHandle::read_range`](crate::FileHandle::read_range), never blocking the UI thread.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct SharedContent {
    /// Plain text shared with the app (`Intent.EXTRA_TEXT` on Android).
    pub text: Option<String>,
    /// Optional subject or title (`Intent.EXTRA_SUBJECT` on Android).
    pub subject: Option<String>,
    /// Optional HTML representation (`Intent.EXTRA_HTML_TEXT` on Android).
    pub html: Option<String>,
    /// Shared files or streams (`Intent.EXTRA_STREAM` and `ClipData` URIs on Android), backed on
    /// Android by read-only `content://` [`FileHandle`]s.
    pub files: Vec<FileHandle>,
    /// Top-level MIME type reported by the platform (`Intent.type` on Android), when known.
    pub mime: Option<String>,
}

impl SharedContent {
    /// Creates an empty [`SharedContent`] payload.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the shared plain text (empty strings clear it to `None`).
    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.text = non_empty(text.into());
        self
    }

    /// Sets the optional subject or title (empty strings clear it to `None`).
    pub fn with_subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = non_empty(subject.into());
        self
    }

    /// Sets the optional HTML representation (empty strings clear it to `None`).
    pub fn with_html(mut self, html: impl Into<String>) -> Self {
        self.html = non_empty(html.into());
        self
    }

    /// Sets the top-level MIME type (empty strings clear it to `None`).
    pub fn with_mime(mut self, mime: impl Into<String>) -> Self {
        self.mime = non_empty(mime.into());
        self
    }

    /// Appends one shared [`FileHandle`].
    pub fn with_file(mut self, file: FileHandle) -> Self {
        self.files.push(file);
        self
    }

    /// Appends multiple shared [`FileHandle`]s.
    pub fn with_files(mut self, files: impl IntoIterator<Item = FileHandle>) -> Self {
        self.files.extend(files);
        self
    }

    /// Returns `true` when no non-empty text, subject, HTML, or file is present.
    pub fn is_empty(&self) -> bool {
        self.text.as_deref().is_none_or(str::is_empty)
            && self.subject.as_deref().is_none_or(str::is_empty)
            && self.html.as_deref().is_none_or(str::is_empty)
            && self.files.is_empty()
    }
}

fn non_empty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

const _: fn() = || {
    fn assert_send_sync_clone<T: Send + Sync + Clone>() {}
    assert_send_sync_clone::<SharedContent>();
};

/// One presented frame's [`MaterialDraw`]s and the window scale they are measured at, as
/// [`OverlaySpec::on_materials`](crate::OverlaySpec::on_materials) hears it.
#[derive(Clone, Copy, Debug)]
pub struct MaterialFrame<'a> {
    draws: &'a [MaterialDraw],
    scale: f32,
}

impl<'a> MaterialFrame<'a> {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn new(draws: &'a [MaterialDraw], scale: f32) -> Self {
        Self { draws, scale }
    }

    /// The frame's material elements in paint order, in physical pixels; empty when none are
    /// visible.
    pub fn draws(&self) -> &'a [MaterialDraw] {
        self.draws
    }

    /// Physical pixels per window point (the window's scale, before the view's zoom).
    pub fn scale(&self) -> f32 {
        self.scale
    }
}

/// Core Animation `zPosition` for the drawn UI layer (`CAMetalLayer` on Metal or
/// `CoreAnimationSink`'s `CALayer` on CPU) so it always composites above `RuneMaterialHost`
/// (`0.0`) and below `DotCycleLayers` (`1.5`) and `RuneNativeViewHost` (`2.0`).
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub const CONTENT_LAYER_Z_POSITION: f64 = 1.0;

/// How the shell hosts materials, from `RUNE_SYSTEM_MATERIAL`: unset for native views synced
/// with the drawable; `legacy` forces the pre-26 `NSVisualEffectView` path; `unsynced` moves
/// native views outside the drawable's transaction (to compare); `off` draws the fallback.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum MaterialMode {
    #[default]
    Synced,
    Legacy,
    Unsynced,
    Off,
}

#[allow(dead_code)]
impl MaterialMode {
    #[doc(hidden)] pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("legacy") => Self::Legacy,
            Some("unsynced") => Self::Unsynced,
            Some("off" | "0") => Self::Off,
            _ => Self::Synced,
        }
    }

    #[doc(hidden)] pub fn from_env() -> Self {
        Self::parse(rune_core::env::var("RUNE_SYSTEM_MATERIAL").as_deref())
    }
}

#[allow(dead_code)]
mod external_link {
    use std::collections::VecDeque;
    use std::time::Duration;

    use crate::machine::{Attempt, Seq};
    use crate::time::Instant;

    /// Bounded wait for `xdg_activation_token_v1.done` before falling back to `xdg-open` without
    /// a token.
    #[doc(hidden)] pub const EXTERNAL_TOKEN_TIMEOUT: Duration = Duration::from_millis(500);

    /// Maximum concurrent in-flight `xdg_activation_token_v1` requests for external links per
    /// window.
    #[doc(hidden)] pub const MAX_IN_FLIGHT: usize = 16;

    #[doc(hidden)] pub struct PendingLink<T> {
        attempt: Attempt,
        deadline: Instant,
        link: T,
    }

    /// Pure state machine tracking in-flight Wayland `xdg_activation_token_v1` requests for
    /// external links opened from one window.
    #[doc(hidden)] pub struct ExternalLinkQueue<T> {
        seq: Seq,
        pending: VecDeque<PendingLink<T>>,
    }

    impl<T> Default for ExternalLinkQueue<T> {
        fn default() -> Self {
            Self {
                seq: Seq::default(),
                pending: VecDeque::new(),
            }
        }
    }

    /// Inputs driving [`ExternalLinkQueue::step`].
    #[doc(hidden)] pub enum ExternalLinkEvent<T> {
        Enqueue {
            link: T,
            can_request_token: bool,
            now: Instant,
        },
        TokenStartFailed {
            attempt: Attempt,
        },
        TokenDone {
            attempt: Attempt,
            token: String,
        },
        Tick {
            now: Instant,
        },
        FlushAll,
    }

    /// Side effects emitted by [`ExternalLinkQueue::step`] in execution order.
    #[derive(Debug, PartialEq, Eq)]
    #[doc(hidden)] pub enum ExternalLinkEffect<T> {
        RequestToken { attempt: Attempt },
        DestroyToken { attempt: Attempt },
        Launch { link: T, token: Option<String> },
    }

    impl<T> ExternalLinkQueue<T> {
        #[doc(hidden)] pub fn has_pending(&self) -> bool {
            !self.pending.is_empty()
        }

        #[cfg(any(test, feature = "test-hooks"))]
        #[doc(hidden)] pub fn len(&self) -> usize {
            self.pending.len()
        }

        #[doc(hidden)] pub fn deadline(&self) -> Option<Instant> {
            self.pending.iter().map(|entry| entry.deadline).min()
        }

        #[rustfmt::skip]
        #[doc(hidden)] pub fn step(&mut self, event: ExternalLinkEvent<T>) -> Vec<ExternalLinkEffect<T>> {
            let mut effects = Vec::new();
            match event {
                ExternalLinkEvent::Enqueue { link, can_request_token, now } => {
                    if can_request_token && self.pending.len() < MAX_IN_FLIGHT {
                        let attempt = self.seq.next();
                        self.pending.push_back(PendingLink { attempt, deadline: now + EXTERNAL_TOKEN_TIMEOUT, link });
                        effects.push(ExternalLinkEffect::RequestToken { attempt });
                    } else {
                        effects.push(ExternalLinkEffect::Launch { link, token: None });
                    }
                }
                ExternalLinkEvent::TokenStartFailed { attempt } => {
                    if let Some(pos) = self.pending.iter().position(|e| e.attempt == attempt)
                        && let Some(entry) = self.pending.remove(pos)
                    {
                        effects.push(ExternalLinkEffect::DestroyToken { attempt });
                        effects.push(ExternalLinkEffect::Launch { link: entry.link, token: None });
                    }
                }
                ExternalLinkEvent::TokenDone { attempt, token } => {
                    if let Some(pos) = self.pending.iter().position(|e| e.attempt == attempt)
                        && let Some(entry) = self.pending.remove(pos)
                    {
                        effects.push(ExternalLinkEffect::DestroyToken { attempt });
                        effects.push(ExternalLinkEffect::Launch {
                            link: entry.link,
                            token: (!token.is_empty()).then_some(token),
                        });
                    }
                }
                ExternalLinkEvent::Tick { now } => {
                    while self.pending.front().is_some_and(|e| e.deadline <= now)
                        && let Some(entry) = self.pending.pop_front()
                    {
                        effects.push(ExternalLinkEffect::DestroyToken { attempt: entry.attempt });
                        effects.push(ExternalLinkEffect::Launch { link: entry.link, token: None });
                    }
                    let mut i = 1;
                    while i < self.pending.len() {
                        if self.pending[i].deadline <= now
                            && let Some(entry) = self.pending.remove(i)
                        {
                            effects.push(ExternalLinkEffect::DestroyToken { attempt: entry.attempt });
                            effects.push(ExternalLinkEffect::Launch { link: entry.link, token: None });
                        } else {
                            i += 1;
                        }
                    }
                }
                ExternalLinkEvent::FlushAll => {
                    for entry in self.pending.drain(..) {
                        effects.push(ExternalLinkEffect::DestroyToken { attempt: entry.attempt });
                        effects.push(ExternalLinkEffect::Launch { link: entry.link, token: None });
                    }
                }
            }
            effects
        }
    }
}

#[allow(unused_imports)]
#[doc(hidden)] pub use external_link::{
    EXTERNAL_TOKEN_TIMEOUT, ExternalLinkEffect, ExternalLinkEvent, ExternalLinkQueue, MAX_IN_FLIGHT,
};

/// Lifecycle events delivered to the callback passed to
/// [`AppHandle::lock_session`](crate::AppHandle::lock_session).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionLockEvent {
    /// The compositor confirmed the session is locked (`ext_session_lock_v1.locked`).
    ///
    /// Normal windows are hidden and only lock surfaces created for this lock are shown.
    /// Watch [`App::on_displays`](crate::App::on_displays) to create lock overlays for any
    /// output hot-plugged while locked.
    Locked,
    /// The compositor processed `ext_session_lock_v1.unlock_and_destroy` and answered the
    /// follow-up `wl_display.sync` roundtrip; it is now safe to close lock surfaces or exit.
    Unlocked,
    /// The compositor rejected or ended the lock (`ext_session_lock_v1.finished`).
    ///
    /// Before [`Self::Locked`] this means the lock was refused. After [`Self::Locked`] Rune
    /// answers with `ext_session_lock_v1.unlock_and_destroy` as required by the protocol, and the
    /// session is unlocked.
    Finished,
    /// The Wayland display connection failed while this lock was being requested, held, or
    /// released, or was already lost when the lock was requested.
    ///
    /// Per `ext_session_lock_v1`, the compositor keeps a held lock when its client disconnects, so
    /// the session may still be locked and this process can no longer change its state.
    /// [`SessionLockHandle::is_locked`] becomes `false`; a lock screen that must fail closed
    /// should keep its record of the lock on `ConnectionLost` instead of treating the session as
    /// unlocked.
    ConnectionLost,
    /// Session locking is unavailable on this platform or compositor (for example off Wayland or
    /// when the compositor does not advertise `ext_session_lock_manager_v1`), or another session
    /// lock is already active in this app.
    Unsupported(String),
}

/// Shared lock-state cell backing [`SessionLockHandle`].
#[derive(Default)]
#[doc(hidden)] pub struct HandleState {
    locked: AtomicBool,
}

impl HandleState {
    #[cfg_attr(
        not(any(
            test, feature = "test-hooks",
            all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )
        )),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn set_locked(&self, locked: bool) {
        self.locked.store(locked, Ordering::Release);
    }

    #[doc(hidden)] pub fn is_locked(&self) -> bool {
        self.locked.load(Ordering::Acquire)
    }
}

/// Handle returned by [`AppHandle::lock_session`](crate::AppHandle::lock_session).
///
/// Dropping this handle **never** unlocks the session; only an explicit [`Self::unlock`] or
/// [`AppHandle::unlock_session`](crate::AppHandle::unlock_session) unlocks once
/// [`SessionLockEvent::Locked`] has been received.
#[derive(Clone)]
pub struct SessionLockHandle {
    state: Arc<HandleState>,
}

impl SessionLockHandle {
    #[cfg_attr(any(target_arch = "wasm32", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn new(state: Arc<HandleState>) -> Self {
        Self { state }
    }

    /// Returns a disconnected handle whose [`Self::is_locked`] is always `false`.
    #[doc(hidden)] pub fn disconnected() -> Self {
        Self {
            state: Arc::new(HandleState::default()),
        }
    }

    /// True while this lock attempt has been confirmed [`SessionLockEvent::Locked`] by the
    /// compositor and has not yet ended or started unlocking.
    #[inline]
    pub fn is_locked(&self) -> bool {
        self.state.is_locked()
    }

    /// Requests unlocking the session for this lock handle.
    ///
    /// Has effect only while this lock is actively held (`Locked`); an old handle from a
    /// previous lock cycle cannot unlock a later lock, and calling unlock before
    /// [`SessionLockEvent::Locked`] is ignored.
    pub fn unlock(&self) {
        #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
        session_lock_push_unlock_target(Some(Arc::clone(&self.state)));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuError {
    Unsupported,
    NotRunning,
    InUse,
    Invalid(String),
    UnknownItem(String),
    AmbiguousTitle(String),
    Disabled(String),
    Backend(String),
}

impl std::fmt::Display for MenuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => f.write_str("native menus are unsupported on this platform"),
            Self::NotRunning => f.write_str("the menu's app is not running"),
            Self::InUse => f.write_str("another Rune app owns the native menu"),
            Self::Invalid(message) => write!(f, "invalid menu: {message}"),
            Self::UnknownItem(item) => write!(f, "unknown menu item: {item}"),
            Self::AmbiguousTitle(item) => write!(f, "ambiguous menu title: {item}; use its id"),
            Self::Disabled(item) => write!(f, "menu item is disabled: {item}"),
            Self::Backend(message) => write!(f, "native menu: {message}"),
        }
    }
}

impl std::error::Error for MenuError {}

/// One entry: a title, and the single argument the app starts with when it's picked.
#[cfg(feature = "desktop-shell")]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct JumpItem {
    #[doc(hidden)] pub title: String,
    #[doc(hidden)] pub argument: String,
    #[doc(hidden)] pub description: String,
}

#[cfg(feature = "desktop-shell")]
impl JumpItem {
    pub fn new(title: impl Into<String>, argument: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            argument: argument.into(),
            description: String::new(),
        }
    }

    /// The tooltip over the entry.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }
}

/// Tasks first, then each category under its name.
#[cfg(feature = "desktop-shell")]
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct JumpList {
    #[doc(hidden)] pub tasks: Vec<JumpItem>,
    #[doc(hidden)] pub categories: Vec<(String, Vec<JumpItem>)>,
    #[doc(hidden)] pub lead: Option<String>,
}

#[cfg(feature = "desktop-shell")]
impl JumpList {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn task(mut self, item: JumpItem) -> Self {
        self.tasks.push(item);
        self
    }

    /// One argument every entry starts the app with before its own (Windows): a run's own data
    /// folder, so a pick reaches that run and not the app's usual profile.
    pub fn lead(mut self, argument: impl Into<String>) -> Self {
        self.lead = Some(argument.into());
        self
    }

    /// A category of entries under `name`; an empty one isn't shown.
    pub fn category(mut self, name: impl Into<String>, items: Vec<JumpItem>) -> Self {
        if !items.is_empty() {
            self.categories.push((name.into(), items));
        }
        self
    }
}

/// [`App::on_power`](crate::App::on_power)'s hook signature.
#[doc(hidden)] pub type OnPower<S> = fn(&mut S, PowerEvent, &mut crate::Tx);

/// [`App::on_spotlight_open`](crate::App::on_spotlight_open)'s hook.
#[doc(hidden)] pub type OnSpotlightOpen<S> = Box<dyn Fn(&mut S, String, &mut crate::Tx)>;

/// [`App::on_clipboard_change`](crate::App::on_clipboard_change)'s UI-thread hook signature.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub type OnClipboardChange<S> = fn(&mut S, &mut crate::Tx);

/// [`App::on_open_url`](crate::App::on_open_url)'s hook.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub type OnOpenUrl<S> = fn(&mut S, &str, &mut crate::Tx);

/// [`App::on_open_files`](crate::App::on_open_files)'s hook.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub type OnOpenFiles<S> = fn(&mut S, &[PathBuf], &mut crate::Tx);

/// [`App::on_open_args`](crate::App::on_open_args)'s hook.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub type OnOpenArgs<S> = Box<dyn Fn(&mut S, LaunchArgs, &mut crate::Tx)>;

/// [`App::on_share`](crate::App::on_share)'s incoming-content hook signature.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub type OnShare<S> = Box<dyn Fn(&mut S, SharedContent, &mut crate::Tx)>;

/// The answer to [`AppHandle::register_url_scheme`](crate::AppHandle::register_url_scheme).
/// Await it from any executor; it doesn't need the UI thread.
#[must_use = "the scheme is claimed either way; await this to learn whether it worked"]
pub struct RegisterUrlScheme {
    #[doc(hidden)] pub slot: Arc<Mutex<Slot<()>>>,
}

impl Future for RegisterUrlScheme {
    type Output = Result<(), UrlSchemeError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        poll_slot(&self.slot, cx)
    }
}

/// The answer to [`AppHandle::url_scheme_status`](crate::AppHandle::url_scheme_status).
/// Await it from any executor; it doesn't need the UI thread.
#[must_use = "await this to read the URL scheme's default-handler status"]
pub struct UrlSchemeStatusFuture {
    #[doc(hidden)] pub slot: Arc<Mutex<Slot<UrlSchemeStatus>>>,
}

impl Future for UrlSchemeStatusFuture {
    type Output = Result<UrlSchemeStatus, UrlSchemeError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        poll_slot(&self.slot, cx)
    }
}

/// The answer to [`AppHandle::claim_url_scheme`](crate::AppHandle::claim_url_scheme).
/// Await it from any executor; it doesn't need the UI thread.
#[must_use = "the scheme is claimed either way; await this to get the restore token or error"]
pub struct ClaimUrlScheme {
    #[doc(hidden)] pub slot: Arc<Mutex<Slot<UrlSchemeRestoreToken>>>,
}

impl Future for ClaimUrlScheme {
    type Output = Result<UrlSchemeRestoreToken, UrlSchemeError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        poll_slot(&self.slot, cx)
    }
}

/// The answer to [`AppHandle::restore_url_scheme`](crate::AppHandle::restore_url_scheme) and
/// [`AppHandle::unregister_url_scheme`](crate::AppHandle::unregister_url_scheme).
/// Await it from any executor; it doesn't need the UI thread.
#[must_use = "await this to learn whether the URL scheme handler was restored"]
pub struct RestoreUrlScheme {
    #[doc(hidden)] pub slot: Arc<Mutex<Slot<UrlSchemeRestore>>>,
}

impl Future for RestoreUrlScheme {
    type Output = Result<UrlSchemeRestore, UrlSchemeError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        poll_slot(&self.slot, cx)
    }
}

#[cfg(feature = "desktop-shell")]
#[doc(hidden)] pub type DesktopPointerCallback = Box<dyn FnMut(DesktopPointerEvent) + Send + 'static>;

/// Opaque thread-safe shell hub handle owned by [`MenusHub`] and [`ShortcutsHub`].
#[doc(hidden)] pub type ErasedShellCore = Arc<dyn Any + Send + Sync>;

/// Callback scheduling a stateless native-menu action (such as Playground's toggle item) onto an
/// app's UI update queue; the supplied closure validates on the UI thread that the menu revision
/// is still current and running before invoking the action.
#[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub type StatelessMenuFire = Arc<dyn Fn(Box<dyn FnOnce() -> bool + Send>) + Send + Sync>;

/// Lazily initialized, type-erased native-menu hub owned by [`Shared<S>`].
#[doc(hidden)] pub struct MenusHub<S: 'static> {
    core: OnceLock<ErasedShellCore>,
    hub: OnceLock<Box<dyn Any + Send + Sync>>,
    actions: OnceLock<Box<dyn Any + Send + Sync>>,
    _marker: PhantomData<fn(&mut S)>,
}

// Backing `native_menu::Hub` / `HubCore` guard all mutable state with `Mutex` and atomics,
// preserving the `UnwindSafe` / `RefUnwindSafe` auto-traits of `AppHandle<S>`.
impl<S: 'static> std::panic::UnwindSafe for MenusHub<S> {}
impl<S: 'static> std::panic::RefUnwindSafe for MenusHub<S> {}

impl<S: 'static> Default for MenusHub<S> {
    fn default() -> Self {
        Self {
            core: OnceLock::new(),
            hub: OnceLock::new(),
            actions: OnceLock::new(),
            _marker: PhantomData,
        }
    }
}

impl<S: 'static> MenusHub<S> {
    #[cfg(not(feature = "desktop-shell"))]
    #[doc(hidden)] pub fn from_core(core: ErasedShellCore) -> Self {
        let slot = OnceLock::new();
        slot.set(core).ok();
        Self {
            core: slot,
            hub: OnceLock::new(),
            actions: OnceLock::new(),
            _marker: PhantomData,
        }
    }

    #[doc(hidden)] pub fn get_or_init_hub<T: Send + Sync + 'static>(
        &self,
        init_core: impl FnOnce() -> ErasedShellCore,
        init_hub: impl FnOnce(&ErasedShellCore) -> T,
    ) -> &T {
        let core = self.core.get_or_init(init_core);
        self.hub
            .get_or_init(|| Box::new(init_hub(core)))
            .downcast_ref::<T>()
            .expect("MenusHub initialized with mismatched backing type")
    }

    #[doc(hidden)] pub fn core_or_init_with(
        &self,
        init_core: impl FnOnce() -> ErasedShellCore,
    ) -> &ErasedShellCore {
        self.core.get_or_init(init_core)
    }

    #[doc(hidden)] pub fn get_or_init_actions<T: Send + Sync + 'static>(
        &self,
        init: impl FnOnce() -> T,
    ) -> &T {
        self.actions
            .get_or_init(|| Box::new(init()))
            .downcast_ref::<T>()
            .expect("MenusHub actions initialized with mismatched backing type")
    }

    fn core_or_init(&self, hooks: &AppShellHooks) -> &ErasedShellCore {
        self.core.get_or_init(hooks.menu_new_core)
    }

    #[allow(dead_code)]
    #[doc(hidden)] pub fn sync_app_menu_title(&self, runtime_core: &mut RuntimeCore) -> bool {
        let Some(core) = self.core.get() else {
            return false;
        };
        get().is_some_and(|hooks| (hooks.menu_sync_app_menu_title)(core, runtime_core))
    }
}

/// Full type-erased per-window native-menu guard backed by `crate::native_menu::guard::MenuGuard`.
#[rustfmt::skip]
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub trait NativeMenuGuardHost {
    #[cfg(target_os = "windows")]
    fn attach_window(&mut self, window: &winit::window::Window);
    #[cfg(all(any(test, feature = "test-hooks"), target_os = "windows", feature = "desktop-shell"))]
    fn attach_hwnd(&mut self, _hwnd: rune_win32::Win32::Foundation::HWND) {
        unreachable!("test-only hook");
    }
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    fn attach_window(&mut self, window: &winit::window::Window, wake: Waker);
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    fn needs_window_attach(&self) -> bool;
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    fn detach_window(&mut self);
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    fn detach_destroyed(&mut self);
    fn has_native_menubar(&self) -> bool;
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    fn match_accelerator(&self, physical: Option<PhysicalKeyCode>, logical: Option<&crate::KeyEvent>, mods: crate::Mods, alt_graph: bool) -> Option<(Arc<dyn Fn() + Send + Sync>, bool)>;
    fn sync_app_menu_title(&mut self, runtime_core: &mut RuntimeCore) -> bool;
    fn fire(&self, selector: &str) -> Result<(), MenuError>;
    #[cfg(not(target_arch = "wasm32"))]
    fn claim(&mut self);
    #[cfg(any(not(target_arch = "wasm32"), feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn drain(&mut self);
}

/// Owned, type-erased per-window native-menu guard (re-exported as `crate::native_menu::MenuGuard`).
#[doc(hidden)] pub struct MenuGuard {
    inner: Option<Box<dyn NativeMenuGuardHost>>,
}

#[rustfmt::skip]
#[allow(dead_code, clippy::type_complexity)]
impl MenuGuard {
    #[doc(hidden)] pub fn from_host(inner: Box<dyn NativeMenuGuardHost>) -> Self { Self { inner: Some(inner) } }
    #[doc(hidden)] pub fn attach<S: 'static>(shared: &Arc<Shared<S>>, headless: bool) -> Self {
        let Some(hooks) = get() else { return Self { inner: None }; };
        let core = shared.menus.core_or_init(hooks);
        (hooks.menu_attach)(core, headless)
    }
    #[cfg(target_os = "windows")]
    #[inline] #[doc(hidden)] pub fn attach_window(&mut self, window: &winit::window::Window) { if let Some(inner) = self.inner.as_deref_mut() { inner.attach_window(window); } }
    #[cfg(all(any(test, feature = "test-hooks"), target_os = "windows", feature = "desktop-shell"))]
    #[inline] #[doc(hidden)] pub fn attach_hwnd(&mut self, hwnd: rune_win32::Win32::Foundation::HWND) { if let Some(inner) = self.inner.as_deref_mut() { inner.attach_hwnd(hwnd); } }
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    #[inline] #[doc(hidden)] pub fn attach_window(&mut self, window: &winit::window::Window, wake: Waker) { if let Some(inner) = self.inner.as_deref_mut() { inner.attach_window(window, wake); } }
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    #[inline] #[doc(hidden)] pub fn needs_window_attach(&self) -> bool { self.inner.as_deref().is_some_and(|inner| inner.needs_window_attach()) }
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    #[inline] #[doc(hidden)] pub fn detach_window(&mut self) { if let Some(inner) = self.inner.as_deref_mut() { inner.detach_window(); } }
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    #[inline] #[doc(hidden)] pub fn detach_destroyed(&mut self) { if let Some(inner) = self.inner.as_deref_mut() { inner.detach_destroyed(); } }
    #[inline] #[doc(hidden)] pub fn has_native_menubar(&self) -> bool { self.inner.as_deref().is_some_and(|inner| inner.has_native_menubar()) }
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    #[inline] #[doc(hidden)] pub fn match_accelerator(&self, physical: Option<PhysicalKeyCode>, logical: Option<&crate::KeyEvent>, mods: crate::Mods, alt_graph: bool) -> Option<(Arc<dyn Fn() + Send + Sync>, bool)> { self.inner.as_deref().and_then(|inner| inner.match_accelerator(physical, logical, mods, alt_graph)) }
    #[inline] #[doc(hidden)] pub fn sync_app_menu_title(&mut self, runtime_core: &mut RuntimeCore) -> bool { self.inner.as_deref_mut().is_some_and(|inner| inner.sync_app_menu_title(runtime_core)) }
    #[inline] #[doc(hidden)] pub fn fire(&self, selector: &str) -> Result<(), MenuError> { self.inner.as_deref().map_or(Err(MenuError::NotRunning), |inner| inner.fire(selector)) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline] #[doc(hidden)] pub fn claim(&mut self) { if let Some(inner) = self.inner.as_deref_mut() { inner.claim(); } }
    #[cfg(any(not(target_arch = "wasm32"), feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    #[inline] #[doc(hidden)] pub fn drain(&mut self) { if let Some(inner) = self.inner.as_deref_mut() { inner.drain(); } }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl crate::overlay::runtime_hooks::shell_presenters::NativeMenuGuard for MenuGuard {
    #[inline]
    fn drain(&mut self) {
        Self::drain(self);
    }

    #[inline]
    fn sync_app_menu_title(&mut self, runtime_core: &mut RuntimeCore) -> bool {
        Self::sync_app_menu_title(self, runtime_core)
    }

    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    #[inline]
    fn has_native_menubar(&self) -> bool {
        Self::has_native_menubar(self)
    }

    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[inline]
    fn fire(&self, selector: &str) -> Result<(), MenuError> {
        Self::fire(self, selector)
    }
}

/// Type-erased non-generic core of a global-shortcut hub (`crate::shortcuts::HubCore`).
#[rustfmt::skip]
#[allow(dead_code)]
#[doc(hidden)] pub trait ShortcutsCoreHost: Any + Send + Sync {
    fn as_any(&self) -> &dyn Any;
    fn fire(&self, shortcut: &Shortcut) -> Result<(), ShortcutError>;
    fn fire_phase(&self, shortcut: &Shortcut, phase: ShortcutPhase) -> Result<(), ShortcutError>;
    #[cfg(any(test, feature = "test-hooks"))]
    fn fire_double_press(&self, _modifier: ShortcutModifier, _phase: ShortcutPhase) -> Result<(), ShortcutError> {
        unreachable!("test-only hook");
    }
    fn named(&self, title: Cow<'static, str>);
}

#[doc(hidden)] pub struct NoopShortcutsCore;

impl ShortcutsCoreHost for NoopShortcutsCore {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn fire(&self, _shortcut: &Shortcut) -> Result<(), ShortcutError> {
        Err(ShortcutError::NotRunning)
    }
    fn fire_phase(&self, _shortcut: &Shortcut, _phase: ShortcutPhase) -> Result<(), ShortcutError> {
        Err(ShortcutError::NotRunning)
    }
    #[cfg(any(test, feature = "test-hooks"))]
    fn fire_double_press(
        &self,
        _modifier: ShortcutModifier,
        _phase: ShortcutPhase,
    ) -> Result<(), ShortcutError> {
        Err(ShortcutError::NotRunning)
    }
    fn named(&self, _title: Cow<'static, str>) {}
}

/// Owned, type-erased shortcut hub core (re-exported as `crate::shortcuts::HubCore`).
#[doc(hidden)] pub struct ShortcutsCore {
    inner: Box<dyn ShortcutsCoreHost>,
}

impl std::panic::UnwindSafe for ShortcutsCore {}
impl std::panic::RefUnwindSafe for ShortcutsCore {}

#[rustfmt::skip]
#[allow(dead_code)]
impl ShortcutsCore {
    #[doc(hidden)] pub fn from_host(inner: Box<dyn ShortcutsCoreHost>) -> Self { Self { inner } }
    #[doc(hidden)] pub fn noop() -> Arc<Self> { Arc::new(Self { inner: Box::new(NoopShortcutsCore) }) }
    #[inline] #[doc(hidden)] pub fn as_any(&self) -> &dyn Any { self.inner.as_any() }
    #[inline] #[doc(hidden)] pub fn named(&self, title: Cow<'static, str>) { self.inner.named(title); }
    #[inline] #[doc(hidden)] pub fn fire(&self, shortcut: &Shortcut) -> Result<(), ShortcutError> { self.inner.fire(shortcut) }
    #[inline] #[doc(hidden)] pub fn fire_phase(&self, shortcut: &Shortcut, phase: ShortcutPhase) -> Result<(), ShortcutError> { self.inner.fire_phase(shortcut, phase) }
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline] #[doc(hidden)] pub fn fire_double_press(&self, modifier: ShortcutModifier, phase: ShortcutPhase) -> Result<(), ShortcutError> { self.inner.fire_double_press(modifier, phase) }
}

/// Lazily initialized, type-erased global-shortcut hub owned by [`Shared<S>`].
#[doc(hidden)] pub struct ShortcutsHub<S: 'static = ()> {
    title: OnceLock<Cow<'static, str>>,
    core: OnceLock<Arc<ShortcutsCore>>,
    hub: OnceLock<ErasedShellCore>,
    _marker: PhantomData<fn(&mut S)>,
}

// Backing `shortcuts::service::Hub` / `HubCoreInner` guard all mutable state with `Mutex`,
// `OnceLock`, and atomics, preserving `UnwindSafe` / `RefUnwindSafe` on `AppHandle<S>`.
impl<S: 'static> std::panic::UnwindSafe for ShortcutsHub<S> {}
impl<S: 'static> std::panic::RefUnwindSafe for ShortcutsHub<S> {}

impl<S: 'static> Default for ShortcutsHub<S> {
    fn default() -> Self {
        Self {
            title: OnceLock::new(),
            core: OnceLock::new(),
            hub: OnceLock::new(),
            _marker: PhantomData,
        }
    }
}

impl<S: 'static> ShortcutsHub<S> {
    #[doc(hidden)] pub fn named(&self, title: Cow<'static, str>) {
        let title = self.title.get_or_init(|| title);
        if let Some(core) = self.core.get() {
            core.named(title.clone());
        }
    }

    #[doc(hidden)] pub fn get_or_init_core(
        &self,
        init_core: impl FnOnce() -> Arc<ShortcutsCore>,
    ) -> &Arc<ShortcutsCore> {
        self.core.get_or_init(|| {
            let core = init_core();
            if let Some(title) = self.title.get() {
                core.named(title.clone());
            }
            core
        })
    }

    #[doc(hidden)] pub fn get_or_init_hub_arc(
        &self,
        init_core: impl FnOnce() -> Arc<ShortcutsCore>,
        init_hub: impl FnOnce(Arc<ShortcutsCore>) -> ErasedShellCore,
    ) -> &ErasedShellCore {
        let core = self.get_or_init_core(init_core);
        self.hub.get_or_init(|| init_hub(Arc::clone(core)))
    }

    #[doc(hidden)] pub fn get_or_init_hub<T: Send + Sync + 'static>(
        &self,
        init_core: impl FnOnce() -> Arc<ShortcutsCore>,
        init_hub: impl FnOnce(Arc<ShortcutsCore>) -> T,
    ) -> &T {
        self.get_or_init_hub_arc(init_core, |core| Arc::new(init_hub(core)))
            .downcast_ref::<T>()
            .expect("ShortcutsHub initialized with mismatched backing type")
    }

    fn core_or_init(&self, hooks: &AppShellHooks) -> &Arc<ShortcutsCore> {
        self.get_or_init_core(hooks.shortcut_new_core)
    }

    fn hub_or_init(&self, hooks: &AppShellHooks) -> &ErasedShellCore {
        self.get_or_init_hub_arc(hooks.shortcut_new_core, hooks.shortcut_new_hub)
    }

    #[allow(dead_code)]
    #[doc(hidden)] pub fn core_arc(&self) -> Arc<ShortcutsCore> {
        let Some(hooks) = get() else {
            return ShortcutsCore::noop();
        };
        Arc::clone(self.core_or_init(hooks))
    }
}

/// Type-erased UI-thread state update queued by the shortcut delivery sink.
#[doc(hidden)] pub type ErasedStateUpdate = Box<dyn FnOnce(&mut dyn Any, &mut crate::Tx) -> bool + Send>;

/// Non-generic sink forwarding an [`ErasedStateUpdate`] into a `Shared<S>` update queue.
#[doc(hidden)] pub type QueueStateUpdate = Arc<dyn Fn(ErasedStateUpdate) + Send + Sync>;

/// Type-erased global-shortcut handler stored in `crate::shortcuts::Hub`.
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub enum ErasedShortcutHandler {
    Press(Arc<dyn Fn(&mut dyn Any, &mut crate::Tx) + Send + Sync>),
    Phase(Arc<dyn Fn(&mut dyn Any, GlobalShortcutEvent, &mut crate::Tx) + Send + Sync>),
}

/// Zero-allocation RAII scope restoring `shortcuts::service::RECEIVING` on drop.
#[doc(hidden)] pub struct ShortcutsReceiving(Option<(Option<u64>, fn(Option<u64>))>);

impl ShortcutsReceiving {
    #[inline]
    #[doc(hidden)] pub const fn none() -> Self {
        Self(None)
    }

    #[inline]
    #[doc(hidden)] pub const fn new(prev: Option<u64>, restore: fn(Option<u64>)) -> Self {
        Self(Some((prev, restore)))
    }
}

impl Drop for ShortcutsReceiving {
    fn drop(&mut self) {
        if let Some((prev, restore)) = self.0 {
            restore(prev);
        }
    }
}

/// Type-erased per-window global-shortcut guard backed by `crate::shortcuts::service::Guard`.
#[doc(hidden)] pub trait ShortcutsGuardHost {
    fn drain(&self);
    fn receiving(&self) -> ShortcutsReceiving;
}

/// Owned, type-erased per-window global-shortcut guard (re-exported as `crate::shortcuts::Guard`).
#[doc(hidden)] pub struct ShortcutsGuard {
    inner: Option<Box<dyn ShortcutsGuardHost>>,
}

#[allow(dead_code)]
impl ShortcutsGuard {
    #[doc(hidden)] pub fn from_host(inner: Box<dyn ShortcutsGuardHost>) -> Self {
        Self { inner: Some(inner) }
    }

    #[doc(hidden)] pub fn attach<S: 'static>(
        shared: &Arc<Shared<S>>,
        wake: Waker,
        headless: bool,
        wayland: bool,
    ) -> Self {
        let Some(hooks) = get() else {
            return Self { inner: None };
        };
        let hub = shared.shortcuts.hub_or_init(hooks);
        let weak = Arc::downgrade(shared);
        let queue_update: QueueStateUpdate = Arc::new(move |f: ErasedStateUpdate| {
            if let Some(shared) = weak.upgrade() {
                shared.queue_update(Box::new(move |state: &mut S, tx| f(state, tx)));
            }
        });
        (hooks.shortcut_attach)(hub, queue_update, wake, headless, wayland)
    }

    #[inline]
    #[doc(hidden)] pub fn drain(&self) {
        if let Some(inner) = self.inner.as_deref() {
            inner.drain();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn receiving(&self) -> ShortcutsReceiving {
        self.inner
            .as_deref()
            .map_or_else(ShortcutsReceiving::none, ShortcutsGuardHost::receiving)
    }
}

/// Non-generic callbacks supplied by `desktop_pointer`, `session_lock`, `native_menu`, and
/// `shortcuts` (or a future `rune-shell` crate).
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub struct AppShellHooks {
    #[cfg(feature = "desktop-shell")]
    #[doc(hidden)] pub observe_desktop_pointer:
        fn(DesktopPointerCallback) -> Result<DesktopPointerSubscription, DesktopPointerError>,
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    #[doc(hidden)] pub session_lock_push_lock:
        fn(Box<dyn FnMut(SessionLockEvent) + Send + 'static>) -> SessionLockHandle,
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    #[doc(hidden)] pub session_lock_push_unlock: fn(Option<Arc<HandleState>>),
    #[doc(hidden)] pub menu_new_core: fn() -> ErasedShellCore,
    #[doc(hidden)] pub menu_set_app_menu_title: fn(&ErasedShellCore, Option<String>) -> bool,
    #[doc(hidden)] pub menu_take_errors: fn(&ErasedShellCore) -> Vec<MenuError>,
    #[doc(hidden)] pub menu_sync_app_menu_title: fn(&ErasedShellCore, &mut RuntimeCore) -> bool,
    #[doc(hidden)] pub menu_attach: fn(&ErasedShellCore, bool) -> MenuGuard,
    #[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
    #[doc(hidden)] pub menu_push_playground: fn(&ErasedShellCore, Option<Shortcut>, StatelessMenuFire),
    #[doc(hidden)] pub shortcut_new_core: fn() -> Arc<ShortcutsCore>,
    #[doc(hidden)] pub shortcut_new_hub: fn(Arc<ShortcutsCore>) -> ErasedShellCore,
    #[doc(hidden)] pub shortcut_pending: fn(
        &ErasedShellCore,
        Result<Trigger, ShortcutError>,
        Option<(String, String)>,
        ErasedShortcutHandler,
    ),
    #[doc(hidden)] pub shortcut_register: fn(
        &ErasedShellCore,
        Trigger,
        Option<(String, String)>,
        ErasedShortcutHandler,
    ) -> Result<ShortcutId, ShortcutError>,
    #[doc(hidden)] pub shortcut_unregister: fn(&ErasedShellCore, ShortcutId) -> Result<(), ShortcutError>,
    #[doc(hidden)] pub shortcut_allow_unmodified: fn(&Arc<ShortcutsCore>),
    #[doc(hidden)] pub shortcut_owner: fn(&Arc<ShortcutsCore>, &Shortcut) -> Option<String>,
    #[doc(hidden)] pub shortcut_errors: fn(&Arc<ShortcutsCore>) -> Vec<ShortcutError>,
    #[doc(hidden)] pub shortcut_attach:
        fn(&ErasedShellCore, QueueStateUpdate, Waker, bool, bool) -> ShortcutsGuard,
}

static HOOKS: OnceLock<AppShellHooks> = OnceLock::new();
static BOOTSTRAP: OnceLock<fn()> = OnceLock::new();
#[cfg(not(target_arch = "wasm32"))]
static CLIPBOARD_WATCH_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();
#[cfg(not(target_arch = "wasm32"))]
static CLIPBOARD_KEEP_ALIVE_HOST: OnceLock<fn(Option<Duration>)> = OnceLock::new();
static NATIVE_MENU_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

/// Registers the lazy app-shell hook bootstrap callback. The first registration wins.
#[doc(hidden)] pub fn register_bootstrap(boot: fn()) {
    BOOTSTRAP.get_or_init(|| boot);
}

/// Registers the app shell callback table. The first registration wins.
#[doc(hidden)] pub fn register(hooks: AppShellHooks) {
    HOOKS.get_or_init(|| hooks);
}

/// Registers the lazy clipboard-watch registration callback. The first registration wins.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn register_clipboard_watch_bootstrap(boot: fn()) {
    CLIPBOARD_WATCH_BOOTSTRAP.set(boot).ok();
}

/// Registers the lazy native-menu registration callback. The first registration wins.
#[doc(hidden)] pub fn register_native_menu_bootstrap(boot: fn()) {
    NATIVE_MENU_BOOTSTRAP.set(boot).ok();
}

#[cold]
#[inline(never)]
fn run_bootstrap(slot: &OnceLock<fn()>) {
    if slot.get().is_none() {
        rune_runtime::runtime::host_hooks::ensure_el_hooks();
    }
    if let Some(boot) = slot.get() {
        boot();
    }
}

#[inline]
fn get() -> Option<&'static AppShellHooks> {
    if let Some(hooks) = HOOKS.get() {
        return Some(hooks);
    }
    register_default()
}

#[cold]
#[inline(never)]
fn register_default() -> Option<&'static AppShellHooks> {
    run_bootstrap(&BOOTSTRAP);
    HOOKS.get()
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn register_clipboard_set_keep_alive(hook: fn(Option<Duration>)) {
    CLIPBOARD_KEEP_ALIVE_HOST.get_or_init(|| hook);
}

#[inline]
#[doc(hidden)] pub fn clipboard_set_keep_alive(keep_alive: Option<Duration>) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(hook) = CLIPBOARD_KEEP_ALIVE_HOST.get() {
            hook(keep_alive);
        } else {
            clipboard_set_keep_alive_cold(keep_alive);
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = keep_alive;
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn clipboard_set_keep_alive_cold(keep_alive: Option<Duration>) {
    rune_runtime::runtime::host_hooks::ensure_el_hooks();
    rune_runtime::runtime::host_hooks::register_clipboard();
    if let Some(hook) = CLIPBOARD_KEEP_ALIVE_HOST.get() {
        hook(keep_alive);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)] pub fn clipboard_watch_register() {
    run_bootstrap(&CLIPBOARD_WATCH_BOOTSTRAP);
}

#[inline]
#[doc(hidden)] pub fn menu_register() {
    run_bootstrap(&NATIVE_MENU_BOOTSTRAP);
}

#[inline]
#[doc(hidden)] pub fn menu_app_title<S: 'static>(menus: &MenusHub<S>, title: String) {
    if let Some(hooks) = get() {
        let core = menus.core_or_init(hooks);
        (hooks.menu_set_app_menu_title)(core, Some(title));
    }
}

#[inline]
#[doc(hidden)] pub fn menu_set_app_menu_title<S: 'static>(
    menus: &MenusHub<S>,
    title: Option<String>,
) -> bool {
    let Some(hooks) = get() else {
        return false;
    };
    let core = menus.core_or_init(hooks);
    (hooks.menu_set_app_menu_title)(core, title)
}

#[inline]
#[doc(hidden)] pub fn menu_errors<S: 'static>(menus: &MenusHub<S>) -> Vec<MenuError> {
    let Some(hooks) = get() else {
        return Vec::new();
    };
    let core = menus.core_or_init(hooks);
    (hooks.menu_take_errors)(core)
}

#[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
#[inline]
#[doc(hidden)] pub fn menu_push_playground<S: 'static>(
    menus: &MenusHub<S>,
    shortcut: Option<Shortcut>,
    fire: StatelessMenuFire,
) {
    if let Some(hooks) = get() {
        let core = menus.core_or_init(hooks);
        (hooks.menu_push_playground)(core, shortcut, fire);
    }
}

#[inline]
fn erase_press<S: 'static>(
    handler: Arc<dyn Fn(&mut S, &mut crate::Tx) + Send + Sync>,
) -> ErasedShortcutHandler {
    ErasedShortcutHandler::Press(Arc::new(move |state: &mut dyn Any, tx: &mut crate::Tx| {
        if let Some(state) = state.downcast_mut::<S>() {
            handler(state, tx);
        }
    }))
}

#[inline]
fn erase_phase<S: 'static>(
    handler: Arc<dyn Fn(&mut S, GlobalShortcutEvent, &mut crate::Tx) + Send + Sync>,
) -> ErasedShortcutHandler {
    ErasedShortcutHandler::Phase(Arc::new(
        move |state: &mut dyn Any, event: GlobalShortcutEvent, tx: &mut crate::Tx| {
            if let Some(state) = state.downcast_mut::<S>() {
                handler(state, event, tx);
            }
        },
    ))
}

#[inline]
#[doc(hidden)] pub fn shortcut_pending_press<S: 'static>(
    hub: &ShortcutsHub<S>,
    trigger: Result<Trigger, ShortcutError>,
    named: Option<(String, String)>,
    handler: fn(&mut S, &mut crate::Tx),
) {
    if let Some(hooks) = get() {
        (hooks.shortcut_pending)(
            hub.hub_or_init(hooks),
            trigger,
            named,
            erase_press(Arc::new(handler)),
        );
    }
}

#[inline]
#[doc(hidden)] pub fn shortcut_pending_phase<S: 'static>(
    hub: &ShortcutsHub<S>,
    trigger: Result<Trigger, ShortcutError>,
    named: Option<(String, String)>,
    handler: fn(&mut S, GlobalShortcutEvent, &mut crate::Tx),
) {
    if let Some(hooks) = get() {
        (hooks.shortcut_pending)(
            hub.hub_or_init(hooks),
            trigger,
            named,
            erase_phase(Arc::new(handler)),
        );
    }
}

#[inline]
#[doc(hidden)] pub fn shortcut_allow_unmodified<S: 'static>(hub: &ShortcutsHub<S>) {
    if let Some(hooks) = get() {
        (hooks.shortcut_allow_unmodified)(hub.core_or_init(hooks));
    }
}

#[inline]
#[doc(hidden)] pub fn shortcut_register_press<S: 'static>(
    hub: &ShortcutsHub<S>,
    trigger: Trigger,
    named: Option<(String, String)>,
    handler: Arc<dyn Fn(&mut S, &mut crate::Tx) + Send + Sync>,
) -> Result<ShortcutId, ShortcutError> {
    let Some(hooks) = get() else {
        return Err(ShortcutError::NotRunning);
    };
    (hooks.shortcut_register)(hub.hub_or_init(hooks), trigger, named, erase_press(handler))
}

#[inline]
#[doc(hidden)] pub fn shortcut_register_phase<S: 'static>(
    hub: &ShortcutsHub<S>,
    trigger: Trigger,
    named: Option<(String, String)>,
    handler: Arc<dyn Fn(&mut S, GlobalShortcutEvent, &mut crate::Tx) + Send + Sync>,
) -> Result<ShortcutId, ShortcutError> {
    let Some(hooks) = get() else {
        return Err(ShortcutError::NotRunning);
    };
    (hooks.shortcut_register)(hub.hub_or_init(hooks), trigger, named, erase_phase(handler))
}

#[inline]
#[doc(hidden)] pub fn shortcut_unregister<S: 'static>(
    hub: &ShortcutsHub<S>,
    id: ShortcutId,
) -> Result<(), ShortcutError> {
    let Some(hooks) = get() else {
        return Err(ShortcutError::NotRunning);
    };
    (hooks.shortcut_unregister)(hub.hub_or_init(hooks), id)
}

#[inline]
#[doc(hidden)] pub fn shortcut_owner<S: 'static>(
    hub: &ShortcutsHub<S>,
    shortcut: &Shortcut,
) -> Option<String> {
    let hooks = get()?;
    (hooks.shortcut_owner)(hub.core_or_init(hooks), shortcut)
}

#[inline]
#[doc(hidden)] pub fn shortcut_errors<S: 'static>(hub: &ShortcutsHub<S>) -> Vec<ShortcutError> {
    let Some(hooks) = get() else {
        return Vec::new();
    };
    (hooks.shortcut_errors)(hub.core_or_init(hooks))
}

#[inline]
#[doc(hidden)] pub fn observe_desktop_pointer(
    on_event: impl FnMut(DesktopPointerEvent) + Send + 'static,
) -> Result<DesktopPointerSubscription, DesktopPointerError> {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        return (hooks.observe_desktop_pointer)(Box::new(on_event));
    }
    #[cfg(not(feature = "desktop-shell"))]
    let _ = on_event;
    Err(DesktopPointerError::Unsupported)
}

#[inline]
#[doc(hidden)] pub fn session_lock_push_lock(
    on_event: Box<dyn FnMut(SessionLockEvent) + Send + 'static>,
) -> SessionLockHandle {
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    if let Some(hooks) = get() {
        return (hooks.session_lock_push_lock)(on_event);
    }
    let mut on_event = on_event;
    on_event(SessionLockEvent::Unsupported(
        "session lock requires Wayland (ext_session_lock_v1)".into(),
    ));
    SessionLockHandle::disconnected()
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
#[inline]
fn session_lock_push_unlock_target(target: Option<Arc<HandleState>>) {
    if let Some(hooks) = get() {
        (hooks.session_lock_push_unlock)(target);
    }
}

#[inline]
#[doc(hidden)] pub fn session_lock_push_unlock() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    session_lock_push_unlock_target(None);
}
