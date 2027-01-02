//! Incoming remote-notification callbacks (iOS and macOS APNs device token / registration error
//! and push delivery with completion tokens).
//!
//! Apps attach hooks with [`crate::App::on_remote_notification_token`] and
//! [`crate::App::on_remote_notification`], request an APNs device token via
//! [`crate::Tx::register_remote_notifications`] (or `rune::ios::register_remote_notifications` on
//! iOS), and unregister via [`crate::Tx::unregister_remote_notifications`] (or
//! `rune::ios::unregister_remote_notifications` on iOS). Both hooks compile on every target as safe
//! no-ops off iOS and macOS, matching [`crate::App::on_open_url`] and
//! [`crate::App::on_memory_warning`].
//!
//! Deliveries before the app starts listening are buffered in FIFO order in a per-kind [`Channel`]
//! and flushed before the first frame. Once launch settles ([`settle`]), channels with no
//! registered listener move to `Closed` and drop buffered items outside the mutex; dropping an
//! uncompleted [`RemoteNotificationCompletion`] automatically reports
//! [`RemoteNotificationFetchResult::NoData`] so UIKit's completion block always runs once.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex};

use crate::app::{App, SharedCore};
use crate::el::Tx;
use crate::sync::lock_unpoisoned;

#[doc(hidden)] pub mod apple;

/// `App::on_remote_notification_token`'s hook.
#[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub type OnRemoteNotificationToken<S> =
    Box<dyn Fn(&mut S, Result<Vec<u8>, String>, &mut Tx)>;

/// `App::on_remote_notification`'s hook.
#[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub type OnRemoteNotification<S> =
    Box<dyn Fn(&mut S, String, RemoteNotificationCompletion, &mut Tx)>;

/// Outcome reported to UIKit's `application:didReceiveRemoteNotification:fetchCompletionHandler:`
/// (`UIBackgroundFetchResult`) through [`RemoteNotificationCompletion::finish`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RemoteNotificationFetchResult {
    /// New data was successfully fetched (`UIBackgroundFetchResultNewData = 0`).
    NewData,
    /// No new data was available (`UIBackgroundFetchResultNoData = 1`).
    ///
    /// Also reported automatically when a [`RemoteNotificationCompletion`] token is dropped
    /// without calling [`RemoteNotificationCompletion::finish`], or when no
    /// [`crate::App::on_remote_notification`] hook is registered.
    #[default]
    NoData,
    /// Attempting to fetch new data failed (`UIBackgroundFetchResultFailed = 2`).
    Failed,
}

impl RemoteNotificationFetchResult {
    /// UIKit's raw `UIBackgroundFetchResult` (`NSUInteger`) value.
    #[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub const fn to_raw_uikit(self) -> usize {
        match self {
            Self::NewData => 0,
            Self::NoData => 1,
            Self::Failed => 2,
        }
    }
}

#[doc(hidden)] pub type FetchCallback = Box<dyn FnOnce(RemoteNotificationFetchResult) + Send>;

/// Linear, `Send + Sync` completion token passed to
/// [`crate::App::on_remote_notification`] for iOS background / silent push deliveries
/// (`application:didReceiveRemoteNotification:fetchCompletionHandler:`).
///
/// Move this token onto a worker thread or async task when performing asynchronous work (such as
/// refreshing app state or updating a badge) and call [`Self::finish`] once done. Dropping the
/// token without calling [`Self::finish`] (including on early return or during a panic unwind)
/// completes automatically with [`RemoteNotificationFetchResult::NoData`], ensuring UIKit's
/// completion block runs exactly once.
pub struct RemoteNotificationCompletion {
    on_complete: Mutex<Option<FetchCallback>>,
}

impl RemoteNotificationCompletion {
    /// Creates a completion token backed by `on_complete`, which runs at most once.
    #[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn new(
        on_complete: impl FnOnce(RemoteNotificationFetchResult) + Send + 'static,
    ) -> Self {
        Self::from_boxed(Box::new(on_complete))
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[inline(never)]
    fn from_boxed(on_complete: FetchCallback) -> Self {
        Self {
            on_complete: Mutex::new(Some(on_complete)),
        }
    }

    /// Creates a no-op completion token (used on macOS, where AppKit has no fetch-completion handler,
    /// and when UIKit passes a null handler pointer).
    #[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn noop() -> Self {
        Self {
            on_complete: Mutex::new(None),
        }
    }

    /// Completes the remote-notification delivery with `result` and invokes UIKit's
    /// `fetchCompletionHandler` block once. Safe to call from any thread.
    pub fn finish(self, result: RemoteNotificationFetchResult) {
        self.complete(result);
    }

    fn complete(&self, result: RemoteNotificationFetchResult) {
        let callback = lock_unpoisoned(&self.on_complete).take();
        if let Some(callback) = callback {
            callback(result);
        }
    }
}

impl Drop for RemoteNotificationCompletion {
    fn drop(&mut self) {
        self.complete(RemoteNotificationFetchResult::NoData);
    }
}

impl fmt::Debug for RemoteNotificationCompletion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pending = lock_unpoisoned(&self.on_complete).is_some();
        f.debug_struct("RemoteNotificationCompletion")
            .field("pending", &pending)
            .finish()
    }
}

/// Incoming silent / background push payload (JSON-serialized `userInfo`) paired with its linear
/// completion token.
#[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct IncomingRemoteNotification {
    #[doc(hidden)] pub user_info_json: String,
    #[doc(hidden)] pub completion: RemoteNotificationCompletion,
}

#[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub type Sink<T> = Arc<dyn Fn(T) + Send + Sync>;

#[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub enum ChannelState<T> {
    Buffering(Vec<T>),
    Listening(Vec<(u64, Sink<T>)>),
    Closed,
}

#[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct ChannelInner<T> {
    state: ChannelState<T>,
    next: u64,
}

/// Buffered, ordered inbox for one category of incoming remote-notification callback.
///
/// Self-contained three-state funnel matching `open_url::incoming::ColdLaunchInbox` (with unit
/// filter and infallible attach) so `app::remote_notification` does not depend on `open_url`.
#[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct Channel<T: Send + 'static> {
    inner: Mutex<ChannelInner<T>>,
}

#[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
impl<T: Send + 'static> Channel<T> {
    #[doc(hidden)] pub const fn new() -> Self {
        Self {
            inner: Mutex::new(ChannelInner {
                state: ChannelState::Buffering(Vec::new()),
                next: 0,
            }),
        }
    }

    /// Marks startup as begun so incoming callbacks stay buffered until a listener attaches or
    /// [`Self::settle`] is called.
    #[doc(hidden)] pub fn prepare(&self) {}

    /// Subscribes `sink`, draining any buffered items in FIFO order outside the channel lock.
    #[doc(hidden)] pub fn listen(&'static self, sink: Sink<T>) -> ChannelGuard<T> {
        let (id, buffered) = {
            let mut inner = lock_unpoisoned(&self.inner);
            let (mut listeners, buffered) =
                match std::mem::replace(&mut inner.state, ChannelState::Closed) {
                    ChannelState::Buffering(kept) => (Vec::new(), kept),
                    ChannelState::Listening(listeners) => (listeners, Vec::new()),
                    ChannelState::Closed => (Vec::new(), Vec::new()),
                };
            let id = inner.next;
            inner.next = inner.next.wrapping_add(1);
            listeners.push((id, Arc::clone(&sink)));
            inner.state = ChannelState::Listening(listeners);
            (id, buffered)
        };
        for item in buffered {
            sink(item);
        }
        ChannelGuard { channel: self, id }
    }

    /// Ends launch-time buffering when no listener is registered, dropping any unconsumed items
    /// outside the mutex so completion tokens run without holding the lock.
    #[doc(hidden)] pub fn settle(&self) {
        let dropped = {
            let mut inner = lock_unpoisoned(&self.inner);
            match std::mem::replace(&mut inner.state, ChannelState::Closed) {
                ChannelState::Listening(listeners) if !listeners.is_empty() => {
                    inner.state = ChannelState::Listening(listeners);
                    Vec::new()
                }
                ChannelState::Buffering(kept) => kept,
                ChannelState::Listening(_) | ChannelState::Closed => Vec::new(),
            }
        };
        drop(dropped);
    }

    /// Delivers `item` to the first active listener, or buffers it before [`Self::settle`].
    /// Returns `true` if delivered or buffered, or `false` if dropped (outside the mutex).
    #[doc(hidden)] pub fn try_receive(&self, item: T) -> bool {
        let sink = {
            let mut inner = lock_unpoisoned(&self.inner);
            match &mut inner.state {
                ChannelState::Buffering(kept) => {
                    kept.push(item);
                    return true;
                }
                ChannelState::Listening(listeners) => {
                    if let Some((_, sink)) = listeners.first() {
                        Arc::clone(sink)
                    } else {
                        drop(inner);
                        drop(item);
                        return false;
                    }
                }
                ChannelState::Closed => {
                    drop(inner);
                    drop(item);
                    return false;
                }
            }
        };
        sink(item);
        true
    }
}

/// Subscription guard removing a host's listener on drop so the next listening host takes over.
#[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct ChannelGuard<T: Send + 'static> {
    channel: &'static Channel<T>,
    id: u64,
}

impl<T: Send + 'static> Drop for ChannelGuard<T> {
    fn drop(&mut self) {
        let removed = {
            let mut inner = lock_unpoisoned(&self.channel.inner);
            if let ChannelState::Listening(listeners) = &mut inner.state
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

/// Non-generic queue and subscription owner shared across all `RemoteNotificationHost<S>`.
#[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct RemoteNotificationQueues {
    pending_tokens: Arc<Mutex<VecDeque<Result<Vec<u8>, String>>>>,
    pending_notifications: Arc<Mutex<VecDeque<IncomingRemoteNotification>>>,
    token_guard: Option<ChannelGuard<Result<Vec<u8>, String>>>,
    notification_guard: Option<ChannelGuard<IncomingRemoteNotification>>,
}

#[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
impl RemoteNotificationQueues {
    #[inline(never)]
    fn subscribe(
        want_token: bool,
        want_notification: bool,
        core: &Arc<SharedCore>,
        token_channel: &'static Channel<Result<Vec<u8>, String>>,
        notification_channel: &'static Channel<IncomingRemoteNotification>,
    ) -> Self {
        let pending_tokens = Arc::new(Mutex::new(VecDeque::new()));
        let pending_notifications = Arc::new(Mutex::new(VecDeque::new()));

        let token_guard = want_token.then(|| {
            let queue = Arc::clone(&pending_tokens);
            let core = Arc::clone(core);
            token_channel.listen(Arc::new(move |result| {
                lock_unpoisoned(&queue).push_back(result);
                core.wake();
            }))
        });

        let notification_guard = want_notification.then(|| {
            let queue = Arc::clone(&pending_notifications);
            let core = Arc::clone(core);
            notification_channel.listen(Arc::new(move |note| {
                lock_unpoisoned(&queue).push_back(note);
                core.wake();
            }))
        });

        Self {
            pending_tokens,
            pending_notifications,
            token_guard,
            notification_guard,
        }
    }

    #[inline(never)]
    fn has_pending(&self) -> bool {
        !lock_unpoisoned(&self.pending_tokens).is_empty()
            || !lock_unpoisoned(&self.pending_notifications).is_empty()
    }

    #[inline(never)]
    fn take_pending(
        &self,
    ) -> (
        VecDeque<Result<Vec<u8>, String>>,
        VecDeque<IncomingRemoteNotification>,
    ) {
        let tokens = std::mem::take(&mut *lock_unpoisoned(&self.pending_tokens));
        let notifications = std::mem::take(&mut *lock_unpoisoned(&self.pending_notifications));
        (tokens, notifications)
    }

    #[inline(never)]
    fn shutdown(&mut self) {
        self.token_guard = None;
        self.notification_guard = None;
        let dropped_tokens = std::mem::take(&mut *lock_unpoisoned(&self.pending_tokens));
        let dropped_notes = std::mem::take(&mut *lock_unpoisoned(&self.pending_notifications));
        drop(dropped_tokens);
        drop(dropped_notes);
    }
}



/// Per-host owner of `App`'s remote-notification hooks, pending FIFO queues, and channel guards.
#[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct RemoteNotificationHost<S: 'static> {
    on_token: Option<OnRemoteNotificationToken<S>>,
    on_notification: Option<OnRemoteNotification<S>>,
    queues: RemoteNotificationQueues,
}

#[cfg_attr(not(any(target_os = "ios", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
impl<S: 'static> RemoteNotificationHost<S> {
    /// Extracts remote-notification hooks from `app` and subscribes them to the process channels.
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    #[doc(hidden)] pub fn from_app(app: &mut App<S>) -> Self {
        Self::from_app_with_channels(app, &TOKEN_CHANNEL, &NOTIFICATION_CHANNEL)
    }

    /// Subscribes `app`'s hooks to explicit `Channel` instances (used directly by unit tests to
    /// stay isolated from global statics).
    #[doc(hidden)] pub fn from_app_with_channels(
        app: &mut App<S>,
        token_channel: &'static Channel<Result<Vec<u8>, String>>,
        notification_channel: &'static Channel<IncomingRemoteNotification>,
    ) -> Self {
        let on_token = app.on_remote_notification_token.take();
        let on_notification = app.on_remote_notification.take();
        let queues = RemoteNotificationQueues::subscribe(
            on_token.is_some(),
            on_notification.is_some(),
            &app.shared.core,
            token_channel,
            notification_channel,
        );
        Self {
            on_token,
            on_notification,
            queues,
        }
    }

    /// Whether any token results or silent-push payloads are queued for delivery.
    #[inline]
    #[doc(hidden)] pub fn has_pending(&self) -> bool {
        self.queues.has_pending()
    }

    /// Runs every queued token callback and silent-push callback in FIFO order inside normal
    /// `Runtime::update` transactions. Mutexes are released before running user hooks so hooks
    /// can safely re-enter or trigger new registrations. Returns `true` if any callback ran.
    #[doc(hidden)] pub fn drain(&self, rt: &mut crate::Runtime<S>) -> bool {
        let (tokens, notifications) = self.queues.take_pending();
        let mut ran = false;

        if let Some(hook) = self.on_token.as_ref() {
            for result in tokens {
                rt.update(|s, tx| hook(s, result, tx));
                ran = true;
            }
        }
        if let Some(hook) = self.on_notification.as_ref() {
            for note in notifications {
                let IncomingRemoteNotification {
                    user_info_json,
                    completion,
                } = note;
                rt.update(|s, tx| hook(s, user_info_json, completion, tx));
                ran = true;
            }
        }
        ran
    }

    /// Like [`Self::drain`], dispatching against a desktop [`HostRuntime`](crate::app::shared_runtime::HostRuntime)
    /// and invoking `after` after each callback.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn drain_host(
        &self,
        rt: &mut crate::app::shared_runtime::HostRuntime<S>,
        mut after: impl FnMut(),
    ) -> bool {
        let (tokens, notifications) = self.queues.take_pending();
        let mut ran = false;
        if let Some(hook) = self.on_token.as_ref() {
            for result in tokens {
                rt.update(|s, tx| hook(s, result, tx));
                after();
                ran = true;
            }
        }
        if let Some(hook) = self.on_notification.as_ref() {
            for note in notifications {
                let IncomingRemoteNotification { user_info_json, completion } = note;
                rt.update(|s, tx| hook(s, user_info_json, completion, tx));
                after();
                ran = true;
            }
        }
        ran
    }

    /// Unsubscribes from both channels and drops any undelivered payloads outside the queue locks
    /// so queued [`RemoteNotificationCompletion`] tokens complete with `NoData` immediately.
    #[inline]
    #[doc(hidden)] pub fn shutdown(&mut self) {
        self.queues.shutdown();
    }
}

impl<S: 'static> Drop for RemoteNotificationHost<S> {
    fn drop(&mut self) {
        self.queues.shutdown();
    }
}

#[cfg(any(target_os = "ios", target_os = "macos"))]
static TOKEN_CHANNEL: Channel<Result<Vec<u8>, String>> = Channel::new();
#[cfg(any(target_os = "ios", target_os = "macos"))]
static NOTIFICATION_CHANNEL: Channel<IncomingRemoteNotification> = Channel::new();

/// Arms launch-time buffering before `UIApplicationMain` (iOS) or `NSApplication.run` (macOS).
#[cfg(any(target_os = "ios", target_os = "macos"))]
#[doc(hidden)] pub fn prepare() {
    TOKEN_CHANNEL.prepare();
    NOTIFICATION_CHANNEL.prepare();
}

/// Stops launch-time buffering once the root iOS window or scene has started, completing any
/// unconsumed silent pushes with [`RemoteNotificationFetchResult::NoData`].
#[cfg(any(target_os = "ios", target_os = "macos"))]
#[doc(hidden)] pub fn settle() {
    TOKEN_CHANNEL.settle();
    NOTIFICATION_CHANNEL.settle();
}

/// Delivers or buffers an APNs device token or registration error on iOS.
#[cfg(any(target_os = "ios", target_os = "macos"))]
#[doc(hidden)] pub fn try_receive_token(result: Result<Vec<u8>, String>) -> bool {
    TOKEN_CHANNEL.try_receive(result)
}

/// Delivers or buffers a silent / background remote notification on iOS. If dropped, `completion`
/// runs synchronously with [`RemoteNotificationFetchResult::NoData`].
#[cfg(any(target_os = "ios", target_os = "macos"))]
#[doc(hidden)] pub fn try_receive_notification(
    user_info_json: String,
    completion: RemoteNotificationCompletion,
) -> bool {
    NOTIFICATION_CHANNEL.try_receive(IncomingRemoteNotification {
        user_info_json,
        completion,
    })
}