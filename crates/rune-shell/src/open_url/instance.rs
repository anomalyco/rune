//! One running process per app: [`single_instance`](crate::single_instance).
//!
//! Windows starts a new process for every launch: a Start menu click, a `myapp://` link, a
//! clicked notification that opens a link. The first process of the app claims a named pipe
//! for the signed-in user's session (`\\.\pipe\rune-instance-<session>-<user>-<id>`); a later
//! one finds it taken, lets the first take the foreground (`AllowSetForegroundWindow`, since
//! Windows gives it only to the process the user just started), sends its launch arguments down
//! the pipe and exits. The first process reads them on a thread of its own: the links among
//! them go to `App::on_open_url` as a link the system opened with the app would, and a launch
//! without links reopens the app, which brings its front window forward.
//!
//! Linux starts a new process for every launch too (a desktop entry, `xdg-open myapp://…`). The
//! first process binds a Unix socket in the user's runtime folder
//! (`$XDG_RUNTIME_DIR/rune-instance-<id>.sock`, which only the user can reach); a later one
//! connects, sends the same message and waits for the same answer. A socket left by a process
//! that died refuses the connection: the launch removes it and binds its own. One held by a
//! process that doesn't answer is taken over the same way, as Windows passes over its name.
//! Launches claim one at a time (a lock beside the socket), so two can't both take one over.
//! A later launch also sends its activation token (`XDG_ACTIVATION_TOKEN`, `DESKTOP_STARTUP_ID`),
//! which the window the launch brings forward (or the next one the app opens) is activated with.
//!
//! The first Linux process also owns the app's id as a name on the session bus and serves
//! `org.freedesktop.Application` there (`dbus`), as a `DBusActivatable` desktop entry and
//! `gio launch`/`gio open` expect: `Activate` and `ActivateAction` reopen the app, and `Open`
//! sends its links to `App::on_open_url` and its `file://` URIs to `App::on_open_files`. The
//! `activation-token` (or `desktop-startup-id`) in their platform data is kept as a socket
//! launch's token is. The socket stays what decides which process is the first.
//!
//! The links of the launch that started the first process come from its arguments
//! ([`launch_arguments`]), so `App::on_open_url` gets those too (and on Linux
//! `App::on_open_files` its `file://` URIs).
//!
//! Which arguments are links: every `scheme://…` one, until the app names the schemes it
//! registered ([`url_schemes`](crate::url_schemes)); from then on only an argument on one of
//! them. Without that a flag's value (`--server http://localhost:4096`) is taken for a link, and
//! a later launch that carries one doesn't reopen the app.
//!
//! macOS keeps one process per app bundle itself and hands links to it, so there a process
//! started from its bundle only says yes. One started from an executable outside a bundle (a
//! `target/debug` build, a launcher script's) gets nothing from Launch Services: a second one
//! starts beside the first, and the links it was started with go nowhere. Such a process claims
//! the same per-user socket as Linux (in `/tmp/rune-<uid>`, mode 0700), so a later launch's links reach the
//! first one's `App::on_open_url`, and its own launch links reach its own.

/// Makes this process the app's only running one, before it opens a window (Windows, Linux).
///
/// Returns false when another process of the app already runs: this launch's links went to
/// its `App::on_open_url`, or, without links, it brought its front window forward, so return
/// from `main` without opening a window. Returns true when this is the first process, which
/// from now on receives the launches that follow, and also when the first can't be reached
/// (it hangs or is exiting), so the launch still opens a window. A launch that reaches the first
/// while it quits (its windows closing) starts the app again once that process has exited, as
/// `Tx::relaunch` does, instead of being lost with it. `id` names the app (its
/// reverse-DNS identifier); builds that should run side by side use different ids.
///
/// Linux: the first process also owns `id` on the session bus (when it's a valid bus name and the
/// `dbus` feature is on) and serves `org.freedesktop.Application` at `/` plus `id` with its dots
/// as slashes, so a desktop entry with `DBusActivatable=true` (named `<id>.desktop`) reaches it.
/// `Activate` and `ActivateAction` reopen the app (`App::on_reopen`; the action's name isn't
/// passed on), and `Open` sends links to `App::on_open_url` and `file://` URIs to
/// `App::on_open_files`. The launch's activation token is passed on to the window it brings
/// forward, or else to the next window the app opens (`AppHandle::open`). The name is taken
/// without queueing: while an earlier process still holds it (it hasn't exited or called
/// `release_instance`, or it hangs and this one took its socket over), this process serves only
/// the socket. A `DBusActivatable` entry also needs the desktop file named `<id>.desktop` and a
/// session service file (`dbus-1/services/<id>.service`) that starts the app.
///
/// macOS: true for a process started from its app bundle (Launch Services already reaches the
/// running app). A process started from an executable outside a bundle claims the socket as Linux
/// does (without the session bus), so a later such launch's links reach this one. To opt a bundled
/// macOS app into the same Unix-socket handoff for direct CLI launches (such as
/// `Example.app/Contents/MacOS/Example --add ./notes`), call [`single_instance_with`] with
/// [`SingleInstanceOptions::macos_bundled`].
///
/// Other platforms: always true.
pub fn single_instance(id: &str) -> bool {
    single_instance_with(id, SingleInstanceOptions::new())
}

/// Options for [`single_instance_with`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SingleInstanceOptions {
    macos_bundled: bool,
}

impl SingleInstanceOptions {
    /// Returns the default options, matching [`single_instance`].
    pub const fn new() -> Self {
        Self { macos_bundled: false }
    }

    /// macOS: when `true`, a process running inside an `.app` bundle also claims the per-user Unix
    /// socket so direct CLI launches forward their raw arguments and caller working directory to
    /// the running instance's `App::on_open_args` (and links or reopens) instead of starting a
    /// second process.
    ///
    /// Defaults to `false`, leaving bundled macOS apps to Launch Services alone (no socket or
    /// listener thread; `open -n` and sandboxed bundles are unaffected). Has no effect on other
    /// platforms or on unbundled macOS executables, which already claim the socket.
    pub const fn macos_bundled(mut self, enabled: bool) -> Self {
        self.macos_bundled = enabled;
        self
    }
}

/// Whether a macOS process should claim the per-user single-instance Unix socket.
#[doc(hidden)]
pub const fn should_claim_macos_socket(bundled: bool, options: SingleInstanceOptions) -> bool {
    !bundled || options.macos_bundled
}

#[cfg(target_os = "macos")]
static MACOS_SOCKET_CLAIMED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Like [`single_instance`], configured with [`SingleInstanceOptions`].
pub fn single_instance_with(id: &str, options: SingleInstanceOptions) -> bool {
    #[cfg(not(target_os = "macos"))]
    let _ = options;
    // Enter lazy update-handoff (`'M'` + Linux `'G'` gate) before waiting on `RUNE_RELAUNCH_AFTER`
    // or claiming/forwarding the single-instance lock so the supervisor never times out waiting for
    // `'M'` and a parked Linux replacement never touches the socket before `'G'`.
    #[cfg(not(target_arch = "wasm32"))]
    rune_core::handoff::enter_if_not_yet();
    // A relaunch (`Tx::relaunch`) claims once the process it restarts has let go.
    let primary = {
        #[cfg(target_os = "windows")]
        {
            crate::relaunch::wait_for_previous_release();
            windows::claim(id)
        }
        #[cfg(not(any(target_os = "windows", target_arch = "wasm32")))]
        crate::relaunch::wait_for_previous();
        #[cfg(target_os = "linux")]
        {
            linux::claim(id)
        }
        #[cfg(target_os = "macos")]
        {
            if should_claim_macos_socket(crate::relaunch::bundled(), options) {
                let claimed = linux::claim(id);
                if claimed {
                    MACOS_SOCKET_CLAIMED.store(true, std::sync::atomic::Ordering::Release);
                }
                claimed
            } else {
                true
            }
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        {
            let _ = id;
            true
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    if !primary {
        // Launch was handed to an already-running primary instance and the caller is about to
        // return `0`; satisfy `'R'` / `$RUNE_READY_DIR` so a racing update does not roll back.
        crate::platform::ready_signal::note_ready(
            crate::platform::ready_signal::ReadySource::Forwarded,
        );
    }
    primary
}

/// Lets go of the app's single-instance name before the process ends (Windows, Linux): call it
/// once the app holds nothing a next process of it needs (its files closed). A launch that came
/// while the app quit was handed on to a new process (`single_instance`), which claims the name as
/// soon as this returns rather than when this process is gone. Without it the name goes with the
/// process. Elsewhere it does nothing.
pub fn release_instance() {
    #[cfg(target_os = "windows")]
    windows::release();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    linux::release();
}

/// Whether a launch argument is a link: `scheme://…`, with a scheme of at least two letters,
/// digits, `+`, `-` or `.`, starting with a letter. A Windows path (`C:\…`) and a flag aren't.
#[cfg_attr(not(any(target_os = "windows", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub fn is_link(arg: &str) -> bool {
    let Some((scheme, _)) = arg.split_once("://") else { return false };
    // A one-letter scheme is a Windows drive path (`C://...`), never a link.
    scheme.len() >= 2 && super::scheme::is_scheme(scheme)
}

/// The schemes the app named as its own (`url_schemes`), lowercased; none while it hasn't.
#[doc(hidden)] pub static SCHEMES: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);

/// Names the URL schemes the app registered for itself (Windows, Linux): from now on only a
/// launch argument on one of them is a link for `App::on_open_url`, as macOS hands the app only
/// links on the schemes its bundle declares. Call it first thing in `main`, before
/// `single_instance`.
///
/// Until it is called every `scheme://…` argument is a link. An app with flags that take a URL
/// (`myapp --server http://localhost:4096`) then gets the flag's value in `App::on_open_url`,
/// and with `single_instance` a later launch with such a flag isn't a launch without links, so
/// it doesn't reopen the app.
///
/// It registers nothing with the system: an installer does that, or
/// AppHandle::register_url_scheme. Schemes compare without case. macOS and other platforms:
/// does nothing.
pub fn url_schemes<I, S>(schemes: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let schemes = schemes.into_iter().map(|s| s.as_ref().to_ascii_lowercase()).collect();
    let prev = SCHEMES.lock().unwrap_or_else(|e| e.into_inner()).replace(schemes);
    drop(prev);
}

/// Whether `arg` is a link the app opens: a link ([`is_link`]) and, when the app named its
/// schemes, on one of them.
#[doc(hidden)] pub fn opens(arg: &str, schemes: Option<&[String]>) -> bool {
    if !is_link(arg) {
        return false;
    }
    let Some(schemes) = schemes else { return true };
    arg.split_once("://").is_some_and(|(scheme, _)| schemes.iter().any(|s| s.eq_ignore_ascii_case(scheme)))
}

/// Decides whether `single_instance`'s Linux session-bus `org.freedesktop.Application` service
/// should start for the claimed app id (`App::single_instance_dbus`).
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
#[doc(hidden)] pub fn should_serve_dbus(enabled: bool, claimed_id: Option<&str>, released: bool) -> bool {
    enabled && !released && claimed_id.is_some()
}

/// Starts Linux's `org.freedesktop.Application` session-bus service for a claimed
/// `single_instance` when `enabled` is true (`App::single_instance_dbus`). No-op on other
/// platforms or when the `dbus` feature is off.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn start_dbus(enabled: bool) {
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    linux::start_dbus(enabled);
    #[cfg(not(all(target_os = "linux", feature = "dbus")))]
    let _ = enabled;
}

/// A launch's arguments as links for `App::on_open_url` and files for `App::on_open_files`, in
/// order. Linux: a local `file://` URI (what a desktop entry's `%U` passes for a file) is a file,
/// and no `file:` URI is a link. Every other argument on a scheme the app opens is a link.
/// Non-UTF-8 arguments and plain paths are neither: they stay intact in `LaunchArgs` for
/// `App::on_open_args` and the app's own argument parsing.
#[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub fn sort_arguments<A: AsRef<std::ffi::OsStr>>(args: &[A]) -> (Vec<String>, Vec<std::path::PathBuf>) {
    let schemes = SCHEMES.lock().unwrap_or_else(|e| e.into_inner());
    sort_with(args, schemes.as_deref())
}

/// `sort_arguments` with the app's schemes (`url_schemes`) given.
#[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos")), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn sort_with<A: AsRef<std::ffi::OsStr>>(args: &[A], schemes: Option<&[String]>) -> (Vec<String>, Vec<std::path::PathBuf>) {
    sort_os(&mut args.iter().map(<A as AsRef<std::ffi::OsStr>>::as_ref), schemes)
}

/// Non-generic body of `sort_with`: one copy for every caller's argument type.
#[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub fn sort_os(args: &mut dyn Iterator<Item = &std::ffi::OsStr>, schemes: Option<&[String]>) -> (Vec<String>, Vec<std::path::PathBuf>) {
    #[cfg(target_os = "linux")]
    {
        let mut links = Vec::new();
        let mut files = Vec::new();
        for arg in args {
            let Some(arg) = arg.to_str() else { continue };
            if arg.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:")) {
                files.extend(file_uri::file_path(arg));
            } else if opens(arg, schemes) {
                links.push(arg.to_owned());
            }
        }
        (links, files)
    }
    #[cfg(not(target_os = "linux"))]
    {
        (
            args.filter_map(|a| a.to_str())
                .filter(|a| opens(a, schemes))
                .map(str::to_owned)
                .collect(),
            Vec::new(),
        )
    }
}

/// The links and files among this process's launch arguments (Windows passes a link to the
/// process it starts for it as an argument, Linux a link or a file's URI). Uses `args_os()` so
/// valid non-UTF-8 Unix filenames never panic.
#[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub fn launch_arguments() -> (Vec<String>, Vec<std::path::PathBuf>) {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    sort_arguments(&args)
}

/// The loop's side of a later launch without links (`on_relaunch`), and the window it brings
/// forward (Windows).
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[doc(hidden)] pub use handoff::{exited, launches_waiting, served};
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[allow(unused_imports)]
#[doc(hidden)] pub use handoff::on_relaunch;
#[cfg(target_os = "linux")]
#[doc(hidden)] pub use handoff::token_waiting;

/// A reopen is over (Linux): a token its launch left that no window took goes, so an unrelated
/// window opened later doesn't take it. A launch with links keeps its token for the window the
/// hook opens (`AppHandle::open` from `on_open_url`).
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn reopen_done() {
    handoff::take_token();
}

/// The token a window opens with: its own, or else (Linux) the one a launch handed to this
/// process (`single_instance`) left for the window it brings forward, used once.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn handed_token(own: Option<String>) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        own.or_else(handoff::take_token)
    }
    #[cfg(not(target_os = "linux"))]
    own
}
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use windows::{raise_front, released};

/// What Windows' pipe and Linux's socket share: the message, its answers and their waits, and
/// what the first process does with a launch it took (and macOS's, outside a bundle).
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[cfg_attr(not(feature = "desktop-shell"), allow(dead_code))]
#[doc(hidden)] pub mod handoff {
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    #[doc(hidden)] pub use super::frame::{DecodedMessage, HEAD_LEN, MAGIC_LEN, MAGIC_V2, MAGIC_V3, decode_v2, decode_v3};
    /// Legacy v2 magic alias kept for internal tests.
    #[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
    #[doc(hidden)] pub const MAGIC: &[u8] = MAGIC_V2;
    /// The running process took the launch.
    #[doc(hidden)] pub const ACCEPTED: u8 = b'A';
    /// The running process quits: the launch claims the instance once it lets go.
    #[doc(hidden)] pub const QUITTING: u8 = b'Q';
    /// How long a launch waits for the running process to answer before it takes the name for
    /// held by nobody. A healthy process answers in 63-82 µs (p50-p95, Windows, release); this
    /// leaves room for one that waits for a busy CPU, and is what a launch pays while a killed
    /// process's pipe lingers and its pid can't be read.
    #[doc(hidden)] pub const ANSWER_WITHIN: Duration = Duration::from_millis(50);
    /// The most a launch's arguments may take.
    #[doc(hidden)] pub const MAX_MESSAGE: usize = 1 << 20;
    /// How long a later launch keeps trying to reach the first process.
    #[doc(hidden)] pub const REACH_FOR: Duration = Duration::from_secs(5);
    /// How long a launch handed on by a quitting process waits for it to let go of the name.
    #[doc(hidden)] pub const HANDED_WAIT: Duration = Duration::from_secs(10);

    /// How long a handed-on activation token is kept for a window to use; compositors let them
    /// lapse soon after.
    const TOKEN_FOR: Duration = Duration::from_secs(20);
    /// How many acted-on launch ids the running process remembers.
    const IDS_KEPT: usize = 64;

    /// This launch's id: random, once per process.
    fn launch_id() -> &'static str {
        static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        ID.get_or_init(|| {
            use std::hash::BuildHasher;
            let half = |salt: u8| std::collections::hash_map::RandomState::new().hash_one((salt, std::process::id(), crate::time::now()));
            format!("{:016x}{:016x}", half(0), half(1))
        })
    }

    /// This launch's v3 wire message: `MAGIC_V3`, body length (u32 LE), and byte-safe TLV records
    /// for its launch id, optional activation token, optional caller `cwd`, and raw `OsString`
    /// arguments (`args_os()`).
    #[doc(hidden)] pub fn message() -> Vec<u8> {
        let token = launch_token();
        let cwd = std::env::current_dir().ok();
        let args: Vec<OsString> = std::env::args_os().skip(1).collect();
        super::frame::encode_v3(launch_id(), token.as_deref(), cwd.as_deref(), &args)
    }

    /// The activation token the desktop started this launch with (Linux).
    fn launch_token() -> Option<String> {
        #[cfg(target_os = "linux")]
        {
            ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"].into_iter().find_map(|k| crate::env::var(k).filter(|t| !t.is_empty()))
        }
        #[cfg(not(target_os = "linux"))]
        None
    }

    type Relaunch = Box<dyn Fn() -> bool + Send>;

    /// Sends a launch without links to the loop as a reopen; set once the loop runs.
    static RELAUNCH: Mutex<Option<Relaunch>> = Mutex::new(None);

    /// Launches handed to the loop (a reopen, raw args, or links for `App::on_open_url`) that no
    /// shown window has served yet; once the loop has ended (`exited`), a launch starts the app
    /// again instead.
    type PendingLaunch = (Instant, Vec<OsString>, Option<PathBuf>, Option<String>);

    struct Waiting {
        launches: Vec<PendingLaunch>,
        exited: bool,
    }

    static WAITING: Mutex<Waiting> = Mutex::new(Waiting { launches: Vec::new(), exited: false });
    /// The ids of the last launches acted on, oldest first.
    static ACTED: Mutex<std::collections::VecDeque<String>> = Mutex::new(std::collections::VecDeque::new());
    /// Whether `WAITING` holds a launch: the loop's per-turn check costs a load.
    static PENDING: AtomicBool = AtomicBool::new(false);
    /// A launch older than this when the loop ends was served by a window that went later (an app
    /// that runs on without windows, then quits): it doesn't start the app again.
    const UNSERVED_FOR: Duration = Duration::from_secs(5);

    /// The activation token of the last launch handed to this process, and when it came: used
    /// once, and only within `TOKEN_FOR`.
    #[derive(Default)]
    #[doc(hidden)] pub struct KeptToken(Option<(Instant, String)>);

    impl KeptToken {
        #[doc(hidden)] pub fn keep(&mut self, token: Option<String>, now: Instant) {
            if let Some(token) = token.filter(|t| !t.is_empty()) { self.0 = Some((now, token)); }
        }
        #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
        #[doc(hidden)] pub fn waiting(&self, now: Instant) -> bool {
            self.0.as_ref().is_some_and(|(at, _)| now.saturating_duration_since(*at) < TOKEN_FOR)
        }
        #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
        #[doc(hidden)] pub fn take(&mut self, now: Instant) -> Option<String> {
            self.0.take().filter(|(at, _)| now.saturating_duration_since(*at) < TOKEN_FOR).map(|(_, t)| t)
        }
    }

    static TOKEN: Mutex<KeptToken> = Mutex::new(KeptToken(None));

    /// Keeps a handed-on launch's activation token for the window it brings forward.
    #[doc(hidden)] pub fn keep_token(token: Option<String>) {
        TOKEN.lock().unwrap_or_else(|e| e.into_inner()).keep(token, crate::time::now());
    }

    /// Whether a handed-on launch's activation token waits for a window, unlapsed.
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub fn token_waiting() -> bool {
        TOKEN.lock().unwrap_or_else(|e| e.into_inner()).waiting(crate::time::now())
    }

    /// A handed-on launch's activation token, once: the next window opened activates with it.
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub fn take_token() -> Option<String> {
        TOKEN.lock().unwrap_or_else(|e| e.into_inner()).take(crate::time::now())
    }

    /// Whether the loop has started (`on_relaunch`), whether or not it has ended since (`exited`).
    #[cfg_attr(not(all(target_os = "linux", feature = "dbus")), allow(dead_code))]
    #[doc(hidden)] pub fn loop_started() -> bool {
        let started = RELAUNCH.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        started || WAITING.lock().unwrap_or_else(|e| e.into_inner()).exited
    }

    /// Whether a launch waits for a shown window to serve it.
    #[doc(hidden)] pub fn launches_waiting() -> bool {
        PENDING.load(Ordering::Acquire)
    }

    /// The loop goes on with a window shown: the launches so far reached it.
    #[doc(hidden)] pub fn served() {
        let dropped = std::mem::take(&mut WAITING.lock().unwrap_or_else(|e| e.into_inner()).launches);
        PENDING.store(false, Ordering::Release);
        drop(dropped);
    }

    /// The loop ended: each launch no window served starts the app again once this process lets
    /// go of the instance, as does every launch from now on.
    #[doc(hidden)] pub fn exited() {
        let launches = {
            let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
            waiting.exited = true;
            std::mem::take(&mut waiting.launches)
        };
        for (at, args, cwd, token) in launches {
            if at.elapsed() < UNSERVED_FOR {
                crate::relaunch::spawn_with(args, cwd, token);
            }
        }
    }

    /// The loop runs: a launch without links calls `relaunch` from now on (`WakeEvent::Reopen`).
    #[allow(dead_code)]
    #[doc(hidden)] pub fn on_relaunch(relaunch: impl Fn() -> bool + Send + 'static) {
        on_relaunch_boxed(Box::new(relaunch));
    }

    #[doc(hidden)] pub fn on_relaunch_boxed(relaunch: Box<dyn Fn() -> bool + Send + 'static>) {
        #[cfg(target_os = "macos")]
        if crate::relaunch::bundled() && !super::MACOS_SOCKET_CLAIMED.load(Ordering::Acquire) {
            return;
        }
        let prev = RELAUNCH.lock().unwrap_or_else(|e| e.into_inner()).replace(relaunch);
        drop(prev);
    }

    /// What a later launch hands this process: its raw `OsString` arguments and optional caller
    /// working directory (for `App::on_open_args` and quitting restarts), its links and files, its
    /// activation token (`XDG_ACTIVATION_TOKEN` for a process it starts), and whether it came from
    /// a secondary CLI process (`deliver_args`) rather than a D-Bus `Activate`/`Open` call.
    #[doc(hidden)] pub struct Launch {
        #[doc(hidden)] pub args: Vec<OsString>,
        #[doc(hidden)] pub cwd: Option<PathBuf>,
        #[doc(hidden)] pub links: Vec<String>,
        #[doc(hidden)] pub files: Vec<PathBuf>,
        #[doc(hidden)] pub token: Option<String>,
        #[doc(hidden)] pub deliver_args: bool,
    }

    /// A later launch's decoded message: its raw args to `App::on_open_args`, its links to
    /// `App::on_open_url`, its `file://` URIs to `App::on_open_files`, or, when unhandled, a
    /// reopen. One that comes while the app quits, or that the loop hadn't taken when it ended,
    /// starts the app again with them once this process has exited, as `Tx::relaunch` does. A
    /// launch whose id was acted on already is skipped: false.
    #[doc(hidden)] pub fn relaunched(msg: DecodedMessage) -> bool {
        if let Some(id) = msg.id.as_ref().filter(|s| !s.is_empty()) {
            let mut acted = ACTED.lock().unwrap_or_else(|e| e.into_inner());
            if acted.contains(id) {
                return false;
            }
            acted.push_back(id.clone());
            if acted.len() > IDS_KEPT {
                acted.pop_front();
            }
        }
        deliver(launch(msg));
        true
    }

    /// Turns a decoded socket/pipe launch into a `Launch`.
    #[doc(hidden)] pub fn launch(msg: DecodedMessage) -> Launch {
        let (links, files) = super::sort_arguments(&msg.args);
        Launch {
            args: msg.args,
            cwd: msg.cwd,
            links,
            files,
            token: msg.token,
            deliver_args: true,
        }
    }

    /// Whether a launch reopens the app: it brings neither links nor files for those hooks.
    #[doc(hidden)] pub fn reopens(links: &[String], files: &[PathBuf]) -> bool {
        links.is_empty() && files.is_empty()
    }

    /// Hands a launch to the loop: raw `LaunchArgs` to `App::on_open_args`, its links and files
    /// to their hooks, or, with none handled, a reopen. While the app quits, or once the loop has
    /// ended, it starts the app again instead.
    #[doc(hidden)] pub fn deliver(launch: Launch) {
        let Launch { args, cwd, links, files, token, deliver_args } = launch;
        if crate::quit::quitting() {
            crate::relaunch::spawn_with(args, cwd, token);
            return;
        }
        {
            let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
            if waiting.exited {
                drop(waiting);
                crate::relaunch::spawn_with(args, cwd, token);
                return;
            }
            waiting.launches.push((crate::time::now(), args.clone(), cwd.clone(), token.clone()));
            PENDING.store(true, Ordering::Release);
        }
        keep_token(token);
        let handled_by_args = deliver_args
            && super::super::incoming::receive_args(super::LaunchArgs::new(args, cwd));
        if reopens(&links, &files) && !handled_by_args {
            let sent = RELAUNCH.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|relaunch| relaunch());
            if !sent {
                exited();
            }
            return;
        }
        for link in links {
            super::super::incoming::receive(link);
        }
        if !files.is_empty() {
            #[cfg(target_os = "linux")]
            super::super::incoming::receive_files(files);
        }
    }
}

#[doc(hidden)] pub mod frame;
pub use frame::LaunchArgs;

#[cfg(all(feature = "desktop-shell", target_os = "windows"))]
#[doc(hidden)] pub mod windows;
#[cfg(all(not(feature = "desktop-shell"), target_os = "windows"))]
#[allow(dead_code)]
#[doc(hidden)] pub mod windows {
    #[inline(always)]
    #[doc(hidden)] pub fn claim(_id: &str) -> bool { true }
    #[inline(always)]
    #[doc(hidden)] pub fn release() {}
    #[inline(always)]
    #[doc(hidden)] pub fn released(_pid: u32) -> bool { true }
    #[inline(always)]
    #[doc(hidden)] pub fn raise_front() {}
}

/// Linux's socket, which a macOS process outside a bundle claims too.
#[cfg(all(feature = "desktop-shell", any(target_os = "linux", target_os = "macos")))]
#[doc(hidden)] pub mod linux;
#[cfg(all(not(feature = "desktop-shell"), any(target_os = "linux", target_os = "macos")))]
#[allow(dead_code)]
#[doc(hidden)] pub mod linux {
    #[inline(always)]
    #[doc(hidden)] pub fn claim(_id: &str) -> bool { true }
    #[inline(always)]
    #[doc(hidden)] pub fn release() {}
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    #[inline(always)]
    #[doc(hidden)] pub fn start_dbus(_enabled: bool) {}
}

#[cfg(all(feature = "desktop-shell", target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub mod dbus;

/// Lazily populates [`crate::window::shell_hooks`] on first use by desktop `crate::window` and
/// `crate::overlay`, registered through [`crate::window::shell_hooks::register_bootstrap`].
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn ensure_window_shell_hooks() {
    crate::window::shell_hooks::register(crate::window::shell_hooks::WindowShellHooks {
        #[cfg(feature = "desktop-shell")]
        tray_remove_all: crate::tray::remove_all,
        #[cfg(feature = "desktop-shell")]
        handoff_drain_prev_pid_asn: crate::handoff::drain_prev_pid_asn,
        #[cfg(feature = "desktop-shell")]
        desktop_pointer_enter_running: crate::desktop_pointer::enter_running_raw,
        #[cfg(feature = "desktop-shell")]
        desktop_pointer_drain: crate::desktop_pointer::drain,
        #[cfg(feature = "desktop-shell")]
        desktop_pointer_shutdown: crate::desktop_pointer::shutdown,
        #[cfg(all(feature = "desktop-shell", target_os = "linux", feature = "x11"))]
        desktop_pointer_has_active_subscribers: crate::desktop_pointer::has_active_subscribers,
        #[cfg(feature = "desktop-shell")]
        new_power_watch: || Box::new(crate::power::PowerWatch::default()),
        instance_start_dbus: start_dbus,
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        instance_on_relaunch: handoff::on_relaunch_boxed,
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        instance_launches_waiting: launches_waiting,
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        instance_served: served,
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        instance_exited: exited,
        #[cfg(target_os = "linux")]
        instance_reopen_done: reopen_done,
        #[cfg(target_os = "linux")]
        instance_token_waiting: token_waiting,
        #[cfg(target_os = "windows")]
        instance_raise_front: raise_front,
        #[cfg(target_os = "windows")]
        instance_released: released,
        instance_handed_token: handed_token,
        incoming_prepare: super::incoming::prepare,
        incoming_listen: super::incoming::listen_erased,
        incoming_settle: super::incoming::settle,
        session_lock_connect: |wake| crate::session_lock::hub().connect(wake),
        session_lock_set_supported: |supported| crate::session_lock::hub().set_supported(supported),
        session_lock_drain: || crate::session_lock::hub().drain(),
        session_lock_disconnect: || crate::session_lock::hub().disconnect(),
        #[cfg(all(
            feature = "desktop-shell",
            any(target_os = "windows", target_os = "macos", target_os = "linux")
        ))]
        taskbar_apply_to_window: crate::taskbar::apply_to_window,
        #[cfg(all(
            feature = "desktop-shell",
            any(target_os = "macos", target_os = "linux")
        ))]
        taskbar_remove_window: crate::taskbar::remove_window,
        #[cfg(all(feature = "desktop-shell", target_os = "linux"))]
        taskbar_register_window_app_id: crate::taskbar::linux::register_window_app_id,
        #[cfg(target_os = "macos")]
        new_materials: || Box::new(crate::system_material::macos::Materials::new()),
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        new_materials: || Box::new(crate::system_material::windows::Materials::new()),
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        system_material_set_policy_waker: crate::system_material::windows::set_policy_waker,
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        system_material_windows_current_policy: crate::system_material::windows::current_policy,
        #[cfg(target_os = "macos")]
        system_material_present_draws: crate::system_material::present_draws,
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        system_material_windows_present_draws: crate::system_material::windows_present_draws,
        system_material_announce: crate::system_material::announce,
        #[cfg(target_os = "macos")]
        new_native_views: |flag| Box::new(crate::native_view::macos::NativeViews::new(flag)),
        #[cfg(target_os = "windows")]
        new_native_views: || Box::new(crate::native_view::windows::NativeViews::default()),
        #[cfg(all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ))]
        new_native_views: || Box::new(crate::native_view::linux::NativeViews::default()),
        native_view_present_draws: crate::native_view::present_draws,
    });
}

#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android"))),
))]
#[doc(hidden)] pub extern "C" fn register_window_shell_hooks_bootstrap_ctor() {
    crate::window::shell_hooks::register_bootstrap(ensure_window_shell_hooks);
}

// SAFETY: ELF `.init_array` holds C-ABI function pointers invoked when the binary or shared
// library loads (before `main`). `register_bootstrap` only stores a static `fn` pointer into an
// uncontended `OnceLock` slot with zero heap allocation, TLS, or OS syscalls.
#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
#[allow(unsafe_code)]
#[used]
#[unsafe(link_section = ".init_array")]
#[doc(hidden)] pub static REGISTER_WINDOW_SHELL_HOOKS_BOOTSTRAP: extern "C" fn() =
    register_window_shell_hooks_bootstrap_ctor;

// SAFETY: Mach-O `__DATA,__mod_init_func` holds C-ABI function pointers invoked by dyld before
// `main`. Never take `&REGISTER_WINDOW_SHELL_HOOKS_BOOTSTRAP` (macOS 13+ `ld-prime` lowers it into
// `__TEXT,__init_offsets`).
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
#[doc(hidden)] pub static REGISTER_WINDOW_SHELL_HOOKS_BOOTSTRAP: extern "C" fn() =
    register_window_shell_hooks_bootstrap_ctor;

// SAFETY: PE/COFF `.CRT$XCU` holds C-ABI static initializer pointers invoked by the Windows CRT
// (both MSVC and GNU/MinGW) before `main`, matching `rune-window/src/win32/event_loop.rs`.
// `register_bootstrap` only stores a static `fn` pointer into a `OnceLock` slot.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[used]
#[unsafe(link_section = ".CRT$XCU")]
#[doc(hidden)] pub static REGISTER_WINDOW_SHELL_HOOKS_BOOTSTRAP: extern "C" fn() =
    register_window_shell_hooks_bootstrap_ctor;



#[cfg(target_os = "linux")]
#[doc(hidden)] pub mod file_uri;
