//! Linux X11 idle-inhibit backend using D-Bus `org.freedesktop.ScreenSaver.Inhibit` /
//! `UnInhibit` when both `x11` and `dbus` features are enabled.
//!
//! Runs on a lazily spawned background worker so D-Bus I/O never blocks the UI thread, and shares
//! one refcounted hold across all X11 windows in the process. Fails soft when the session D-Bus
//! or `org.freedesktop.ScreenSaver` service is unavailable.

#[cfg(all(target_os = "linux", feature = "dbus", x11))]
mod imp {
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    use zbus::{Connection, Proxy};

    use crate::platform::idle_inhibit::machine::{
        RefCountEffect, RefCountEvent, RefCountState, step_refcount,
    };
    use crate::platform::portal;

    const DEST: &str = "org.freedesktop.ScreenSaver";
    const PRIMARY_PATH: &str = "/org/freedesktop/ScreenSaver";
    const FALLBACK_PATH: &str = "/ScreenSaver";
    const IFACE: &str = "org.freedesktop.ScreenSaver";
    const RPC_TIMEOUT: Duration = Duration::from_secs(5);

    enum Cmd {
        Inhibit { app: String, reason: String },
        UnInhibit,
    }

    struct SharedWorker {
        state: Mutex<RefCountState>,
        tx: OnceLock<Option<async_channel::Sender<Cmd>>>,
    }

    static WORKER: OnceLock<SharedWorker> = OnceLock::new();

    fn worker() -> &'static SharedWorker {
        WORKER.get_or_init(|| SharedWorker {
            state: Mutex::new(RefCountState::Idle),
            tx: OnceLock::new(),
        })
    }

    fn sender() -> Option<&'static async_channel::Sender<Cmd>> {
        worker()
            .tx
            .get_or_init(|| {
                let (tx, rx) = async_channel::unbounded::<Cmd>();
                let spawned = std::thread::Builder::new()
                    .name("rune-idle-inhibit".into())
                    .spawn(move || {
                        async_io::block_on(run_worker(rx));
                    });
                spawned.ok().map(|_| tx)
            })
            .as_ref()
    }

    async fn connect_proxy() -> Option<(Connection, Proxy<'static>, &'static str)> {
        let conn = portal::timeout(RPC_TIMEOUT, Connection::session()).await?.ok()?;
        if let Some(Ok(p)) = portal::timeout(RPC_TIMEOUT, Proxy::new(&conn, DEST, PRIMARY_PATH, IFACE)).await {
            return Some((conn, p, PRIMARY_PATH));
        }
        let p = portal::timeout(RPC_TIMEOUT, Proxy::new(&conn, DEST, FALLBACK_PATH, IFACE))
            .await?
            .ok()?;
        Some((conn, p, FALLBACK_PATH))
    }

    async fn call_inhibit(
        conn: &Connection,
        proxy: &mut Proxy<'static>,
        path: &mut &'static str,
        app: &str,
        reason: &str,
    ) -> Option<u32> {
        if let Some(Ok(cookie)) = portal::timeout(
            RPC_TIMEOUT,
            proxy.call::<_, _, u32>("Inhibit", &(app, reason)),
        )
        .await
        {
            return Some(cookie);
        }
        // Some desktops only expose the legacy `/ScreenSaver` object path.
        if *path == PRIMARY_PATH
            && let Some(Ok(fallback)) =
                portal::timeout(RPC_TIMEOUT, Proxy::new(conn, DEST, FALLBACK_PATH, IFACE)).await
            && let Some(Ok(cookie)) = portal::timeout(
                RPC_TIMEOUT,
                fallback.call::<_, _, u32>("Inhibit", &(app, reason)),
            )
            .await
        {
            *proxy = fallback;
            *path = FALLBACK_PATH;
            return Some(cookie);
        }
        None
    }

    async fn run_worker(rx: async_channel::Receiver<Cmd>) {
        let mut session: Option<(Connection, Proxy<'static>, &'static str)> = None;
        let mut active_cookie: Option<u32> = None;
        let mut logged_failure = false;

        while let Ok(mut cmd) = rx.recv().await {
            // Coalesce bursty toggles so only the latest desired state runs over D-Bus.
            while let Ok(newer) = rx.try_recv() {
                cmd = newer;
            }
            match cmd {
                Cmd::Inhibit { app, reason } => {
                    if active_cookie.is_some() {
                        continue;
                    }
                    if session.is_none() {
                        session = connect_proxy().await;
                    }
                    if let Some((conn, proxy, path)) = session.as_mut()
                        && let Some(cookie) = call_inhibit(conn, proxy, path, &app, &reason).await
                    {
                        active_cookie = Some(cookie);
                        continue;
                    }
                    if !logged_failure {
                        logged_failure = true;
                        eprintln!("rune: keep_awake unavailable: org.freedesktop.ScreenSaver D-Bus service unavailable");
                    }
                }
                Cmd::UnInhibit => {
                    if let Some(cookie) = active_cookie.take()
                        && let Some((_, proxy, _)) = session.as_ref()
                    {
                        let _ = portal::timeout(
                            RPC_TIMEOUT,
                            proxy.call::<_, _, ()>("UnInhibit", &(cookie,)),
                        )
                        .await;
                    }
                }
            }
        }
    }

    /// RAII hold contributing one reference to the shared X11 D-Bus screen-saver inhibitor.
    pub(crate) struct X11Guard {
        active: bool,
    }

    impl X11Guard {
        pub(crate) fn acquire(app: &str, reason: &str) -> Result<Self, &'static str> {
            let mut engage = false;
            {
                let mut state = crate::sync::lock_unpoisoned(&worker().state);
                for effect in step_refcount(&mut state, RefCountEvent::Acquire) {
                    if effect == RefCountEffect::Engage {
                        engage = true;
                    }
                }
            }
            if engage {
                let Some(tx) = sender() else {
                    let mut state = crate::sync::lock_unpoisoned(&worker().state);
                    let _ = step_refcount(&mut state, RefCountEvent::AcquireFailed);
                    return Err("could not start X11 idle-inhibit D-Bus worker");
                };
                let app = if app.is_empty() { "rune".to_owned() } else { app.to_owned() };
                let reason = if reason.is_empty() {
                    "Keeping display awake".to_owned()
                } else {
                    reason.to_owned()
                };
                if tx.try_send(Cmd::Inhibit { app, reason }).is_err() {
                    let mut state = crate::sync::lock_unpoisoned(&worker().state);
                    let _ = step_refcount(&mut state, RefCountEvent::AcquireFailed);
                    return Err("X11 idle-inhibit D-Bus worker closed");
                }
            }
            Ok(Self { active: true })
        }

        pub(crate) fn release(&mut self) {
            if !std::mem::take(&mut self.active) {
                return;
            }
            let mut disengage = false;
            {
                let mut state = crate::sync::lock_unpoisoned(&worker().state);
                for effect in step_refcount(&mut state, RefCountEvent::Release) {
                    if effect == RefCountEffect::Disengage {
                        disengage = true;
                    }
                }
            }
            if disengage && let Some(tx) = sender() {
                let _ = tx.try_send(Cmd::UnInhibit);
            }
        }
    }

    impl Drop for X11Guard {
        fn drop(&mut self) {
            self.release();
        }
    }
}

#[cfg(all(target_os = "linux", feature = "dbus", x11))]
pub(crate) use imp::X11Guard;
