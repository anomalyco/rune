//! AT-SPI2 for a surface: `rune_a11y::linux::Adapter` registers the app on the accessibility
//! bus once the desktop turns it on, with each surface as one of its windows. It needs no window
//! handle, so layer-shell overlays have a tree too.

use rune_a11y::Rect;

use super::{Actions, Activation, Deactivation};

pub(super) struct Adapter(rune_a11y::linux::Adapter);

impl Adapter {
    pub(super) fn new(activation: Activation, actions: Actions, deactivation: Deactivation) -> Self {
        #[cfg(feature = "dbus")]
        status::watch(&activation.0);
        Adapter(rune_a11y::linux::Adapter::new(
            activation,
            actions,
            deactivation,
        ))
    }

}

impl super::tree::TreeCommitTarget for Adapter {
    fn commit_full(
        &mut self,
        shared: &mut rune_a11y::SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut rune_a11y::A11yTree),
        apply_diff: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
    ) {
        self.0.commit_shared_full(shared, apply_reset, apply_diff);
    }

    fn commit_delta(
        &mut self,
        shared: &mut rune_a11y::SharedA11yTree,
        apply: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
    ) {
        self.0.commit_shared_delta(shared, apply);
    }
}

impl Adapter {

    pub(super) fn focus(&mut self, focused: bool) {
        self.0.update_window_focus_state(focused);
    }

    pub(super) fn bounds(&mut self, outer: [f64; 4], inner: [f64; 4]) {
        let rect = |r: [f64; 4]| Rect {
            x0: r[0],
            y0: r[1],
            x1: r[0] + r[2],
            y1: r[1] + r[3],
        };
        self.0.set_root_window_bounds(rect(outer), rect(inner));
    }
}

/// Whether AT-SPI currently reports `org.a11y.Status.ScreenReaderEnabled == true` on the Linux
/// session bus. Returns `false` when `dbus` is disabled or `org.a11y.Bus` is unavailable.
pub(super) fn screen_reader_active() -> bool {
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
pub(super) mod status {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, Weak};
    use std::time::Duration;

    use futures_lite::StreamExt;
    use zbus::zvariant::{OwnedValue, Value};
    use zbus::{Connection, Proxy};

    use super::super::Shared;
    use crate::platform::portal;

    const A11Y_BUS_DEST: &str = "org.a11y.Bus";
    const A11Y_BUS_PATH: &str = "/org/a11y/bus";
    const DBUS_PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
    const A11Y_STATUS_IFACE: &str = "org.a11y.Status";
    const SCREEN_READER_PROP: &str = "ScreenReaderEnabled";
    const RPC_TIMEOUT: Duration = Duration::from_secs(10);

    pub(in super::super) const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
    pub(in super::super) const MAX_BACKOFF: Duration = Duration::from_secs(30);

    static SCREEN_READER: AtomicBool = AtomicBool::new(false);
    static WATCH_STARTED: AtomicBool = AtomicBool::new(false);
    static LINKS: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());

    pub(super) fn screen_reader_active() -> bool {
        SCREEN_READER.load(Ordering::Acquire)
    }

    /// Registers `shared` for change wakes and lazily starts the off-UI-thread AT-SPI status
    /// watcher once per process. If thread spawn fails, resets `WATCH_STARTED` so a later
    /// adapter can retry.
    pub(super) fn watch(shared: &Arc<Shared>) {
        {
            let mut links = LINKS.lock().unwrap_or_else(|e| e.into_inner());
            links.retain(|w| w.strong_count() > 0);
            links.push(Arc::downgrade(shared));
        }
        if WATCH_STARTED.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok()
            && std::thread::Builder::new()
                .name("rune-a11y-status".into())
                .spawn(|| {
                    async_io::block_on(run_watch());
                })
                .is_err()
        {
            WATCH_STARTED.store(false, Ordering::Release);
        }
    }

    /// Extracts a `bool` from a D-Bus `Value`, unwrapping nested variant layers.
    pub(in super::super) fn decode_bool_value(value: &Value<'_>) -> Option<bool> {
        match value {
            Value::Bool(b) => Some(*b),
            Value::Value(inner) => decode_bool_value(inner),
            _ => None,
        }
    }

    /// Decodes a `Get("org.a11y.Status", "ScreenReaderEnabled")` reply, defaulting to `false`.
    pub(in super::super) fn decode_screen_reader_reply(value: &Value<'_>) -> bool {
        decode_bool_value(value).unwrap_or(false)
    }

    /// Decodes an `org.freedesktop.DBus.Properties.PropertiesChanged` map for `org.a11y.Status`.
    pub(in super::super) fn decode_properties_changed(
        iface: &str,
        changed: &HashMap<String, OwnedValue>,
    ) -> Option<bool> {
        if iface != A11Y_STATUS_IFACE {
            return None;
        }
        changed.get(SCREEN_READER_PROP).and_then(|v| decode_bool_value(v))
    }

    /// Bounded exponential backoff (`1 s, 2 s, 4 s, 8 s, 16 s, 30 s, ...`) between D-Bus
    /// reconnect attempts.
    pub(in super::super) fn reconnect_backoff(attempt: u32) -> Duration {
        let shift = attempt.min(5);
        let secs = INITIAL_BACKOFF.as_secs().saturating_mul(1u64 << shift);
        Duration::from_secs(secs).min(MAX_BACKOFF)
    }

    /// Resolves a `Get("org.a11y.Status", "ScreenReaderEnabled")` refresh after an invalidation
    /// signal into `(screen_reader_enabled, should_reconnect)`. Failures and timeouts reset the
    /// cached state to `false` and request a reconnect so a dead bus never leaves `true` stale.
    pub(in super::super) fn resolve_invalidation_read(
        reply: Option<Result<&Value<'_>, ()>>,
    ) -> (bool, bool) {
        match reply {
            Some(Ok(value)) => (decode_screen_reader_reply(value), false),
            Some(Err(())) | None => (false, true),
        }
    }

    /// Updates `flag` to `enabled` and returns `true` only when the value changed.
    pub(in super::super) fn update_cached_flag(flag: &AtomicBool, enabled: bool) -> bool {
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

    async fn run_watch() {
        let mut attempt = 0u32;
        loop {
            let setup = portal::timeout(RPC_TIMEOUT, async {
                let conn = Connection::session().await.ok()?;
                let proxy = zbus::proxy::Builder::<Proxy<'static>>::new(&conn)
                    .destination(A11Y_BUS_DEST)
                    .ok()?
                    .path(A11Y_BUS_PATH)
                    .ok()?
                    .interface(DBUS_PROPS_IFACE)
                    .ok()?
                    .cache_properties(zbus::proxy::CacheProperties::No)
                    .build()
                    .await
                    .ok()?;
                // Subscribe before the initial read so a toggle in between is not lost.
                let changes = proxy.receive_signal("PropertiesChanged").await.ok()?;
                let initial = proxy
                    .call::<_, _, OwnedValue>("Get", &(A11Y_STATUS_IFACE, SCREEN_READER_PROP))
                    .await;
                let Ok(value) = initial else {
                    drop(conn.close().await);
                    return None;
                };
                store_and_wake(decode_screen_reader_reply(&value));
                Some((conn, proxy, changes))
            })
            .await
            .flatten();

            let Some((conn, proxy, mut changes)) = setup else {
                store_and_wake(false);
                async_io::Timer::after(reconnect_backoff(attempt)).await;
                attempt = attempt.saturating_add(1);
                continue;
            };

            attempt = 0;
            while let Some(message) = changes.next().await {
                let Ok((iface, changed, invalidated)) = message
                    .body()
                    .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                else {
                    continue;
                };
                if let Some(enabled) = decode_properties_changed(&iface, &changed) {
                    store_and_wake(enabled);
                } else if iface == A11Y_STATUS_IFACE
                    && invalidated.iter().any(|prop| prop == SCREEN_READER_PROP)
                {
                    let reply = portal::timeout(
                        RPC_TIMEOUT,
                        proxy.call::<_, _, OwnedValue>(
                            "Get",
                            &(A11Y_STATUS_IFACE, SCREEN_READER_PROP),
                        ),
                    )
                    .await;
                    let mapped = match &reply {
                        Some(Ok(val)) => Some(Ok(&**val)),
                        Some(Err(_)) => Some(Err(())),
                        None => None,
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
            drop(portal::timeout(RPC_TIMEOUT, conn.close()).await);
            async_io::Timer::after(reconnect_backoff(attempt)).await;
            attempt = attempt.saturating_add(1);
        }
    }
}
