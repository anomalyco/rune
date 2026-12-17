//! Receiving links (`myapp://...`) and files the system opens with this app:
//! `App::on_open_url` and `App::on_open_files`.
//!
//! winit 0.30 doesn't forward Apple Events, so on macOS Rune listens for both the get-URL event
//! (`kInternetEventClass`/`kAEGetURL`, `'GURL'`) and the open-documents event
//! (`kCoreEventClass`/`kAEOpenDocuments`, `'aevt'`/`'odoc'`). The event loop installs the
//! handlers before it starts (`prepare`) and keeps deliveries that arrive until a window whose
//! app has the matching hook starts (`listen`), so the link or files that launched the app arrive
//! too, whichever window has the hook. Once every window has started (`settle`), any handler with
//! no listening window is removed. An app that installed its own handler before the loop keeps it
//! unless one of its windows has the matching hook.
//!
//! The first listening window that's still running receives deliveries; when it goes the next one
//! does. Each delivery becomes an `AppHandle::update` running the hook: it runs before the
//! window's first frame when it arrived first, in arrival order on the main thread in a normal
//! transaction (state commits and the window redraws), and wakes an idle loop. Links and paths
//! come from outside the app, so the hook must validate them before acting.
//!
//! Windows hands a link to a new process as a launch argument: the links among the first
//! process's arguments are kept as the launching link is on macOS, and `single_instance` sends
//! a later launch's links here from the first process's pipe (`instance`). Links that arrive
//! before the loop starts are kept too. Linux does the same through a Unix socket, and takes links
//! and `file://` URIs from `org.freedesktop.Application.Open` on the session bus (`instance`),
//! whose files go to `App::on_open_files`. Otherwise files opened with an app on Windows and
//! Linux arrive as process arguments instead of an Apple Event, which `App::on_open_files`
//! doesn't receive. On iOS, `RuneIosAppDelegate` (`application:openURL:options:` and
//! `application:continueUserActivity:restorationHandler:`), `RuneIosSceneDelegate`, embedded
//! `RuneView` (`handleOpenURL:`), and `rune_ios_open_url` forward incoming URLs here. On Android,
//! `RuneActivity` (from `onCreate` when `savedInstanceState == null` and `onNewIntent`) and
//! `RuneView` (`handleViewIntent` / `handleOpenUrl`) forward `Intent.ACTION_VIEW` data URIs here.
// The web build runs no native window, so nothing here is reached there.
#![cfg_attr(target_arch = "wasm32", allow(dead_code))]
use std::path::PathBuf;
use std::sync::Arc;

use crate::app::{App, AppHandle};
#[doc(hidden)] pub use crate::app::service::{ColdLaunchGuard, ColdLaunchInbox, Sink};

/// The platform's incoming-open handler.
#[doc(hidden)] pub trait Glue {
    /// Something else (the app itself) already handles these events.
    fn handled_elsewhere(&self) -> bool;
    /// Makes Rune's handler the one; false when it can't (off the main thread, another platform).
    fn install(&self) -> bool;
    fn remove(&self);
}

// `ColdLaunchInbox` and `ColdLaunchGuard` live in `crate::app::service` (re-exported above).

/// Where incoming links (`T = String`) or file batches (`T = Vec<PathBuf>`) go.
#[doc(hidden)] pub struct Inbox<T: Send + 'static = String> {
    #[doc(hidden)] pub inner: ColdLaunchInbox<T, ()>,
}

impl<T: Send + 'static> Inbox<T> {
    #[doc(hidden)] pub const fn new() -> Self {
        Inbox { inner: ColdLaunchInbox::new() }
    }

    /// Before the event loop: install the handler and keep deliveries until a window listens,
    /// unless something else handles them already.
    #[doc(hidden)] pub fn prepare(&self, glue: &dyn Glue) {
        self.inner.prepare_with(false, || glue.handled_elsewhere(), || glue.install());
    }

    #[doc(hidden)] pub fn listen_sink(&'static self, glue: &dyn Glue, sink: Sink<T>) -> Option<Listening<T>> {
        self.inner
            .listen_with(false, false, (), || glue.install(), |_, _| true, sink)
    }

    /// Every window has started: stop keeping deliveries, and remove the handler if none listens.
    #[doc(hidden)] pub fn settle(&self, glue: &dyn Glue) {
        self.inner.settle_with(|| glue.remove());
    }

    /// A delivery arrived: to the first listener, kept before one exists, else dropped.
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows", target_os = "linux")), allow(dead_code))]
    #[doc(hidden)] pub fn receive(&self, item: T) {
        let _ = self.try_receive(item);
    }

    /// Like [`receive`](Self::receive), returning `true` if the item was delivered to an active
    /// listener or kept before [`settle`](Self::settle), and `false` if it was dropped.
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows", target_os = "linux", target_os = "ios", target_os = "android")), allow(dead_code))]
    #[doc(hidden)] pub fn try_receive(&self, item: T) -> bool {
        self.inner.try_receive_with(item, None, |_, _| true)
    }
}

impl Inbox<String> {
    /// The links the app was launched with, ahead of any that arrived since.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux")), allow(dead_code))]
    #[doc(hidden)] pub fn launched(&self, urls: Vec<String>) {
        self.inner.prepend_launched(urls);
    }

    /// Sends links to `app`'s hook while the returned guard lives, after the links kept so far,
    /// if the app has the hook. Installs the handler if `prepare` didn't.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn listen<S: 'static>(&'static self, app: &App<S>, glue: &dyn Glue) -> Option<Listening<String>> {
        let hook = app.on_open_url?;
        let handle: AppHandle<S> = app.handle();
        self.listen_sink(glue, Arc::new(move |url: String| {
            handle.update(move |s, tx| {
                #[cfg(feature = "hot")]
                crate::app::tooling_hooks::patched_or_original!("on_open_url", hook, s, url.as_str(), tx);
                #[cfg(not(feature = "hot"))]
                hook(s, &url, tx);
            });
        }))
    }

    /// Sends CoreSpotlight item identifiers to `app`'s `on_spotlight_open` hook while the returned
    /// guard lives, after any identifiers kept before the window started, if the app has the hook.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn listen_spotlight<S: 'static>(&'static self, app: &App<S>, glue: &dyn Glue) -> Option<Listening<String>> {
        app.on_spotlight_open.as_ref()?;
        let core = app.shared.core.clone();
        self.listen_sink(glue, Arc::new(move |id: String| {
            core.push_spotlight_open(id);
        }))
    }
}

impl Inbox<Vec<PathBuf>> {
    /// Sends opened file batches to `app`'s hook while the returned guard lives, after the
    /// batches kept so far, if the app has the hook. Installs the handler if `prepare` didn't.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn listen_files<S: 'static>(&'static self, app: &App<S>, glue: &dyn Glue) -> Option<Listening<Vec<PathBuf>>> {
        let hook = app.on_open_files?;
        let handle: AppHandle<S> = app.handle();
        self.listen_sink(glue, Arc::new(move |paths: Vec<PathBuf>| {
            handle.update(move |s, tx| {
                #[cfg(feature = "hot")]
                crate::app::tooling_hooks::patched_or_original!("on_open_files", hook, s, paths.as_slice(), tx);
                #[cfg(not(feature = "hot"))]
                hook(s, &paths, tx);
            });
        }))
    }
}

impl Inbox<super::instance::LaunchArgs> {
    /// Sends secondary-instance launch payloads to `app`'s `on_open_args` hook while the returned
    /// guard lives, after any payloads kept before the window started, if the app has the hook.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn listen_args<S: 'static>(&'static self, app: &App<S>, glue: &dyn Glue) -> Option<Listening<super::instance::LaunchArgs>> {
        app.on_open_args.as_ref()?;
        let core = app.shared.core.clone();
        self.listen_sink(glue, Arc::new(move |launch: super::instance::LaunchArgs| {
            core.push_open_args(launch);
        }))
    }
}

/// A window's place among one inbox's listeners; dropping it stops deliveries to that window.
#[doc(hidden)] pub type Listening<T = String> = ColdLaunchGuard<T, ()>;

/// A window's place among the listeners for links (`App::on_open_url`), files
/// (`App::on_open_files`), forwarded secondary-instance arguments (`App::on_open_args`),
/// CoreSpotlight opens (`App::on_spotlight_open`), and incoming shared content (`App::on_share`),
/// held by its host; dropping it stops its deliveries.
#[derive(Default)]
#[doc(hidden)] pub struct Listeners {
    #[doc(hidden)] pub _urls: Option<Listening<String>>,
    #[doc(hidden)] pub _files: Option<Listening<Vec<PathBuf>>>,
    #[doc(hidden)] pub _args: Option<Listening<super::instance::LaunchArgs>>,
    #[doc(hidden)] pub _spotlight: Option<Listening<String>>,
    #[doc(hidden)] pub _shares: Option<Listening<crate::SharedContent>>,
    #[doc(hidden)] pub _services: Option<crate::app::service::ServiceListening>,
}

#[doc(hidden)] pub static INBOX: Inbox<String> = Inbox::new();
#[doc(hidden)] pub static FILES_INBOX: Inbox<Vec<PathBuf>> = Inbox::new();
#[doc(hidden)] pub static ARGS_INBOX: Inbox<super::instance::LaunchArgs> = Inbox::new();
#[doc(hidden)] pub static SPOTLIGHT_INBOX: Inbox<String> = Inbox::new();

#[doc(hidden)] pub struct NativeUrl;

impl Glue for NativeUrl {
    fn handled_elsewhere(&self) -> bool { platform::handled_elsewhere() }
    fn install(&self) -> bool { platform::install() }
    fn remove(&self) { platform::remove() }
}

#[doc(hidden)] pub struct NativeFiles;

impl Glue for NativeFiles {
    fn handled_elsewhere(&self) -> bool { platform::files_handled_elsewhere() }
    fn install(&self) -> bool { platform::files_install() }
    fn remove(&self) { platform::files_remove() }
}

#[doc(hidden)] pub struct NativeArgs;

impl Glue for NativeArgs {
    fn handled_elsewhere(&self) -> bool { false }
    fn install(&self) -> bool { cfg!(any(target_os = "windows", target_os = "linux", target_os = "macos")) }
    fn remove(&self) {}
}

#[doc(hidden)] pub struct NativeSpotlight;

impl Glue for NativeSpotlight {
    fn handled_elsewhere(&self) -> bool {
        #[cfg(target_os = "macos")]
        { crate::spotlight::macos::delegate_handled_elsewhere() }
        #[cfg(not(target_os = "macos"))]
        { false }
    }
    fn install(&self) -> bool {
        #[cfg(target_os = "macos")]
        { crate::spotlight::macos::install_delegate() }
        #[cfg(not(target_os = "macos"))]
        { false }
    }
    fn remove(&self) {
        #[cfg(target_os = "macos")]
        crate::spotlight::macos::remove_delegate();
    }
}

/// Before the event loop starts (see the module docs).
#[doc(hidden)] pub fn prepare() {
    INBOX.prepare(&NativeUrl);
    FILES_INBOX.prepare(&NativeFiles);
    ARGS_INBOX.prepare(&NativeArgs);
    SPOTLIGHT_INBOX.prepare(&NativeSpotlight);
    crate::share::incoming::prepare();
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        let (links, files) = super::instance::launch_arguments();
        INBOX.launched(links);
        if !files.is_empty() { FILES_INBOX.receive(files); }
    }
    // macOS outside a bundle: Launch Services hands it nothing, so its links are its arguments.
    #[cfg(target_os = "macos")]
    if !crate::relaunch::bundled() {
        INBOX.launched(super::instance::launch_arguments().0);
    }
}

/// A link from a later launch of the app (Windows, Linux, `single_instance`), or the Dock menu's
/// jump list entry (macOS, `native_menu`).
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[doc(hidden)] pub fn receive(url: String) { INBOX.receive(url); }

/// Upper bound on a sanitized incoming mobile URL forwarded to `App::on_open_url` (16 KiB
/// accommodates OAuth callbacks with long tokens while rejecting unbounded payloads).
#[cfg_attr(not(any(target_os = "ios", target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const MAX_INCOMING_URL_LEN: usize = 16_384;

/// Validates and trims an incoming URL arriving from iOS or Android.
///
/// Custom app schemes (`myapp://...`), universal / App Links (`https://...`), `content://`, and
/// `file://` URLs are accepted when non-empty, within [`MAX_INCOMING_URL_LEN`] UTF-8 bytes, free
/// of control characters and embedded whitespace, not scheme-relative (`//...`), and starting with
/// a valid RFC 3986 scheme followed by a non-empty body.
#[cfg_attr(not(any(target_os = "ios", target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn sanitize_incoming_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_INCOMING_URL_LEN || trimmed.starts_with("//") {
        return None;
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let colon = trimmed.find([':', '/', '?', '#'])?;
    if trimmed.as_bytes()[colon] != b':' {
        return None;
    }
    let (scheme, rest) = trimmed.split_at(colon);
    let body = &rest[1..];
    if scheme.is_empty()
        || body.is_empty()
        || !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// A link from iOS (`UIApplicationDelegate`, `UISceneDelegate`, embedded `RuneView`, or
/// `rune_ios_open_url`) or Android (`RuneActivity` / `RuneView.nativeOpenUrl`). Returns `true` if
/// a listener accepted or buffered it.
#[cfg(any(target_os = "ios", target_os = "android"))]
#[doc(hidden)] pub fn try_receive(url: String) -> bool { INBOX.try_receive(url) }

/// Files from `org.freedesktop.Application.Open` (Linux, `single_instance`).
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn receive_files(paths: Vec<PathBuf>) { FILES_INBOX.receive(paths); }

/// Raw arguments and caller `cwd` from a secondary launch (`single_instance`). Returns `true` if a
/// window listening with `App::on_open_args` took the payload (or it was buffered before startup
/// settled), `false` if no window listens.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[doc(hidden)] pub fn receive_args(launch: super::instance::LaunchArgs) -> bool { ARGS_INBOX.try_receive(launch) }

/// A CoreSpotlight item identifier from `application:continueUserActivity:restorationHandler:`.
/// Returns `true` if a window listening with `App::on_spotlight_open` took the identifier (or it
/// was buffered before startup settled), `false` if no window listens.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn receive_spotlight_open(id: String) -> bool { SPOTLIGHT_INBOX.try_receive(id) }

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub struct Sinks {
    #[doc(hidden)] pub shared_core: Arc<crate::app::SharedCore>,
    #[doc(hidden)] pub urls: Option<Sink<String>>,
    #[doc(hidden)] pub files: Option<Sink<Vec<PathBuf>>>,
    #[doc(hidden)] pub args: bool,
    #[doc(hidden)] pub spotlight: bool,
    #[doc(hidden)] pub shares: bool,
    #[doc(hidden)] pub services: Option<crate::app::service::ServiceListening>,
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn listen_sinks(sinks: Sinks) -> Listeners {
    let _urls = sinks.urls.and_then(|sink| INBOX.listen_sink(&NativeUrl, sink));
    let _files = sinks.files.and_then(|sink| FILES_INBOX.listen_sink(&NativeFiles, sink));
    let _args = sinks
        .args
        .then(|| {
            let core = sinks.shared_core.clone();
            ARGS_INBOX.listen_sink(
                &NativeArgs,
                Arc::new(move |launch| core.push_open_args(launch)),
            )
        })
        .flatten();
    let _spotlight = sinks
        .spotlight
        .then(|| {
            let core = sinks.shared_core.clone();
            SPOTLIGHT_INBOX.listen_sink(
                &NativeSpotlight,
                Arc::new(move |id| core.push_spotlight_open(id)),
            )
        })
        .flatten();
    let _shares = sinks
        .shares
        .then(|| crate::share::incoming::listen_core(sinks.shared_core))
        .flatten();
    Listeners {
        _urls,
        _files,
        _args,
        _spotlight,
        _shares,
        _services: sinks.services,
    }
}

/// For a starting window: its app's links, opened files, forwarded secondary-instance arguments,
/// and CoreSpotlight opens, while the guard lives.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl crate::window::shell_hooks::IncomingListenersHost for Listeners {}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn listen_erased(
    sinks: crate::window::shell_hooks::IncomingSinks,
) -> Box<dyn crate::window::shell_hooks::IncomingListenersHost> {
    Box::new(listen_sinks(Sinks {
        shared_core: sinks.shared_core,
        urls: sinks.urls,
        files: sinks.files,
        args: sinks.args,
        spotlight: sinks.spotlight,
        shares: sinks.shares,
        services: None,
    }))
}

/// For a starting mobile host: subscribes type-erased incoming sinks while the guard lives.
#[cfg(any(target_os = "ios", target_os = "android", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn listen_mobile(sinks: crate::platform::target_hooks::MobileIncomingSinks) -> Listeners {
    #[cfg(not(target_arch = "wasm32"))]
    {
        listen_sinks(Sinks {
            shared_core: sinks.shared_core,
            urls: sinks.urls,
            files: sinks.files,
            args: sinks.args,
            spotlight: sinks.spotlight,
            shares: sinks.shares,
            services: sinks.services,
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        Listeners { _services: sinks.services, ..Listeners::default() }
    }
}

#[allow(dead_code)]
#[doc(hidden)] pub fn listen<S: 'static>(app: &App<S>) -> Listeners {
    Listeners {
        _urls: INBOX.listen(app, &NativeUrl),
        _files: FILES_INBOX.listen_files(app, &NativeFiles),
        _args: ARGS_INBOX.listen_args(app, &NativeArgs),
        _spotlight: SPOTLIGHT_INBOX.listen_spotlight(app, &NativeSpotlight),
        _shares: crate::share::incoming::listen(app),
        _services: crate::app::service::listen(app),
    }
}

/// After every window at launch has started.
#[doc(hidden)] pub fn settle() {
    INBOX.settle(&NativeUrl);
    FILES_INBOX.settle(&NativeFiles);
    ARGS_INBOX.settle(&NativeArgs);
    SPOTLIGHT_INBOX.settle(&NativeSpotlight);
    crate::share::incoming::settle();
    crate::app::service::settle();
}

#[cfg(target_os = "macos")]
use mac as platform;

/// Windows and Linux: links come in launch arguments and down `single_instance`'s pipe or socket,
/// so there is no handler to install, and nothing else can have taken it. Files come as launch
/// arguments on Windows, so the open-files handler stays inactive there; Linux takes them from
/// `org.freedesktop.Application.Open`.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "ios", target_os = "android"))]
#[doc(hidden)] pub mod platform {
    #[doc(hidden)] pub fn handled_elsewhere() -> bool { false }
    #[doc(hidden)] pub fn install() -> bool { true }
    #[doc(hidden)] pub fn remove() {}
    #[doc(hidden)] pub fn files_handled_elsewhere() -> bool { false }
    #[doc(hidden)] pub fn files_install() -> bool { cfg!(target_os = "linux") }
    #[doc(hidden)] pub fn files_remove() {}
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod platform {
    #[doc(hidden)] pub fn handled_elsewhere() -> bool { false }
    #[doc(hidden)] pub fn install() -> bool { false }
    #[doc(hidden)] pub fn remove() {}
    #[doc(hidden)] pub fn files_handled_elsewhere() -> bool { false }
    #[doc(hidden)] pub fn files_install() -> bool { false }
    #[doc(hidden)] pub fn files_remove() {}
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[doc(hidden)] pub mod mac;
