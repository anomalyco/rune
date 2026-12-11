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
use std::sync::{Arc, Mutex};

use crate::app::{App, AppHandle};
use crate::el::Tx;

/// `App::on_open_url`'s hook.
pub(crate) type OnOpenUrl<S> = fn(&mut S, &str, &mut Tx);

/// `App::on_open_files`'s hook.
pub(crate) type OnOpenFiles<S> = fn(&mut S, &[PathBuf], &mut Tx);

/// `App::on_open_args`'s hook.
pub(crate) type OnOpenArgs<S> = Box<dyn Fn(&mut S, super::instance::LaunchArgs, &mut Tx)>;

type Sink<T> = Arc<dyn Fn(T) + Send + Sync>;

/// The platform's incoming-open handler.
pub(crate) trait Glue {
    /// Something else (the app itself) already handles these events.
    fn handled_elsewhere(&self) -> bool;
    /// Makes Rune's handler the one; false when it can't (off the main thread, another platform).
    fn install(&self) -> bool;
    fn remove(&self);
}

/// Where an incoming link or file batch goes, from launch until every window has started.
enum Funnel<T> {
    /// Nothing installed here (or the handler can't be): deliveries are kept for the first window
    /// whose app has the hook, as on Windows before the loop starts.
    Unprepared { kept: Vec<T> },
    /// The platform handler is Rune's; deliveries wait here for the first window with the hook.
    Launch { kept: Vec<T> },
    /// A window listens: deliveries go to the first one still running, in start order. Nothing
    /// waits for a later window, including after every window has started.
    Listening { listeners: Vec<(u64, Sink<T>)> },
    /// No handler is installed and no window listens: deliveries are dropped.
    Closed,
}

struct State<T> {
    funnel: Funnel<T>,
    next: u64,
}

/// Where incoming links (`T = String`) or file batches (`T = Vec<PathBuf>`) go.
pub(crate) struct Inbox<T: Send + 'static = String> {
    state: Mutex<State<T>>,
}

impl<T: Send + 'static> Inbox<T> {
    pub(crate) const fn new() -> Self {
        Inbox { state: Mutex::new(State { funnel: Funnel::Unprepared { kept: Vec::new() }, next: 0 }) }
    }

    /// Before the event loop: install the handler and keep deliveries until a window listens,
    /// unless something else handles them already.
    pub(crate) fn prepare(&self, glue: &dyn Glue) {
        let mut state = self.state.lock().unwrap();
        state.funnel = match std::mem::replace(&mut state.funnel, Funnel::Closed) {
            Funnel::Unprepared { kept } if !glue.handled_elsewhere() && glue.install() => Funnel::Launch { kept },
            funnel => funnel,
        };
    }

    pub(crate) fn listen_sink(&'static self, glue: &dyn Glue, sink: Sink<T>) -> Option<Listening<T>> {
        let mut state = self.state.lock().unwrap();
        let (mut listeners, kept) = match std::mem::replace(&mut state.funnel, Funnel::Closed) {
            // `Listening` and `Launch` already have the handler; `Unprepared` and `Closed`
            // install it here.
            Funnel::Listening { listeners } => (listeners, Vec::new()),
            Funnel::Launch { kept } => (Vec::new(), kept),
            Funnel::Unprepared { kept } => {
                if !glue.install() {
                    state.funnel = Funnel::Unprepared { kept };
                    return None;
                }
                (Vec::new(), kept)
            }
            Funnel::Closed => {
                if !glue.install() {
                    state.funnel = Funnel::Closed;
                    return None;
                }
                (Vec::new(), Vec::new())
            }
        };
        let id = state.next;
        state.next += 1;
        listeners.push((id, sink.clone()));
        state.funnel = Funnel::Listening { listeners };
        drop(state);
        for item in kept { sink(item); }
        Some(Listening { inbox: self, id })
    }

    /// Every window has started: stop keeping deliveries, and remove the handler if none listens.
    pub(crate) fn settle(&self, glue: &dyn Glue) {
        let (remove, dropped) = {
            let mut state = self.state.lock().unwrap();
            match std::mem::replace(&mut state.funnel, Funnel::Closed) {
                Funnel::Listening { listeners } if !listeners.is_empty() => {
                    state.funnel = Funnel::Listening { listeners };
                    (false, None)
                }
                old @ (Funnel::Launch { .. } | Funnel::Listening { .. }) => (true, Some(old)),
                old @ (Funnel::Unprepared { .. } | Funnel::Closed) => (false, Some(old)),
            }
        };
        if remove {
            glue.remove();
        }
        drop(dropped);
    }

    /// A delivery arrived: to the first listener, kept before one exists, else dropped.
    #[cfg_attr(not(any(test, target_os = "macos", target_os = "windows", target_os = "linux")), allow(dead_code))]
    pub(crate) fn receive(&self, item: T) {
        let _ = self.try_receive(item);
    }

    /// Like [`receive`](Self::receive), returning `true` if the item was delivered to an active
    /// listener or kept before [`settle`](Self::settle), and `false` if it was dropped.
    #[cfg_attr(not(any(test, target_os = "macos", target_os = "windows", target_os = "linux", target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn try_receive(&self, item: T) -> bool {
        let sink = {
            let mut state = self.state.lock().unwrap();
            match &mut state.funnel {
                Funnel::Unprepared { kept } | Funnel::Launch { kept } => {
                    kept.push(item);
                    return true;
                }
                Funnel::Listening { listeners } => match listeners.first() {
                    Some((_, sink)) => sink.clone(),
                    None => return false,
                },
                Funnel::Closed => return false,
            }
        };
        sink(item);
        true
    }
}

impl Inbox<String> {
    /// The links the app was launched with, ahead of any that arrived since.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux")), allow(dead_code))]
    pub(crate) fn launched(&self, urls: Vec<String>) {
        if urls.is_empty() { return; }
        let mut state = self.state.lock().unwrap();
        if let Funnel::Unprepared { kept } | Funnel::Launch { kept } = &mut state.funnel { kept.splice(0..0, urls); }
    }

    /// Sends links to `app`'s hook while the returned guard lives, after the links kept so far,
    /// if the app has the hook. Installs the handler if `prepare` didn't.
    #[inline]
    pub(crate) fn listen<S: 'static>(&'static self, app: &App<S>, glue: &dyn Glue) -> Option<Listening<String>> {
        let hook = app.on_open_url?;
        let handle: AppHandle<S> = app.handle();
        self.listen_sink(glue, Arc::new(move |url: String| {
            handle.update(move |s, tx| {
                #[cfg(feature = "hot")]
                crate::hot::patched_or_original!("on_open_url", hook, s, url.as_str(), tx);
                #[cfg(not(feature = "hot"))]
                hook(s, &url, tx);
            });
        }))
    }

    /// Sends CoreSpotlight item identifiers to `app`'s `on_spotlight_open` hook while the returned
    /// guard lives, after any identifiers kept before the window started, if the app has the hook.
    #[inline]
    pub(crate) fn listen_spotlight<S: 'static>(&'static self, app: &App<S>, glue: &dyn Glue) -> Option<Listening<String>> {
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
    #[inline]
    pub(crate) fn listen_files<S: 'static>(&'static self, app: &App<S>, glue: &dyn Glue) -> Option<Listening<Vec<PathBuf>>> {
        let hook = app.on_open_files?;
        let handle: AppHandle<S> = app.handle();
        self.listen_sink(glue, Arc::new(move |paths: Vec<PathBuf>| {
            handle.update(move |s, tx| {
                #[cfg(feature = "hot")]
                crate::hot::patched_or_original!("on_open_files", hook, s, paths.as_slice(), tx);
                #[cfg(not(feature = "hot"))]
                hook(s, &paths, tx);
            });
        }))
    }
}

impl Inbox<super::instance::LaunchArgs> {
    /// Sends secondary-instance launch payloads to `app`'s `on_open_args` hook while the returned
    /// guard lives, after any payloads kept before the window started, if the app has the hook.
    #[inline]
    pub(crate) fn listen_args<S: 'static>(&'static self, app: &App<S>, glue: &dyn Glue) -> Option<Listening<super::instance::LaunchArgs>> {
        app.on_open_args.as_ref()?;
        let core = app.shared.core.clone();
        self.listen_sink(glue, Arc::new(move |launch: super::instance::LaunchArgs| {
            core.push_open_args(launch);
        }))
    }
}

/// A window's place among one inbox's listeners; dropping it stops deliveries to that window.
pub(crate) struct Listening<T: Send + 'static = String> {
    inbox: &'static Inbox<T>,
    id: u64,
}

impl<T: Send + 'static> Drop for Listening<T> {
    fn drop(&mut self) {
        let removed = {
            let Ok(mut state) = self.inbox.state.lock() else { return };
            if let Funnel::Listening { listeners } = &mut state.funnel
                && let Some(pos) = listeners.iter().position(|(id, _)| *id == self.id)
            {
                Some(listeners.remove(pos))
            } else {
                None
            }
        };
        drop(removed);
    }
}

/// A window's place among the listeners for links (`App::on_open_url`), files
/// (`App::on_open_files`), forwarded secondary-instance arguments (`App::on_open_args`),
/// CoreSpotlight opens (`App::on_spotlight_open`), and incoming shared content (`App::on_share`),
/// held by its host; dropping it stops its deliveries.
#[derive(Default)]
pub(crate) struct Listeners {
    _urls: Option<Listening<String>>,
    _files: Option<Listening<Vec<PathBuf>>>,
    _args: Option<Listening<super::instance::LaunchArgs>>,
    _spotlight: Option<Listening<String>>,
    _shares: Option<Listening<crate::SharedContent>>,
    _services: Option<crate::app::service::ServiceListening>,
}

static INBOX: Inbox<String> = Inbox::new();
static FILES_INBOX: Inbox<Vec<PathBuf>> = Inbox::new();
static ARGS_INBOX: Inbox<super::instance::LaunchArgs> = Inbox::new();
static SPOTLIGHT_INBOX: Inbox<String> = Inbox::new();

struct NativeUrl;

impl Glue for NativeUrl {
    fn handled_elsewhere(&self) -> bool { platform::handled_elsewhere() }
    fn install(&self) -> bool { platform::install() }
    fn remove(&self) { platform::remove() }
}

struct NativeFiles;

impl Glue for NativeFiles {
    fn handled_elsewhere(&self) -> bool { platform::files_handled_elsewhere() }
    fn install(&self) -> bool { platform::files_install() }
    fn remove(&self) { platform::files_remove() }
}

struct NativeArgs;

impl Glue for NativeArgs {
    fn handled_elsewhere(&self) -> bool { false }
    fn install(&self) -> bool { cfg!(any(target_os = "windows", target_os = "linux", target_os = "macos")) }
    fn remove(&self) {}
}

struct NativeSpotlight;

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
pub(crate) fn prepare() {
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
pub(crate) fn receive(url: String) { INBOX.receive(url); }

/// Upper bound on a sanitized incoming mobile URL forwarded to `App::on_open_url` (16 KiB
/// accommodates OAuth callbacks with long tokens while rejecting unbounded payloads).
#[cfg_attr(not(any(target_os = "ios", target_os = "android", test)), allow(dead_code))]
pub(crate) const MAX_INCOMING_URL_LEN: usize = 16_384;

/// Validates and trims an incoming URL arriving from iOS or Android.
///
/// Custom app schemes (`myapp://...`), universal / App Links (`https://...`), `content://`, and
/// `file://` URLs are accepted when non-empty, within [`MAX_INCOMING_URL_LEN`] UTF-8 bytes, free
/// of control characters and embedded whitespace, not scheme-relative (`//...`), and starting with
/// a valid RFC 3986 scheme followed by a non-empty body.
#[cfg_attr(not(any(target_os = "ios", target_os = "android", test)), allow(dead_code))]
pub(crate) fn sanitize_incoming_url(raw: &str) -> Option<String> {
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
pub(crate) fn try_receive(url: String) -> bool { INBOX.try_receive(url) }

/// Files from `org.freedesktop.Application.Open` (Linux, `single_instance`).
#[cfg(target_os = "linux")]
pub(crate) fn receive_files(paths: Vec<PathBuf>) { FILES_INBOX.receive(paths); }

/// Raw arguments and caller `cwd` from a secondary launch (`single_instance`). Returns `true` if a
/// window listening with `App::on_open_args` took the payload (or it was buffered before startup
/// settled), `false` if no window listens.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
pub(crate) fn receive_args(launch: super::instance::LaunchArgs) -> bool { ARGS_INBOX.try_receive(launch) }

/// A CoreSpotlight item identifier from `application:continueUserActivity:restorationHandler:`.
/// Returns `true` if a window listening with `App::on_spotlight_open` took the identifier (or it
/// was buffered before startup settled), `false` if no window listens.
#[cfg(target_os = "macos")]
pub(crate) fn receive_spotlight_open(id: String) -> bool { SPOTLIGHT_INBOX.try_receive(id) }

/// For a starting window: its app's links, opened files, forwarded secondary-instance arguments,
/// and CoreSpotlight opens, while the guard lives.
pub(crate) fn listen<S: 'static>(app: &App<S>) -> Listeners {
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
pub(crate) fn settle() {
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
mod platform {
    pub(super) fn handled_elsewhere() -> bool { false }
    pub(super) fn install() -> bool { true }
    pub(super) fn remove() {}
    pub(super) fn files_handled_elsewhere() -> bool { false }
    pub(super) fn files_install() -> bool { cfg!(target_os = "linux") }
    pub(super) fn files_remove() {}
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux", target_os = "ios", target_os = "android")))]
mod platform {
    pub(super) fn handled_elsewhere() -> bool { false }
    pub(super) fn install() -> bool { false }
    pub(super) fn remove() {}
    pub(super) fn files_handled_elsewhere() -> bool { false }
    pub(super) fn files_install() -> bool { false }
    pub(super) fn files_remove() {}
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac;

#[cfg(test)]
#[path = "incoming_tests.rs"]
mod tests;
