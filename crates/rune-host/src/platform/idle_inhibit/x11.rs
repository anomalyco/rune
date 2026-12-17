//! Linux X11 idle-inhibit backend using D-Bus `org.freedesktop.ScreenSaver.Inhibit` /
//! `UnInhibit` when both `x11` and `dbus` features are enabled.
//!
//! Runs on a lazily spawned background worker so D-Bus I/O never blocks the UI thread, and shares
//! one refcounted hold across all X11 windows in the process. Fails soft when the session D-Bus
//! or `org.freedesktop.ScreenSaver` service is unavailable.

#[cfg(all(target_os = "linux", feature = "dbus", feature = "x11"))]
mod imp {
    use std::sync::{Mutex, OnceLock, mpsc};
    use std::time::Duration;

    use rune_dbus::Connection;

    use crate::platform::idle_inhibit::machine::{
        RefCountEffect, RefCountEvent, RefCountState, step_refcount,
    };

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
        tx: OnceLock<Option<mpsc::Sender<Cmd>>>,
    }

    static WORKER: OnceLock<SharedWorker> = OnceLock::new();

    fn worker() -> &'static SharedWorker {
        WORKER.get_or_init(|| SharedWorker {
            state: Mutex::new(RefCountState::Idle),
            tx: OnceLock::new(),
        })
    }

    fn sender() -> Option<&'static mpsc::Sender<Cmd>> {
        worker()
            .tx
            .get_or_init(|| {
                let (tx, rx) = mpsc::channel::<Cmd>();
                let spawned = std::thread::Builder::new()
                    .name("rune-idle-inhibit".into())
                    .spawn(move || run_worker(rx));
                spawned.ok().map(|_| tx)
            })
            .as_ref()
    }

    fn call_inhibit(
        conn: &Connection,
        path: &mut &'static str,
        app: &str,
        reason: &str,
    ) -> Option<u32> {
        if let Ok(cookie) = conn.call::<_, u32>(
            Some(DEST),
            path,
            Some(IFACE),
            "Inhibit",
            &(app, reason),
            RPC_TIMEOUT,
        ) {
            return Some(cookie);
        }
        // Some desktops only expose the legacy `/ScreenSaver` object path.
        if *path == PRIMARY_PATH
            && let Ok(cookie) = conn.call::<_, u32>(
                Some(DEST),
                FALLBACK_PATH,
                Some(IFACE),
                "Inhibit",
                &(app, reason),
                RPC_TIMEOUT,
            )
        {
            *path = FALLBACK_PATH;
            return Some(cookie);
        }
        None
    }

    fn run_worker(rx: mpsc::Receiver<Cmd>) {
        let mut session: Option<(Connection, &'static str)> = None;
        let mut active_cookie: Option<u32> = None;
        let mut logged_failure = false;

        while let Ok(mut cmd) = rx.recv() {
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
                        session = Connection::session_timeout(RPC_TIMEOUT)
                            .ok()
                            .map(|conn| (conn, PRIMARY_PATH));
                    }
                    if let Some((conn, path)) = session.as_mut()
                        && let Some(cookie) = call_inhibit(conn, path, &app, &reason)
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
                        && let Some((conn, path)) = session.as_ref()
                    {
                        conn.call::<_, ()>(
                            Some(DEST),
                            path,
                            Some(IFACE),
                            "UnInhibit",
                            &(cookie,),
                            RPC_TIMEOUT,
                        )
                        .ok();
                    }
                }
            }
        }
    }

    /// RAII hold contributing one reference to the shared X11 D-Bus screen-saver inhibitor.
    #[doc(hidden)] pub struct X11Guard {
        active: bool,
    }

    impl X11Guard {
        #[doc(hidden)] pub fn acquire(app: &str, reason: &str) -> Result<Self, &'static str> {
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
                if tx.send(Cmd::Inhibit { app, reason }).is_err() {
                    let mut state = crate::sync::lock_unpoisoned(&worker().state);
                    let _ = step_refcount(&mut state, RefCountEvent::AcquireFailed);
                    return Err("X11 idle-inhibit D-Bus worker closed");
                }
            }
            Ok(Self { active: true })
        }

        #[doc(hidden)] pub fn release(&mut self) {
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
                tx.send(Cmd::UnInhibit).ok();
            }
        }
    }

    impl Drop for X11Guard {
        fn drop(&mut self) {
            self.release();
        }
    }
}

#[cfg(all(target_os = "linux", feature = "dbus", feature = "x11"))]
#[doc(hidden)] pub use imp::X11Guard;