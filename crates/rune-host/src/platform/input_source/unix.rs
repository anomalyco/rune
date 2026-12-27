//! Desktop Unix (Linux/BSD) active keyboard input source monitor.
//!
//! Uses `rune-window`'s UI-thread XKB layout snapshot as the zero-polling baseline on Wayland and
//! X11, and on Linux with the `dbus` feature also watches Fcitx5 and IBus off the UI thread over
//! `rune-dbus` (falling back gracefully to XKB or `InputSource::UNKNOWN` when unavailable).

use winit::event_loop::EventLoopProxy;

use crate::InputSource;
use crate::window::WakeEvent;

pub(super) struct UnixInputSourceWatch {
    last_xkb_gen: u64,
    xkb_name: Option<String>,
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    dbus: Option<dbus::DbusImeWatch>,
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    last_dbus_gen: u64,
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    dbus_source: Option<InputSource>,
}

impl UnixInputSourceWatch {
    pub(super) fn new(_proxy: EventLoopProxy<WakeEvent>) -> (Self, InputSource) {
        let last_xkb_gen = winit::unix::xkb::active_layout_generation();
        let xkb_name = winit::unix::xkb::active_layout_name();
        let initial = super::from_xkb_layout_name(xkb_name.clone());
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        let dbus = dbus::DbusImeWatch::spawn(_proxy);
        let watch = Self {
            last_xkb_gen,
            xkb_name,
            #[cfg(all(target_os = "linux", feature = "dbus"))]
            dbus,
            #[cfg(all(target_os = "linux", feature = "dbus"))]
            last_dbus_gen: 0,
            #[cfg(all(target_os = "linux", feature = "dbus"))]
            dbus_source: None,
        };
        (watch, initial)
    }

    pub(super) fn poll(&mut self) -> Option<InputSource> {
        let mut changed = false;
        let xkb_gen = winit::unix::xkb::active_layout_generation();
        if xkb_gen != self.last_xkb_gen {
            self.last_xkb_gen = xkb_gen;
            self.xkb_name = winit::unix::xkb::active_layout_name();
            changed = true;
        }
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        if let Some(dbus) = &self.dbus
            && let Some((src, generation)) = dbus.take_if_newer(self.last_dbus_gen)
        {
            self.last_dbus_gen = generation;
            self.dbus_source = src;
            changed = true;
        }
        changed.then(|| self.compose())
    }

    fn compose(&self) -> InputSource {
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        if let Some(src) = &self.dbus_source {
            return src.clone();
        }
        super::from_xkb_layout_name(self.xkb_name.clone())
    }
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[inline]
pub(super) fn request_dbus_refresh() {
    dbus::request_refresh();
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
mod dbus {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, Weak};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use rune_dbus::{Connection, MatchRule, PollSource, SubscriptionId, Value, Wakeup, poll_until};
    use winit::event_loop::EventLoopProxy;

    use crate::InputSource;
    use crate::window::WakeEvent;

    const RPC_TIMEOUT: Duration = Duration::from_millis(500);
    const DBUS_DEST: &str = "org.freedesktop.DBus";
    const DBUS_PATH: &str = "/org/freedesktop/DBus";
    const DBUS_IFACE: &str = "org.freedesktop.DBus";
    const DBUS_PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";

    const FCITX5_DEST: &str = "org.fcitx.Fcitx5";
    const FCITX5_PATH: &str = "/controller";
    const FCITX5_IFACE: &str = "org.fcitx.Fcitx.Controller1";

    const IBUS_DEST: &str = "org.freedesktop.IBus";
    const IBUS_PATH: &str = "/org/freedesktop/IBus";
    const IBUS_IFACE: &str = "org.freedesktop.IBus";

    static HAS_FCITX5: AtomicBool = AtomicBool::new(false);
    static REFRESH_REQUESTED: AtomicBool = AtomicBool::new(false);
    static ACTIVE_WAKE: Mutex<Option<Weak<Wakeup>>> = Mutex::new(None);

    /// Wakes the background D-Bus watcher to re-query Fcitx5 after a focus or modifier-key
    /// transition (Fcitx5 `Controller1` does not emit a change signal when `kimpanel` and
    /// `StatusNotifierItem` are absent). No-op when Fcitx5 is not running.
    pub(super) fn request_refresh() {
        if !HAS_FCITX5.load(Ordering::Acquire) {
            return;
        }
        if !REFRESH_REQUESTED.swap(true, Ordering::AcqRel) {
            let wake = ACTIVE_WAKE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .and_then(Weak::upgrade);
            if let Some(wake) = wake {
                wake.wake();
            }
        }
    }

    #[derive(Default)]
    struct Shared {
        generation: AtomicU64,
        source: Mutex<Option<InputSource>>,
    }

    impl Shared {
        fn publish(&self, next: Option<InputSource>, proxy: &EventLoopProxy<WakeEvent>) {
            let changed = {
                let mut slot = self.source.lock().unwrap_or_else(|e| e.into_inner());
                if *slot == next {
                    false
                } else {
                    *slot = next;
                    true
                }
            };
            if changed {
                self.generation.fetch_add(1, Ordering::AcqRel);
                proxy.send_event(WakeEvent::InputSourceChanged).ok();
            }
        }
    }

    pub(super) struct DbusImeWatch {
        shared: Arc<Shared>,
        stop: Arc<AtomicBool>,
        wake: Arc<Wakeup>,
        thread: Option<JoinHandle<()>>,
    }

    impl DbusImeWatch {
        pub(super) fn spawn(proxy: EventLoopProxy<WakeEvent>) -> Option<Self> {
            let wake = Arc::new(Wakeup::new().ok()?);
            let stop = Arc::new(AtomicBool::new(false));
            let shared = Arc::new(Shared::default());
            *ACTIVE_WAKE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::downgrade(&wake));
            let worker_shared = Arc::clone(&shared);
            let worker_stop = Arc::clone(&stop);
            let worker_wake = Arc::clone(&wake);
            let thread = std::thread::Builder::new()
                .name("rune-input-source".into())
                .spawn(move || run_worker(worker_shared, worker_stop, worker_wake, proxy))
                .ok()?;
            Some(Self {
                shared,
                stop,
                wake,
                thread: Some(thread),
            })
        }

        pub(super) fn take_if_newer(&self, seen_gen: u64) -> Option<(Option<InputSource>, u64)> {
            let cur = self.shared.generation.load(Ordering::Acquire);
            if cur == seen_gen {
                return None;
            }
            let src = self.shared.source.lock().unwrap_or_else(|e| e.into_inner()).clone();
            Some((src, cur))
        }
    }

    impl Drop for DbusImeWatch {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            *ACTIVE_WAKE.lock().unwrap_or_else(|e| e.into_inner()) = None;
            REFRESH_REQUESTED.store(false, Ordering::Release);
            self.wake.wake();
            if let Some(thread) = self.thread.take() {
                thread.join().ok();
            }
        }
    }

    fn run_worker(
        shared: Arc<Shared>,
        stop: Arc<AtomicBool>,
        wake: Arc<Wakeup>,
        proxy: EventLoopProxy<WakeEvent>,
    ) {
        let Ok(session) = Connection::session_timeout(RPC_TIMEOUT) else {
            return;
        };
        let mut ibus = rune_core::env::var("IBUS_ADDRESS")
            .filter(|addr| !addr.trim().is_empty())
            .and_then(|addr| Connection::connect_address(&addr, RPC_TIMEOUT).ok());

        let mut session_subs = Vec::with_capacity(6);
        let rules = [
            MatchRule::signal()
                .sender(DBUS_DEST)
                .path(DBUS_PATH)
                .interface(DBUS_IFACE)
                .member("NameOwnerChanged")
                .arg(0, FCITX5_DEST),
            MatchRule::signal()
                .sender(DBUS_DEST)
                .path(DBUS_PATH)
                .interface(DBUS_IFACE)
                .member("NameOwnerChanged")
                .arg(0, IBUS_DEST),
            MatchRule::signal()
                .interface("org.kde.kimpanel.inputmethod")
                .member("UpdateProperty"),
            MatchRule::signal()
                .path("/StatusNotifierItem")
                .interface("org.kde.StatusNotifierItem")
                .member("NewIcon"),
            MatchRule::signal().path(FCITX5_PATH).interface(FCITX5_IFACE),
        ];
        for rule in rules {
            if let Ok(sub) = session.subscribe(rule, RPC_TIMEOUT) {
                session_subs.push(sub);
            }
        }
        let ibus_rule = MatchRule::signal()
            .path(IBUS_PATH)
            .interface(IBUS_IFACE)
            .member("GlobalEngineChanged");
        let mut ibus_sub: Option<SubscriptionId> = if let Some(conn) = &ibus {
            conn.subscribe(ibus_rule, RPC_TIMEOUT).ok()
        } else {
            if let Ok(sub) = session.subscribe(ibus_rule, RPC_TIMEOUT) {
                session_subs.push(sub);
            }
            None
        };

        if !stop.load(Ordering::Acquire) {
            shared.publish(query_ime(&session, ibus.as_ref()), &proxy);
        }

        while !stop.load(Ordering::Acquire) {
            let poll_res = {
                let mut sources = [
                    PollSource::read(wake.as_fd()),
                    PollSource::read(session.as_fd()),
                    PollSource::optional_read(ibus.as_ref().map(Connection::as_fd)),
                ];
                poll_until(&mut sources, None).map(|_| {
                    (
                        sources[0].is_readable(),
                        sources[1].is_readable(),
                        sources[1].is_hup_or_err(),
                        sources[2].is_readable(),
                        sources[2].is_hup_or_err(),
                    )
                })
            };
            let Ok((wake_ready, sess_ready, sess_err, ibus_ready, ibus_err)) = poll_res else {
                break;
            };
            let mut need_query = false;
            if wake_ready {
                wake.clear();
                if stop.load(Ordering::Acquire) {
                    break;
                }
                need_query |= REFRESH_REQUESTED.swap(false, Ordering::AcqRel);
            }
            if sess_err {
                break;
            }
            if sess_ready {
                if session.pump_incoming().is_err() {
                    break;
                }
                for &sub in &session_subs {
                    while session.try_next_signal(sub).is_some() {
                        need_query = true;
                    }
                }
            }
            if ibus_err {
                if let Some(conn) = ibus.take() {
                    conn.close();
                }
                ibus_sub = None;
                need_query = true;
            } else if ibus_ready {
                let pump_failed = ibus.as_ref().is_some_and(|conn| conn.pump_incoming().is_err());
                if pump_failed {
                    if let Some(dead) = ibus.take() {
                        dead.close();
                    }
                    ibus_sub = None;
                    need_query = true;
                } else if let (Some(conn), Some(sub)) = (ibus.as_ref(), ibus_sub) {
                    while conn.try_next_signal(sub).is_some() {
                        need_query = true;
                    }
                }
            }
            if need_query && !stop.load(Ordering::Acquire) {
                shared.publish(query_ime(&session, ibus.as_ref()), &proxy);
            }
        }

        HAS_FCITX5.store(false, Ordering::Release);
        if let Some(conn) = ibus {
            conn.close();
        }
        session.close();
    }

    fn query_ime(session: &Connection, ibus: Option<&Connection>) -> Option<InputSource> {
        if session.name_has_owner(FCITX5_DEST, RPC_TIMEOUT).unwrap_or(false) {
            HAS_FCITX5.store(true, Ordering::Release);
            let im = session
                .call::<(), String>(
                    Some(FCITX5_DEST),
                    FCITX5_PATH,
                    Some(FCITX5_IFACE),
                    "CurrentInputMethod",
                    &(),
                    RPC_TIMEOUT,
                )
                .ok();
            let state = session
                .call::<(), i32>(
                    Some(FCITX5_DEST),
                    FCITX5_PATH,
                    Some(FCITX5_IFACE),
                    "State",
                    &(),
                    RPC_TIMEOUT,
                )
                .ok();
            if let Some(src) = im.as_deref().and_then(|n| super::super::classify_fcitx5(n, state)) {
                return Some(src);
            }
        } else {
            HAS_FCITX5.store(false, Ordering::Release);
        }

        let ibus_conn = if let Some(conn) = ibus {
            Some(conn)
        } else if session.name_has_owner(IBUS_DEST, RPC_TIMEOUT).unwrap_or(false) {
            Some(session)
        } else {
            None
        };
        if let Some(conn) = ibus_conn
            && let Ok(val) = conn.call::<_, Value>(
                Some(IBUS_DEST),
                IBUS_PATH,
                Some(DBUS_PROPS_IFACE),
                "Get",
                &(IBUS_IFACE, "GlobalEngine"),
                RPC_TIMEOUT,
            )
            && let Some(src) = decode_ibus_engine_desc(&val)
        {
            return Some(src);
        }
        None
    }

    /// Decodes an `IBusEngineDesc` serialized as `(s a{sv} name longname description language ...)`.
    fn decode_ibus_engine_desc(value: &Value) -> Option<InputSource> {
        let fields = value.unwrap_variants().as_struct()?;
        if fields.first()?.unwrap_variants().as_str()? != "IBusEngineDesc" {
            return None;
        }
        let name = fields.get(2)?.unwrap_variants().as_str()?;
        let lang = fields.get(5).and_then(|v| v.unwrap_variants().as_str());
        super::super::classify_ibus(name, lang)
    }
}
