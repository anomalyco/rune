//! AT-SPI2 for a surface: `rune_a11y::linux::Adapter` registers the app on the accessibility
//! bus once the desktop turns it on, with each surface as one of its windows. It needs no window
//! handle, so layer-shell overlays have a tree too.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune_a11y::Rect;
use rune_a11y::linux::PendingMessages;
use rune_runtime::a11y::batch::{A11yCommitBatch, RecycledBatchBufs};

use super::worker::{QueuedBatch, UrgentA11yOp, WorkerTarget};
use crate::a11y::{Actions, Activation, Deactivation};

#[doc(hidden)] pub struct Adapter {
    inner: Arc<Mutex<rune_a11y::linux::Adapter>>,
}

struct LinuxCommit<'a> {
    adapter: &'a mut rune_a11y::linux::Adapter,
    pending: Option<PendingMessages>,
}

impl crate::a11y::tree::TreeCommitTarget for LinuxCommit<'_> {
    fn commit_full(
        &mut self,
        shared: &mut rune_a11y::SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut rune_a11y::A11yTree),
        apply_diff: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
    ) {
        self.pending = self
            .adapter
            .commit_shared_full_deferred(shared, apply_reset, apply_diff);
    }

    fn commit_delta(
        &mut self,
        shared: &mut rune_a11y::SharedA11yTree,
        apply: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
    ) {
        self.pending = self.adapter.commit_shared_delta_deferred(shared, apply);
    }
}

fn rect_from_xywh(r: [f64; 4]) -> Rect {
    Rect {
        x0: r[0],
        y0: r[1],
        x1: r[0] + r[2],
        y1: r[1] + r[3],
    }
}

/// Off-thread worker target executing Linux AT-SPI2 commits and pushing `Message`s into
/// `WakeSender<Message>` after dropping `SharedA11yTree::write()` and `AdapterState` locks.
pub(crate) struct UnixWorkerTarget {
    inner: Arc<Mutex<rune_a11y::linux::Adapter>>,
    tree: rune_a11y::SharedA11yTree,
    wake: crate::Waker,
}

impl WorkerTarget for UnixWorkerTarget {
    type ThreadGuard = ();

    fn enter_thread(&self) {}

    fn apply_urgent(&mut self, op: UrgentA11yOp, shutting_down: &AtomicBool) {
        if shutting_down.load(Ordering::Acquire) {
            return;
        }
        match op {
            UrgentA11yOp::HostFocus { focused, .. } => {
                let pending = self
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .update_window_focus_state_deferred(focused);
                if let Some(pending) = pending {
                    pending.flush_until(shutting_down);
                }
            }
            UrgentA11yOp::Bounds { outer, inner } => {
                self.inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .set_root_window_bounds(rect_from_xywh(outer), rect_from_xywh(inner));
            }
            UrgentA11yOp::FocusOnly { focus } => {
                self.apply_batch(
                    QueuedBatch {
                        batch: A11yCommitBatch::FocusOnly { focus },
                        host_focus: None,
                        motion: false,
                    },
                    shutting_down,
                );
            }
            UrgentA11yOp::AnnounceOnly { focus, pass, print, announcer } => {
                self.apply_batch(
                    QueuedBatch {
                        batch: A11yCommitBatch::AnnounceOnly { focus, pass, print, announcer },
                        host_focus: None,
                        motion: false,
                    },
                    shutting_down,
                );
            }
        }
    }

    fn apply_batch(&mut self, queued: QueuedBatch, shutting_down: &AtomicBool) {
        let mut scratch = RecycledBatchBufs::default();
        self.apply_batch_recycling(queued, &mut scratch, shutting_down);
    }

    fn apply_batch_recycling(
        &mut self,
        mut queued: QueuedBatch,
        recycle: &mut RecycledBatchBufs,
        shutting_down: &AtomicBool,
    ) {
        if shutting_down.load(Ordering::Acquire) {
            return;
        }
        queued.batch.expand_deferred();
        if shutting_down.load(Ordering::Acquire) {
            return;
        }
        let (pending, needs_reconcile) = {
            let mut adapter = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut commit = LinuxCommit {
                adapter: &mut adapter,
                pending: None,
            };
            let outcome = queued
                .batch
                .commit_to_target_recycling(&mut self.tree, &mut commit, None, Some(recycle));
            (commit.pending, !outcome.committed_deferred_ids.is_empty())
        };
        // Outer `self.inner` mutex is dropped strictly before `WakeSender::try_send`.
        if shutting_down.load(Ordering::Acquire) {
            return;
        }
        if let Some(pending) = pending {
            pending.flush_until(shutting_down);
        }
        if needs_reconcile && !shutting_down.load(Ordering::Acquire) {
            (self.wake)();
        }
    }
}

impl Adapter {
    #[doc(hidden)] pub fn new(activation: Activation, actions: Actions, deactivation: Deactivation) -> Self {
        #[cfg(feature = "dbus")]
        status::watch(&activation.0);
        Adapter {
            inner: Arc::new(Mutex::new(rune_a11y::linux::Adapter::new(
                activation,
                actions,
                deactivation,
            ))),
        }
    }

    pub(crate) fn make_worker_target(&self, wake: crate::Waker) -> UnixWorkerTarget {
        UnixWorkerTarget {
            inner: Arc::clone(&self.inner),
            tree: rune_a11y::SharedA11yTree::empty(),
            wake,
        }
    }
}

impl crate::a11y::tree::TreeCommitTarget for Adapter {
    fn commit_full(
        &mut self,
        shared: &mut rune_a11y::SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut rune_a11y::A11yTree),
        apply_diff: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
    ) {
        let pending = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .commit_shared_full_deferred(shared, apply_reset, apply_diff);
        if let Some(pending) = pending {
            pending.flush();
        }
    }

    fn commit_delta(
        &mut self,
        shared: &mut rune_a11y::SharedA11yTree,
        apply: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
    ) {
        let pending = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .commit_shared_delta_deferred(shared, apply);
        if let Some(pending) = pending {
            pending.flush();
        }
    }
}

impl Adapter {
    #[doc(hidden)] pub fn focus(&mut self, focused: bool) {
        let pending = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .update_window_focus_state_deferred(focused);
        if let Some(pending) = pending {
            pending.flush();
        }
    }

    #[doc(hidden)] pub fn bounds(&mut self, outer: [f64; 4], inner: [f64; 4]) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_root_window_bounds(rect_from_xywh(outer), rect_from_xywh(inner));
    }
}

/// Whether AT-SPI currently reports `org.a11y.Status.ScreenReaderEnabled == true` on the Linux
/// session bus. Returns `false` when `dbus` is disabled or `org.a11y.Bus` is unavailable.
#[doc(hidden)] pub fn screen_reader_active() -> bool {
    #[cfg(feature = "dbus")]
    {
        status::screen_reader_active()
    }
    #[cfg(not(feature = "dbus"))]
    {
        false
    }
}

#[cfg(feature = "dbus")]
#[doc(hidden)] pub mod status {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, Weak};
    use std::time::Duration;

    use rune_dbus::{Connection, Error, MatchRule, SubscriptionId, Value, VarDict};

    use crate::a11y::Shared;

    const A11Y_BUS_DEST: &str = "org.a11y.Bus";
    const A11Y_BUS_PATH: &str = "/org/a11y/bus";
    const DBUS_PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
    const A11Y_STATUS_IFACE: &str = "org.a11y.Status";
    const SCREEN_READER_PROP: &str = "ScreenReaderEnabled";
    const RPC_TIMEOUT: Duration = Duration::from_secs(10);

    #[doc(hidden)] pub const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
    #[doc(hidden)] pub const MAX_BACKOFF: Duration = Duration::from_secs(30);

    static SCREEN_READER: AtomicBool = AtomicBool::new(false);
    static WATCH_STARTED: AtomicBool = AtomicBool::new(false);
    static LINKS: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());

    #[doc(hidden)] pub fn screen_reader_active() -> bool {
        SCREEN_READER.load(Ordering::Acquire)
    }

    /// Registers `shared` for change wakes and lazily starts the off-UI-thread AT-SPI status
    /// watcher once per process. If thread spawn fails, resets `WATCH_STARTED` so a later
    /// adapter can retry.
    #[doc(hidden)] pub fn watch(shared: &Arc<Shared>) {
        {
            let mut links = LINKS.lock().unwrap_or_else(|e| e.into_inner());
            links.retain(|w| w.strong_count() > 0);
            links.push(Arc::downgrade(shared));
        }
        if WATCH_STARTED.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok()
            && std::thread::Builder::new()
                .name("rune-a11y-status".into())
                .spawn(run_watch)
                .is_err()
        {
            WATCH_STARTED.store(false, Ordering::Release);
        }
    }

    /// Extracts a `bool` from a D-Bus `Value`, unwrapping nested variant layers.
    #[doc(hidden)] pub fn decode_bool_value(value: &Value) -> Option<bool> {
        value.as_bool()
    }

    /// Decodes a `Get("org.a11y.Status", "ScreenReaderEnabled")` reply, defaulting to `false`.
    #[doc(hidden)] pub fn decode_screen_reader_reply(value: &Value) -> bool {
        decode_bool_value(value).unwrap_or(false)
    }

    /// Decodes an `org.freedesktop.DBus.Properties.PropertiesChanged` map for `org.a11y.Status`.
    #[doc(hidden)] pub fn decode_properties_changed(
        iface: &str,
        changed: &VarDict,
    ) -> Option<bool> {
        if iface != A11Y_STATUS_IFACE {
            return None;
        }
        changed.get(SCREEN_READER_PROP).and_then(decode_bool_value)
    }

    /// Bounded exponential backoff (`1 s, 2 s, 4 s, 8 s, 16 s, 30 s, ...`) between D-Bus
    /// reconnect attempts.
    #[doc(hidden)] pub fn reconnect_backoff(attempt: u32) -> Duration {
        let shift = attempt.min(5);
        let secs = INITIAL_BACKOFF.as_secs().saturating_mul(1u64 << shift);
        Duration::from_secs(secs).min(MAX_BACKOFF)
    }

    /// Resolves a `Get("org.a11y.Status", "ScreenReaderEnabled")` refresh after an invalidation
    /// signal into `(screen_reader_enabled, should_reconnect)`. Failures and timeouts reset the
    /// cached state to `false` and request a reconnect so a dead bus never leaves `true` stale.
    #[doc(hidden)] pub fn resolve_invalidation_read(
        reply: Option<Result<&Value, ()>>,
    ) -> (bool, bool) {
        match reply {
            Some(Ok(value)) => (decode_screen_reader_reply(value), false),
            Some(Err(())) | None => (false, true),
        }
    }

    /// Updates `flag` to `enabled` and returns `true` only when the value changed.
    #[doc(hidden)] pub fn update_cached_flag(flag: &AtomicBool, enabled: bool) -> bool {
        flag.swap(enabled, Ordering::AcqRel) != enabled
    }

    fn store_and_wake(enabled: bool) {
        if !update_cached_flag(&SCREEN_READER, enabled) {
            return;
        }
        let targets: Vec<Arc<Shared>> = {
            let mut links = LINKS.lock().unwrap_or_else(|e| e.into_inner());
            links.retain(|w| w.strong_count() > 0);
            links.iter().filter_map(Weak::upgrade).collect()
        };
        for shared in targets {
            shared.wake();
        }
    }

    fn connect_status() -> Option<(Connection, SubscriptionId)> {
        let conn = Connection::session_timeout(RPC_TIMEOUT).ok()?;
        let rule = MatchRule::signal()
            .sender(A11Y_BUS_DEST)
            .path(A11Y_BUS_PATH)
            .interface(DBUS_PROPS_IFACE)
            .member("PropertiesChanged");
        // Subscribe before the initial read so a toggle in between is not lost.
        let changes = match conn.subscribe(rule, RPC_TIMEOUT) {
            Ok(sub) => sub,
            Err(_) => {
                conn.close();
                return None;
            }
        };
        let initial = conn.call::<_, Value>(
            Some(A11Y_BUS_DEST),
            A11Y_BUS_PATH,
            Some(DBUS_PROPS_IFACE),
            "Get",
            &(A11Y_STATUS_IFACE, SCREEN_READER_PROP),
            RPC_TIMEOUT,
        );
        let Ok(value) = initial else {
            conn.close();
            return None;
        };
        store_and_wake(decode_screen_reader_reply(&value));
        Some((conn, changes))
    }

    fn run_watch() {
        let mut attempt = 0u32;
        loop {
            let Some((conn, changes)) = connect_status() else {
                store_and_wake(false);
                std::thread::sleep(reconnect_backoff(attempt));
                attempt = attempt.saturating_add(1);
                continue;
            };

            attempt = 0;
            while let Ok(message) = conn.wait_signal(changes, None, None) {
                let Ok((iface, changed, invalidated)) =
                    message.decode_body::<(String, VarDict, Vec<String>)>()
                else {
                    continue;
                };
                if let Some(enabled) = decode_properties_changed(&iface, &changed) {
                    store_and_wake(enabled);
                } else if iface == A11Y_STATUS_IFACE
                    && invalidated.iter().any(|prop| prop == SCREEN_READER_PROP)
                {
                    let reply = conn.call::<_, Value>(
                        Some(A11Y_BUS_DEST),
                        A11Y_BUS_PATH,
                        Some(DBUS_PROPS_IFACE),
                        "Get",
                        &(A11Y_STATUS_IFACE, SCREEN_READER_PROP),
                        RPC_TIMEOUT,
                    );
                    let mapped = match &reply {
                        Ok(val) => Some(Ok(val)),
                        Err(Error::TimedOut) => None,
                        Err(_) => Some(Err(())),
                    };
                    let (enabled, reconnect) = resolve_invalidation_read(mapped);
                    store_and_wake(enabled);
                    if reconnect {
                        break;
                    }
                }
            }

            // Signal stream terminated or invalidation read failed: clear any stale `true` and
            // reconnect with bounded exponential backoff.
            store_and_wake(false);
            conn.close();
            std::thread::sleep(reconnect_backoff(attempt));
            attempt = attempt.saturating_add(1);
        }
    }
}
