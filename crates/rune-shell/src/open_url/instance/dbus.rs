//! `org.freedesktop.Application` on the session bus, for the first Linux process of an app
//! (`single_instance`). A desktop entry with `DBusActivatable=true`, `gio launch` and `gio open`
//! call it on the app's id instead of starting a process.
//!
//! The process owns the id as a bus name (without queueing: a process that already has it keeps
//! it) and serves the interface at `/` plus the id with its dots as slashes, on its own thread and
//! connection. Each call is a launch handed to this process, as one down the socket is
//! (`handoff::deliver`): `Activate` and `ActivateAction` reopen the app, `Open` sends links to
//! `App::on_open_url` and `file://` URIs to `App::on_open_files`. The platform data's
//! `activation-token` (or `desktop-startup-id`) is kept for the window it brings forward.
//!
//! A call that arrives before the loop has started is the one that started this process (D-Bus
//! activation): the launch opens its windows anyway, so an `Activate` only leaves its token for
//! the first window, and an `Open`'s links and files wait for it as launch links do. Once the
//! loop has ended, a call starts the app again, as a socket launch does (`deliver`).
//!
//! The name is requested without queueing: a process that finds it still held (an earlier
//! process of the app that hasn't exited or called `release_instance`, or a hung one whose
//! socket this process took over) doesn't serve the interface; launches still reach it through
//! the socket.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use rune_dbus::{
    CallContext, Connection, DbusDecode, Decoder, EncodedBody, Interface, MethodError, PollSource,
    Value, VarDict, Wakeup, fdo, poll_until,
};

use super::handoff::{Launch, deliver, keep_token, loop_started};

/// How long the bus connection and the name may take before the process goes on without them.
#[doc(hidden)] pub const SETUP_WITHIN: Duration = Duration::from_secs(5);
/// How long releasing the name may take; `release` waits for that and the close.
#[doc(hidden)] pub const RELEASE_WITHIN: Duration = Duration::from_secs(1);

#[doc(hidden)] pub struct StopSignal {
    #[doc(hidden)] pub stopped: AtomicBool,
    #[doc(hidden)] pub wakeup: Wakeup,
}

impl StopSignal {
    #[doc(hidden)] pub fn new() -> std::io::Result<Self> {
        Ok(Self { stopped: AtomicBool::new(false), wakeup: Wakeup::new()? })
    }

    #[doc(hidden)] pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.wakeup.wake();
    }

    #[doc(hidden)] pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
}

/// What stops the serving thread, and what it says once it has let go of the name.
#[doc(hidden)] pub static SERVING: Mutex<Option<(Arc<StopSignal>, mpsc::Receiver<()>)>> = Mutex::new(None);

/// Owns `id` on the session bus and serves `org.freedesktop.Application`, on a thread of its own;
/// nothing when `id` isn't a valid bus name or the bus can't be reached.
#[doc(hidden)] pub fn serve(id: &str) {
    let Some(path) = object_path(id) else { return };
    let Ok(stop) = StopSignal::new().map(Arc::new) else { return };
    let worker_stop = Arc::clone(&stop);
    let name = id.to_owned();
    let (done, finished) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("rune-instance-dbus".into()).spawn(move || {
        if let Ok(conn) = Connection::session_timeout(SETUP_WITHIN) {
            conn.serve_at(path.as_str(), Application);
            if let Ok(fdo::REQUEST_NAME_REPLY_PRIMARY_OWNER | fdo::REQUEST_NAME_REPLY_ALREADY_OWNER) =
                conn.request_name(name.as_str(), fdo::REQUEST_NAME_DO_NOT_QUEUE, SETUP_WITHIN)
            {
                while !worker_stop.is_stopped() {
                    let mut sources = [
                        PollSource::read(conn.as_fd()),
                        PollSource::read(worker_stop.wakeup.as_fd()),
                    ];
                    if poll_until(&mut sources, None).is_err() || worker_stop.is_stopped() {
                        break;
                    }
                    if sources[0].is_readable() && conn.pump_incoming().is_err() {
                        break;
                    }
                }
                // Released before the close returns, so a next process (`Tx::relaunch`)
                // that asks once `release_instance` has returned finds the name free.
                conn.release_name(name.as_str(), RELEASE_WITHIN).ok();
            }
            conn.close();
        }
        done.send(()).ok();
    });
    if spawned.is_ok() {
        let prev = SERVING.lock().unwrap_or_else(|e| e.into_inner()).replace((stop, finished));
        if let Some((prev_stop, _)) = prev {
            prev_stop.stop();
        }
    }
}

/// Lets go of the bus name: returns once it has, or after twice `RELEASE_WITHIN`.
#[doc(hidden)] pub fn release() {
    let Some((stop, finished)) = SERVING.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    stop.stop();
    finished.recv_timeout(RELEASE_WITHIN * 2).ok();
}

#[doc(hidden)] pub struct Application;

impl Application {
    #[doc(hidden)] pub fn activate(&self, platform_data: VarDict) {
        reopen(token(&platform_data));
    }

    #[doc(hidden)] pub fn open(&self, uris: Vec<String>, platform_data: VarDict) {
        // As a launch's arguments: local `file://` URIs are files, and links only those on the
        // app's own schemes once it named them (`url_schemes`).
        let (links, files) = super::sort_arguments(&uris);
        let token = token(&platform_data);
        if links.is_empty() && files.is_empty() {
            reopen(token);
            return;
        }
        if !loop_started() {
            keep_token(token);
            for link in links { super::super::incoming::receive(link); }
            if !files.is_empty() { super::super::incoming::receive_files(files); }
            return;
        }
        let args = restart_arguments(&uris).into_iter().map(Into::into).collect();
        deliver(Launch { args, cwd: None, links, files, token, deliver_args: false });
    }

    /// Rune has no named app actions: an action reopens the app, as a jump list entry's launch
    /// without a link does on Windows.
    #[doc(hidden)] pub fn activate_action(&self, _action_name: String, _parameter: Vec<Value>, platform_data: VarDict) {
        reopen(token(&platform_data));
    }
}

impl Interface for Application {
    fn name(&self) -> &'static str {
        "org.freedesktop.Application"
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(
            "    <method name=\"Activate\"><arg name=\"platform_data\" type=\"a{sv}\" direction=\"in\"/></method>\n\
             \x20   <method name=\"Open\"><arg name=\"uris\" type=\"as\" direction=\"in\"/><arg name=\"platform_data\" type=\"a{sv}\" direction=\"in\"/></method>\n\
             \x20   <method name=\"ActivateAction\"><arg name=\"action_name\" type=\"s\" direction=\"in\"/><arg name=\"parameter\" type=\"av\" direction=\"in\"/><arg name=\"platform_data\" type=\"a{sv}\" direction=\"in\"/></method>\n",
        );
    }

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "Activate" => Some("a{sv}"),
            "Open" => Some("asa{sv}"),
            "ActivateAction" => Some("sava{sv}"),
            _ => None,
        }
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> Result<EncodedBody, MethodError> {
        match member {
            "Activate" => {
                let platform_data = VarDict::decode(args)?;
                self.activate(platform_data);
                Ok(EncodedBody::empty())
            }
            "Open" => {
                let uris = Vec::<String>::decode(args)?;
                let platform_data = VarDict::decode(args)?;
                self.open(uris, platform_data);
                Ok(EncodedBody::empty())
            }
            "ActivateAction" => {
                let action_name = String::decode(args)?;
                let parameter = Vec::<Value>::decode(args)?;
                let platform_data = VarDict::decode(args)?;
                self.activate_action(action_name, parameter, platform_data);
                Ok(EncodedBody::empty())
            }
            _ => Err(MethodError::unknown_method(member)),
        }
    }
}

/// A reopen; before the loop has started, only the token, for the window the launch opens.
#[doc(hidden)] pub fn reopen(token: Option<String>) {
    if !loop_started() {
        keep_token(token);
        return;
    }
    deliver(Launch { args: Vec::new(), cwd: None, links: Vec::new(), files: Vec::new(), token, deliver_args: false });
}

/// The activation token in a call's platform data.
#[doc(hidden)] pub fn token(platform_data: &VarDict) -> Option<String> {
    ["activation-token", "desktop-startup-id"]
        .into_iter()
        .find_map(|key| {
            platform_data
                .get(key)
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
        })
}

/// What starts the app again with an `Open` (while it quits, or once its loop has ended): the
/// URIs that sorted as links or files, as received, so the new process sorts them the same way.
#[doc(hidden)] pub fn restart_arguments(uris: &[String]) -> Vec<String> {
    uris.iter().filter(|uri| { let (links, files) = super::sort_arguments(std::slice::from_ref(uri)); !links.is_empty() || !files.is_empty() }).cloned().collect()
}

/// The object path the interface is served at: `/` plus `id` with its dots as slashes and its
/// dashes as underscores. None when `id` isn't a well-known bus name of at least two elements
/// that also makes a valid object path.
#[doc(hidden)] pub fn object_path(id: &str) -> Option<String> {
    if id.is_empty() || id.len() > 255 || id.starts_with('.') {
        return None;
    }
    let mut count = 0usize;
    for e in id.split('.') {
        count += 1;
        if e.is_empty()
            || e.as_bytes()[0].is_ascii_digit()
            || !e.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return None;
        }
    }
    if count < 2 {
        return None;
    }
    let mut out = String::with_capacity(id.len() + 1);
    out.push('/');
    for b in id.bytes() {
        out.push(match b {
            b'.' => '/',
            b'-' => '_',
            _ => b as char,
        });
    }
    Some(out)
}
