//! Incoming macOS `NSServices` provider registration and delivery (`App::on_service`).
//!
//! Apps attach one or more service handlers with [`App::on_service`], naming the `NSMessage`
//! declared in their macOS bundle's `Info.plist` `NSServices` entry (for example
//! `"catchFromService"` for `-catchFromService:userData:error:`).
//!
//! On macOS, Rune registers each validated `<message>:userData:error:` selector dynamically on a
//! Rune-owned `NSObject` provider class (`RuneServicesProvider`) and installs it via
//! `[NSApp setServicesProvider:]` during startup **before `finishLaunching`** completes, so
//! cold-launch service requests are buffered and delivered once before the first frame (or
//! immediately on startup for windowless / `.accessory()` apps) without activating or stealing
//! focus. On non-macOS targets, native registration is a clean no-op while headless scripts can
//! still exercise handlers via `{"service": {"message": "...", ...}}`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::app::App;
use crate::el::Tx;
use crate::sync::lock_unpoisoned;

/// Maximum byte length of an `NSServices` `NSMessage` selector segment.
pub(crate) const MAX_SERVICE_MESSAGE_LEN: usize = 256;

/// Upper bound on cold-launch service requests buffered before a matching window starts listening.
const MAX_BUFFERED_SERVICES: usize = 64;

/// Owned payload copied synchronously from a macOS `NSServices` `NSPasteboard` (or supplied by a
/// headless script `{"service": ...}` event) and delivered to [`App::on_service`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ServiceInput {
    /// Plain UTF-8 text from the service pasteboard (`public.utf8-plain-text`).
    pub text: Option<String>,
    /// URLs from the service pasteboard (`public.url`).
    pub urls: Vec<String>,
    /// Local file paths resolved from file URLs on the service pasteboard (`public.file-url`).
    pub files: Vec<PathBuf>,
    /// Raw image bytes copied from the service pasteboard (`public.png` preferred, falling back
    /// to `public.tiff`).
    pub image: Option<Vec<u8>>,
    /// Optional `NSUserData` string from the `Info.plist` `NSServices` entry.
    pub user_data: Option<String>,
}

/// One queued service invocation routed through [`ServiceInbox`] and [`crate::app::SharedCore`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct ServiceRequest {
    pub(crate) message: String,
    pub(crate) input: ServiceInput,
}

/// A single [`App::on_service`] callback.
pub(crate) type OnService<S> = Box<dyn FnMut(&mut S, &ServiceInput, &mut Tx)>;

/// Per-window registry of [`App::on_service`] callbacks keyed by validated `NSMessage` name.
pub(crate) struct ServiceHandlers<S> {
    messages: Vec<String>,
    handlers: Vec<OnService<S>>,
}

impl<S> Default for ServiceHandlers<S> {
    fn default() -> Self {
        Self {
            messages: Vec::new(),
            handlers: Vec::new(),
        }
    }
}

impl<S> ServiceHandlers<S> {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn is_empty(&self) -> bool { self.messages.is_empty() }

    pub(crate) fn insert(&mut self, message: String, handler: OnService<S>) {
        if let Some(idx) = find_service_index(&self.messages, &message) {
            self.handlers[idx] = handler;
        } else {
            self.messages.push(message);
            self.handlers.push(handler);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn messages(&self) -> Vec<String> {
        self.messages.clone()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn collect_messages(&self, out: &mut Vec<String>) {
        collect_unique_service_messages(&self.messages, out);
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn has(&self, message: &str) -> bool {
        find_service_index(&self.messages, message).is_some()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn dispatch(&mut self, message: &str, state: &mut S, input: &ServiceInput, tx: &mut Tx) {
        if let Some(idx) = find_service_index(&self.messages, message) {
            (self.handlers[idx])(state, input, tx);
        }
    }
}

/// Validates `message` as a safe single-segment Objective-C selector name suitable for
/// `<message>:userData:error:`.
///
/// Rejects empty strings, strings longer than [`MAX_SERVICE_MESSAGE_LEN`] bytes, NUL bytes,
/// colons (`:`), whitespace, control characters, non-ASCII characters, leading digits, and
/// punctuation other than `_`.
pub(crate) fn is_valid_service_message(message: &str) -> bool {
    let bytes = message.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_SERVICE_MESSAGE_LEN {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes[1..].iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_')
}

impl<S: 'static> App<S> {
    /// macOS: registers an `NSServices` provider callback for `message` (the `NSMessage` declared
    /// in the app bundle's `Info.plist` `NSServices` entry, exposed to AppKit as
    /// `-<message>:userData:error:`).
    ///
    /// Multiple `.on_service(...)` calls with distinct message names dispatch independently to
    /// their respective handlers; repeating the same message name replaces its previous handler.
    /// Invalid selector segments (empty, NUL, `:`, whitespace, control characters, non-ASCII,
    /// leading digits, punctuation other than `_`, or longer than 256 bytes) are ignored safely
    /// without panicking.
    ///
    /// On macOS, Rune installs its services provider on `NSApplication` before `finishLaunching`
    /// completes, copies `text`, `urls`, `files`, `image`, and `user_data` synchronously out of
    /// AppKit's `NSPasteboard` before returning, buffers cold-launch invocations until a window
    /// listening for `message` starts, and delivers them in arrival order on the main thread
    /// without activating the app or stealing focus (including in `.windowless()` and
    /// `.accessory()` apps). Declaring `NSServices` in `Info.plist` stays the app's
    /// responsibility.
    ///
    /// On non-macOS targets, native registration is a no-op; headless scripts can still deliver
    /// service events with `{"service": {"message": "...", "text": "...", "urls": [...], "files": [...], "user_data": "..."}}`.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, ServiceInput, el};
    ///
    /// let spec = AppSpec::new("Capture", (480.0, 320.0), Vec::<ServiceInput>::new, |_, _| el());
    /// let _app = App::new(spec).on_service("catchFromService", |inbox, input, _| {
    ///     inbox.push(input.clone());
    /// });
    /// ```
    pub fn on_service(
        mut self,
        message: impl Into<String>,
        handler: impl FnMut(&mut S, &ServiceInput, &mut Tx) + 'static,
    ) -> Self {
        self.on_service_boxed(message.into(), Box::new(handler));
        self
    }

    #[inline(never)]
    fn on_service_boxed(&mut self, message: String, handler: OnService<S>) {
        if let Some(message) = validate_service_message_core(message) {
            self.on_services.insert(message, handler);
        }
    }

    /// Collects all unique validated service message names declared on this app and its attached
    /// secondary windows, preserving first-seen order.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    #[inline]
    pub(crate) fn collect_service_messages(&self) -> Vec<String> {
        collect_app_service_messages(&self.on_services.messages, &self.windows)
    }
}

#[inline(never)]
fn find_service_index(messages: &[String], message: &str) -> Option<usize> {
    messages.iter().position(|m| m == message)
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline(never)]
fn collect_unique_service_messages(messages: &[String], out: &mut Vec<String>) {
    for msg in messages {
        if !out.iter().any(|existing| existing == msg) {
            out.push(msg.clone());
        }
    }
}

#[inline(never)]
fn validate_service_message_core(message: String) -> Option<String> {
    if !is_valid_service_message(&message) {
        eprintln!("rune: ignoring invalid App::on_service message {message:?}");
        return None;
    }
    Some(message)
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
#[inline(never)]
fn collect_app_service_messages(
    own: &[String],
    windows: &[crate::AnyWindowSpec],
) -> Vec<String> {
    let mut out = Vec::new();
    collect_unique_service_messages(own, &mut out);
    for win in windows {
        win.collect_service_messages(&mut out);
    }
    out
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
type Sink = Arc<dyn Fn(ServiceRequest) + Send + Sync>;

/// Platform glue backing [`ServiceInbox`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) trait ServiceGlue {
    /// Returns `true` when the app already installed its own non-Rune services provider.
    fn handled_elsewhere(&self) -> bool;
    /// Registers `messages` and installs Rune's provider; returns `false` when unavailable.
    fn install(&self, messages: &[String]) -> bool;
    /// Removes Rune's services provider if it is still installed.
    fn remove(&self);
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct Listener {
    id: u64,
    messages: Vec<String>,
    sink: Sink,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum Funnel {
    Unprepared {
        kept: Vec<ServiceRequest>,
    },
    Launch {
        kept: Vec<ServiceRequest>,
    },
    Listening {
        listeners: Vec<Listener>,
        kept: Vec<ServiceRequest>,
        launching: bool,
    },
    Closed,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct State {
    funnel: Funnel,
    next: u64,
}

/// Incoming `NSServices` inbox with cold-launch buffering, per-message routing, and multi-window
/// failover matching [`crate::open_url::incoming::Inbox`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct ServiceInbox {
    state: Mutex<State>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl ServiceInbox {
    pub(crate) const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                funnel: Funnel::Unprepared { kept: Vec::new() },
                next: 0,
            }),
        }
    }

    /// Before the event loop calls `finishLaunching`: install the provider for `messages` unless
    /// something else already owns `NSApplication.servicesProvider`.
    pub(crate) fn prepare(&self, messages: &[String], glue: &dyn ServiceGlue) {
        let valid = filter_valid(messages);
        if valid.is_empty() {
            return;
        }
        let mut state = lock_unpoisoned(&self.state);
        state.funnel = match std::mem::replace(&mut state.funnel, Funnel::Closed) {
            Funnel::Unprepared { kept } => {
                if !glue.handled_elsewhere() && glue.install(&valid) {
                    Funnel::Launch { kept }
                } else {
                    Funnel::Unprepared { kept }
                }
            }
            Funnel::Launch { kept } => {
                let _ = glue.install(&valid);
                Funnel::Launch { kept }
            }
            Funnel::Listening { listeners, kept, launching } => {
                let _ = glue.install(&valid);
                Funnel::Listening { listeners, kept, launching }
            }
            Funnel::Closed => Funnel::Closed,
        };
    }

    /// Subscribes a window's handlers for `messages` while the returned guard lives, flushing any
    /// matching buffered cold-launch requests in FIFO order.
    pub(crate) fn listen_sink(
        &'static self,
        messages: Vec<String>,
        glue: &dyn ServiceGlue,
        sink: Sink,
    ) -> Option<ServiceListening> {
        let valid = filter_valid(&messages);
        if valid.is_empty() {
            return None;
        }
        let mut state = lock_unpoisoned(&self.state);
        let (mut listeners, mut kept, launching) = match std::mem::replace(&mut state.funnel, Funnel::Closed) {
            Funnel::Unprepared { kept } => {
                if !glue.install(&valid) {
                    state.funnel = Funnel::Unprepared { kept };
                    return None;
                }
                (Vec::new(), kept, true)
            }
            Funnel::Launch { kept } => {
                if !glue.install(&valid) {
                    state.funnel = Funnel::Launch { kept };
                    return None;
                }
                (Vec::new(), kept, true)
            }
            Funnel::Listening { listeners, kept, launching } => {
                if !glue.install(&valid) {
                    state.funnel = Funnel::Listening { listeners, kept, launching };
                    return None;
                }
                (listeners, kept, launching)
            }
            Funnel::Closed => {
                if !glue.install(&valid) {
                    state.funnel = Funnel::Closed;
                    return None;
                }
                (Vec::new(), Vec::new(), false)
            }
        };
        let matched: Vec<_> = kept
            .extract_if(.., |item| valid.iter().any(|m| m == &item.message))
            .collect();
        if kept.is_empty() {
            kept.shrink_to(0);
        }
        let id = state.next;
        state.next = state.next.wrapping_add(1);
        listeners.push(Listener { id, messages: valid, sink: Arc::clone(&sink) });
        state.funnel = Funnel::Listening { listeners, kept, launching };
        drop(state);
        for item in matched {
            sink(item);
        }
        Some(ServiceListening { inbox: self, id })
    }

    /// Routes matching service invocations into `app`'s shared update queue while the guard lives.
    #[inline]
    pub(crate) fn listen<S: 'static>(
        &'static self,
        app: &App<S>,
        glue: &dyn ServiceGlue,
    ) -> Option<ServiceListening> {
        self.listen_core(&app.on_services.messages, &app.shared.core, glue)
    }

    #[inline(never)]
    fn listen_core(
        &'static self,
        messages: &[String],
        core: &Arc<crate::app::SharedCore>,
        glue: &dyn ServiceGlue,
    ) -> Option<ServiceListening> {
        if messages.is_empty() {
            return None;
        }
        let messages = messages.to_vec();
        let core = Arc::clone(core);
        self.listen_sink(messages, glue, Arc::new(move |req| core.push_service(req)))
    }

    /// Every initial window has started: stop buffering unmatched requests and remove the provider
    /// if no window listens.
    pub(crate) fn settle(&self, glue: &dyn ServiceGlue) {
        let (dropped, remove) = {
            let mut state = lock_unpoisoned(&self.state);
            match std::mem::replace(&mut state.funnel, Funnel::Closed) {
                Funnel::Listening { listeners, kept, .. } if !listeners.is_empty() => {
                    state.funnel = Funnel::Listening { listeners, kept: Vec::new(), launching: false };
                    (kept, false)
                }
                Funnel::Launch { kept } | Funnel::Listening { kept, .. } => (kept, true),
                Funnel::Unprepared { kept } => (kept, false),
                Funnel::Closed => (Vec::new(), false),
            }
        };
        drop(dropped);
        if remove {
            glue.remove();
        }
    }

    /// Event-loop teardown: clears any installed provider and resets the inbox for subsequent runs.
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    pub(crate) fn shutdown(&self, glue: &dyn ServiceGlue) {
        let (dropped, remove) = {
            let mut state = lock_unpoisoned(&self.state);
            match std::mem::replace(&mut state.funnel, Funnel::Unprepared { kept: Vec::new() }) {
                Funnel::Launch { kept } | Funnel::Listening { kept, .. } => (kept, true),
                Funnel::Unprepared { kept } => (kept, false),
                Funnel::Closed => (Vec::new(), false),
            }
        };
        drop(dropped);
        if remove {
            glue.remove();
        }
    }

    /// Delivers `req` to the first active listener handling `req.message`, buffers it before
    /// [`settle`](Self::settle) (up to [`MAX_BUFFERED_SERVICES`]), or drops it and returns `false`.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub(crate) fn try_receive(&self, req: ServiceRequest) -> bool {
        if !is_valid_service_message(&req.message) {
            return false;
        }
        let sink = {
            let mut state = lock_unpoisoned(&self.state);
            match &mut state.funnel {
                Funnel::Unprepared { kept } | Funnel::Launch { kept } => {
                    if kept.len() >= MAX_BUFFERED_SERVICES {
                        return false;
                    }
                    kept.push(req);
                    return true;
                }
                Funnel::Listening { listeners, kept, launching } => {
                    if let Some(listener) = listeners
                        .iter()
                        .find(|l| l.messages.iter().any(|m| m == &req.message))
                    {
                        Arc::clone(&listener.sink)
                    } else if *launching && kept.len() < MAX_BUFFERED_SERVICES {
                        kept.push(req);
                        return true;
                    } else {
                        return false;
                    }
                }
                Funnel::Closed => return false,
            }
        };
        sink(req);
        true
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn filter_valid(messages: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(messages.len());
    for msg in messages {
        if is_valid_service_message(msg) && !out.iter().any(|existing| existing == msg) {
            out.push(msg.clone());
        }
    }
    out
}

/// Guard representing one window's service subscriptions; dropping it stops further deliveries to
/// that window and hands off to the next matching listener.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct ServiceListening {
    inbox: &'static ServiceInbox,
    id: u64,
}

impl Drop for ServiceListening {
    fn drop(&mut self) {
        let mut state = lock_unpoisoned(&self.inbox.state);
        if let Funnel::Listening { listeners, .. } = &mut state.funnel {
            listeners.retain(|l| l.id != self.id);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
static SERVICE_INBOX: ServiceInbox = ServiceInbox::new();

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct NativeServices;

impl ServiceGlue for NativeServices {
    fn handled_elsewhere(&self) -> bool {
        #[cfg(target_os = "macos")]
        { crate::platform::macos::services::handled_elsewhere() }
        #[cfg(not(target_os = "macos"))]
        { false }
    }

    fn install(&self, messages: &[String]) -> bool {
        #[cfg(target_os = "macos")]
        { crate::platform::macos::services::install(messages) }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = messages;
            false
        }
    }

    fn remove(&self) {
        #[cfg(target_os = "macos")]
        crate::platform::macos::services::remove();
    }
}

/// Installs the macOS services provider for `messages` before `finishLaunching` completes.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
pub(crate) fn prepare(messages: &[String]) {
    SERVICE_INBOX.prepare(messages, &NativeServices);
}

/// Subscribes a starting window's [`App::on_service`] handlers.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn listen<S: 'static>(app: &App<S>) -> Option<ServiceListening> {
    SERVICE_INBOX.listen(app, &NativeServices)
}

/// Finishes cold-launch service buffering after every initial window has started.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn settle() {
    SERVICE_INBOX.settle(&NativeServices);
}

/// Clears the macOS services provider on event-loop exit.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
pub(crate) fn shutdown() {
    SERVICE_INBOX.shutdown(&NativeServices);
}

/// Enqueues a service invocation extracted on macOS into the global inbox.
#[cfg(target_os = "macos")]
pub(crate) fn receive(req: ServiceRequest) -> bool {
    SERVICE_INBOX.try_receive(req)
}
