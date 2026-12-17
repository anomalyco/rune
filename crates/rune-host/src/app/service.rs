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
use std::sync::Arc;

use crate::app::App;
use crate::el::Tx;
// `ColdLaunchInbox`, `ColdLaunchGuard`, and `Sink` live in `cold_launch` at EOF so
// `app::service` has no upward dependency on `open_url::incoming` (which re-exports them).

/// Maximum byte length of an `NSServices` `NSMessage` selector segment.
#[doc(hidden)] pub const MAX_SERVICE_MESSAGE_LEN: usize = 256;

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
#[doc(hidden)] pub struct ServiceRequest {
    #[doc(hidden)] pub message: String,
    #[doc(hidden)] pub input: ServiceInput,
}

/// A single [`App::on_service`] callback.
#[doc(hidden)] pub type OnService<S> = Box<dyn FnMut(&mut S, &ServiceInput, &mut Tx)>;

/// Per-window registry of [`App::on_service`] callbacks keyed by validated `NSMessage` name.
#[doc(hidden)] pub struct ServiceHandlers<S> {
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
    #[doc(hidden)] pub fn is_empty(&self) -> bool { self.messages.is_empty() }

    #[doc(hidden)] pub fn insert(&mut self, message: String, handler: OnService<S>) {
        if let Some(idx) = find_service_index(&self.messages, &message) {
            self.handlers[idx] = handler;
        } else {
            self.messages.push(message);
            self.handlers.push(handler);
        }
    }

    #[allow(dead_code)]
    #[doc(hidden)] pub fn messages(&self) -> Vec<String> {
        self.messages.clone()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn collect_messages(&self, out: &mut Vec<String>) {
        collect_unique_service_messages(&self.messages, out);
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn has(&self, message: &str) -> bool {
        find_service_index(&self.messages, message).is_some()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn dispatch(&mut self, message: &str, state: &mut S, input: &ServiceInput, tx: &mut Tx) {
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
#[doc(hidden)] pub fn is_valid_service_message(message: &str) -> bool {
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
    #[doc(hidden)] pub fn collect_service_messages(&self) -> Vec<String> {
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

/// Platform glue backing [`ServiceInbox`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub trait ServiceGlue {
    /// Returns `true` when the app already installed its own non-Rune services provider.
    fn handled_elsewhere(&self) -> bool;
    /// Registers `messages` and installs Rune's provider; returns `false` when unavailable.
    fn install(&self, messages: &[String]) -> bool;
    /// Removes Rune's services provider if it is still installed.
    fn remove(&self);
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn matches_service(messages: &Vec<String>, req: &ServiceRequest) -> bool {
    messages.iter().any(|m| m == &req.message)
}

/// Incoming `NSServices` inbox with cold-launch buffering, per-message routing, and multi-window
/// failover matching [`crate::open_url::incoming::Inbox`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub struct ServiceInbox {
    inner: ColdLaunchInbox<ServiceRequest, Vec<String>>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl ServiceInbox {
    #[doc(hidden)] pub const fn new() -> Self {
        Self { inner: ColdLaunchInbox::new() }
    }

    /// Before the event loop calls `finishLaunching`: install the provider for `messages` unless
    /// something else already owns `NSApplication.servicesProvider`.
    #[doc(hidden)] pub fn prepare(&self, messages: &[String], glue: &dyn ServiceGlue) {
        let valid = filter_valid(messages);
        if valid.is_empty() {
            return;
        }
        self.inner
            .prepare_with(true, || glue.handled_elsewhere(), || glue.install(&valid));
    }

    /// Subscribes a window's handlers for `messages` while the returned guard lives, flushing any
    /// matching buffered cold-launch requests in FIFO order.
    #[doc(hidden)] pub fn listen_sink(
        &'static self,
        messages: Vec<String>,
        glue: &dyn ServiceGlue,
        sink: Sink<ServiceRequest>,
    ) -> Option<ServiceListening> {
        let valid = filter_valid(&messages);
        if valid.is_empty() {
            return None;
        }
        let install_msgs = valid.clone();
        self.inner.listen_with(
            true,
            true,
            valid,
            || glue.install(&install_msgs),
            matches_service,
            sink,
        )
    }

    /// Routes matching service invocations into `app`'s shared update queue while the guard lives.
    #[inline]
    #[doc(hidden)] pub fn listen<S: 'static>(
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
    #[doc(hidden)] pub fn settle(&self, glue: &dyn ServiceGlue) {
        self.inner.settle_with(|| glue.remove());
    }

    /// Event-loop teardown: clears any installed provider and resets the inbox for subsequent runs.
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    #[doc(hidden)] pub fn shutdown(&self, glue: &dyn ServiceGlue) {
        self.inner.shutdown_with(|| glue.remove());
    }

    /// Delivers `req` to the first active listener handling `req.message`, buffers it before
    /// [`settle`](Self::settle) (up to [`MAX_BUFFERED_SERVICES`]), or drops it and returns `false`.
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
    #[doc(hidden)] pub fn try_receive(&self, req: ServiceRequest) -> bool {
        if !is_valid_service_message(&req.message) {
            return false;
        }
        self.inner
            .try_receive_with(req, Some(MAX_BUFFERED_SERVICES), matches_service)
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
#[doc(hidden)] pub type ServiceListening = ColdLaunchGuard<ServiceRequest, Vec<String>>;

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
#[doc(hidden)] pub fn prepare(messages: &[String]) {
    SERVICE_INBOX.prepare(messages, &NativeServices);
}

/// Subscribes a starting window's [`App::on_service`] handlers.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn listen<S: 'static>(app: &App<S>) -> Option<ServiceListening> {
    SERVICE_INBOX.listen(app, &NativeServices)
}

/// Finishes cold-launch service buffering after every initial window has started.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn settle() {
    SERVICE_INBOX.settle(&NativeServices);
}

/// Clears the macOS services provider on event-loop exit.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
#[doc(hidden)] pub fn shutdown() {
    SERVICE_INBOX.shutdown(&NativeServices);
}

/// Enqueues a service invocation extracted on macOS into the global inbox.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn receive(req: ServiceRequest) -> bool {
    SERVICE_INBOX.try_receive(req)
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
mod cold_launch {
    use std::sync::{Arc, Mutex};

    #[doc(hidden)] pub type Sink<T> = Arc<dyn Fn(T) + Send + Sync>;

    #[doc(hidden)] pub struct ListenerEntry<T, F> {
        id: u64,
        filter: F,
        sink: Sink<T>,
    }

    /// Shared four-state cold-launch funnel used by incoming URLs/files/args/shares, macOS
    /// `NSServices`, and iOS remote notifications.
    #[doc(hidden)] pub enum Funnel<T, F> {
        /// Before `prepare`: deliveries are buffered for the first matching listener.
        Unprepared { kept: Vec<T> },
        /// The platform handler is installed; deliveries wait for the first matching listener.
        Launch { kept: Vec<T> },
        /// One or more hosts listen: deliveries route to the first matching listener in registration
        /// order; unmatched items may stay buffered while `launching` is true until `settle`.
        Listening {
            listeners: Vec<ListenerEntry<T, F>>,
            kept: Vec<T>,
            launching: bool,
        },
        /// Launch settled with no active listener; deliveries are dropped outside the lock.
        Closed,
    }

    #[doc(hidden)] pub struct FunnelState<T, F> {
        funnel: Funnel<T, F>,
        next: u64,
    }

    /// Generic cold-launch delivery funnel with ordered buffering, optional per-listener filtering,
    /// multi-window failover, and lock-free delivery/drop semantics.
    #[doc(hidden)] pub struct ColdLaunchInbox<T: Send + 'static, F: Send + 'static = ()> {
        state: Mutex<FunnelState<T, F>>,
    }

    impl<T: Send + 'static, F: Send + 'static> ColdLaunchInbox<T, F> {
        #[doc(hidden)] pub const fn new() -> Self {
            Self {
                state: Mutex::new(FunnelState {
                    funnel: Funnel::Unprepared { kept: Vec::new() },
                    next: 0,
                }),
            }
        }

        #[doc(hidden)] pub fn prepare_with(
            &self,
            reinstall_when_active: bool,
            handled_elsewhere: impl FnOnce() -> bool,
            mut install: impl FnMut() -> bool,
        ) {
            let mut state = crate::sync::lock_unpoisoned(&self.state);
            state.funnel = match std::mem::replace(&mut state.funnel, Funnel::Closed) {
                Funnel::Unprepared { kept } if !handled_elsewhere() && install() => {
                    Funnel::Launch { kept }
                }
                Funnel::Launch { kept } => {
                    if reinstall_when_active {
                        let _ = install();
                    }
                    Funnel::Launch { kept }
                }
                Funnel::Listening { listeners, kept, launching } => {
                    if reinstall_when_active {
                        let _ = install();
                    }
                    Funnel::Listening { listeners, kept, launching }
                }
                funnel => funnel,
            };
        }

        #[doc(hidden)] pub fn listen_with(
            &'static self,
            always_install: bool,
            keep_unmatched_during_launch: bool,
            filter: F,
            mut install: impl FnMut() -> bool,
            matches: impl Fn(&F, &T) -> bool,
            sink: Sink<T>,
        ) -> Option<ColdLaunchGuard<T, F>> {
            let mut state = crate::sync::lock_unpoisoned(&self.state);
            let (mut listeners, mut kept, launching) =
                match std::mem::replace(&mut state.funnel, Funnel::Closed) {
                    Funnel::Listening { listeners, kept, launching } => {
                        if always_install && !install() {
                            state.funnel = Funnel::Listening { listeners, kept, launching };
                            return None;
                        }
                        (listeners, kept, launching)
                    }
                    Funnel::Launch { kept } => {
                        if always_install && !install() {
                            state.funnel = Funnel::Launch { kept };
                            return None;
                        }
                        (Vec::new(), kept, keep_unmatched_during_launch)
                    }
                    Funnel::Unprepared { kept } => {
                        if !install() {
                            state.funnel = Funnel::Unprepared { kept };
                            return None;
                        }
                        (Vec::new(), kept, keep_unmatched_during_launch)
                    }
                    Funnel::Closed => {
                        if !install() {
                            state.funnel = Funnel::Closed;
                            return None;
                        }
                        (Vec::new(), Vec::new(), false)
                    }
                };
            let matched: Vec<T> = if keep_unmatched_during_launch {
                let drained = kept.extract_if(.., |item| matches(&filter, item)).collect();
                if kept.is_empty() {
                    kept.shrink_to(0);
                }
                drained
            } else {
                std::mem::take(&mut kept)
            };
            let id = state.next;
            state.next = state.next.wrapping_add(1);
            listeners.push(ListenerEntry {
                id,
                filter,
                sink: Arc::clone(&sink),
            });
            state.funnel = Funnel::Listening { listeners, kept, launching };
            drop(state);
            for item in matched {
                sink(item);
            }
            Some(ColdLaunchGuard { inbox: self, id })
        }

        #[doc(hidden)] pub fn settle_with(&self, remove: impl FnOnce()) {
            let (should_remove, dropped) = {
                let mut state = crate::sync::lock_unpoisoned(&self.state);
                match std::mem::replace(&mut state.funnel, Funnel::Closed) {
                    Funnel::Listening { listeners, kept, .. } if !listeners.is_empty() => {
                        state.funnel = Funnel::Listening {
                            listeners,
                            kept: Vec::new(),
                            launching: false,
                        };
                        (false, kept)
                    }
                    Funnel::Launch { kept } | Funnel::Listening { kept, .. } => (true, kept),
                    Funnel::Unprepared { kept } => (false, kept),
                    Funnel::Closed => (false, Vec::new()),
                }
            };
            drop(dropped);
            if should_remove {
                remove();
            }
        }

        #[doc(hidden)] pub fn shutdown_with(&self, remove: impl FnOnce()) {
            let (should_remove, dropped) = {
                let mut state = crate::sync::lock_unpoisoned(&self.state);
                match std::mem::replace(
                    &mut state.funnel,
                    Funnel::Unprepared { kept: Vec::new() },
                ) {
                    Funnel::Launch { kept } | Funnel::Listening { kept, .. } => (true, kept),
                    Funnel::Unprepared { kept } => (false, kept),
                    Funnel::Closed => (false, Vec::new()),
                }
            };
            drop(dropped);
            if should_remove {
                remove();
            }
        }

        #[doc(hidden)] pub fn try_receive_with(
            &self,
            item: T,
            max_buffered: Option<usize>,
            matches: impl Fn(&F, &T) -> bool,
        ) -> bool {
            let sink = {
                let mut state = crate::sync::lock_unpoisoned(&self.state);
                match &mut state.funnel {
                    Funnel::Unprepared { kept } | Funnel::Launch { kept } => {
                        if max_buffered.is_none_or(|cap| kept.len() < cap) {
                            kept.push(item);
                            return true;
                        }
                        drop(state);
                        drop(item);
                        return false;
                    }
                    Funnel::Listening { listeners, kept, launching } => {
                        if let Some(listener) = listeners.iter().find(|l| matches(&l.filter, &item)) {
                            Arc::clone(&listener.sink)
                        } else if *launching && max_buffered.is_none_or(|cap| kept.len() < cap) {
                            kept.push(item);
                            return true;
                        } else {
                            drop(state);
                            drop(item);
                            return false;
                        }
                    }
                    Funnel::Closed => {
                        drop(state);
                        drop(item);
                        return false;
                    }
                }
            };
            sink(item);
            true
        }

        #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
        #[doc(hidden)] pub fn prepend_launched(&self, items: Vec<T>) {
            if items.is_empty() {
                return;
            }
            let mut state = crate::sync::lock_unpoisoned(&self.state);
            if let Funnel::Unprepared { kept } | Funnel::Launch { kept } = &mut state.funnel {
                kept.splice(0..0, items);
            }
        }
    }

    /// Subscription guard removing a listener from its [`ColdLaunchInbox`] on drop (outside the lock).
    #[doc(hidden)] pub struct ColdLaunchGuard<T: Send + 'static, F: Send + 'static = ()> {
        inbox: &'static ColdLaunchInbox<T, F>,
        id: u64,
    }

    impl<T: Send + 'static, F: Send + 'static> Drop for ColdLaunchGuard<T, F> {
        fn drop(&mut self) {
            let removed = {
                let mut state = crate::sync::lock_unpoisoned(&self.inbox.state);
                if let Funnel::Listening { listeners, .. } = &mut state.funnel
                    && let Some(pos) = listeners.iter().position(|l| l.id == self.id)
                {
                    Some(listeners.remove(pos))
                } else {
                    None
                }
            };
            drop(removed);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub use cold_launch::{ColdLaunchGuard, ColdLaunchInbox, Sink};
