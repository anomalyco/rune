//! Process-wide and thread-scoped app launch state: [`extra_args`], [`set_app_id`],
//! [`is_headless`], and [`RELAUNCH_DROPS`] / [`without_relaunch_drops`].

use std::sync::OnceLock;

pub use rune_core::handoff::{RELAUNCH_DROPS, without_relaunch_drops};

static EXTRA: OnceLock<Vec<String>> = OnceLock::new();
static APP_ID: OnceLock<String> = OnceLock::new();

rune_core::tls::thread_local! {
    // Active thread-local `extra_args` slice for fallible `try_run*` calls so consecutive and
    // parallel tests stay isolated without latching the process-wide `EXTRA` `OnceLock`.
    static SCOPED_EXTRA: std::cell::Cell<Option<&'static [String]>> = const { std::cell::Cell::new(None) };
}

fn intern_extra_args(extra: Vec<String>) -> &'static [String] {
    if extra.is_empty() {
        return &[];
    }
    static POOL: std::sync::Mutex<Vec<&'static [String]>> = std::sync::Mutex::new(Vec::new());
    let mut pool = POOL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&existing) = pool.iter().find(|s| **s == extra.as_slice()) {
        return existing;
    }
    let leaked: &'static [String] = Box::leak(extra.into_boxed_slice());
    pool.push(leaked);
    leaked
}

/// Scopes [`extra_args`] to the current thread and restores the previous value on drop
/// (including during unwind).
#[must_use = "hold the guard for the duration of the scoped run"]
#[doc(hidden)] pub struct ExtraArgsGuard {
    prev: Option<&'static [String]>,
}

impl ExtraArgsGuard {
    #[doc(hidden)] pub fn push(extra: Vec<String>) -> Self {
        let slice = intern_extra_args(extra);
        let prev = SCOPED_EXTRA.with(|slot| slot.replace(Some(slice)));
        Self { prev }
    }
}

impl Drop for ExtraArgsGuard {
    fn drop(&mut self) {
        SCOPED_EXTRA.with(|slot| slot.set(self.prev));
    }
}

/// Latches `args` into the process-wide [`extra_args`] slot without running Rune's CLI parser.
///
/// Browser apps (and hosts that validate their own arguments before [`App::run`](crate::App::run))
/// can call this directly so [`extra_args`] returns those arguments without pulling in the native
/// CLI flag table or help text. The first call wins and later calls are ignored; thread-scoped
/// [`App::try_run`](crate::App::try_run) overrides still take precedence while active.
///
/// ```no_run
/// rune::tooling::set_extra_args(vec!["--theme".into(), "dark".into()]);
/// assert_eq!(rune::extra_args(), ["--theme", "dark"]);
/// ```
pub fn set_extra_args(args: Vec<String>) {
    set_extra_args_in(&EXTRA, args);
}

#[doc(hidden)] pub fn set_extra_args_in(slot: &OnceLock<Vec<String>>, args: Vec<String>) {
    slot.set(args).ok();
}

#[doc(hidden)] pub fn extra_args_in(slot: &OnceLock<Vec<String>>) -> &[String] {
    slot.get().map_or(&[], Vec::as_slice)
}

/// Latches `extra` into the process-wide `EXTRA` slot (for CLI `run*` entry points).
#[doc(hidden)] pub fn set_process_extra_args(extra: Vec<String>) {
    set_extra_args(extra);
}

/// Command-line arguments Rune didn't recognise, in order, for the app to interpret. Ready
/// before any window: called before `run` (to pick the file a window opens, say), it reads
/// Rune's flags from the process's arguments as `run` will, `--help` and a malformed flag
/// included. In a release build without Rune's `tooling` feature, Rune parses no process flags
/// and returns every argument untouched. The first read wins, so an app that passes `App::args`
/// reads this after `run` starts, or calls [`set_extra_args`] up front.
///
/// When tooling is enabled, any flag listed by `rune::tooling::flags()` (for example `--out` or
/// `--snap`, as well as its `--rune-*` alias) is consumed before `extra_args()` sees it. Pass a
/// bare `--` to stop Rune's option parsing and forward every following argument untouched, or own
/// the full command line and forward only Rune's flags via `App::args`.
pub fn extra_args() -> &'static [String] {
    if let Some(scoped) = SCOPED_EXTRA.with(std::cell::Cell::get) {
        return scoped;
    }
    if EXTRA.get().is_none() {
        super::tooling_hooks::parse_process_extra_args();
    }
    extra_args_in(&EXTRA)
}

/// The default application id windows report to the desktop (Wayland `app_id`, X11 `WM_CLASS`),
/// so compositors match them to the app's `.desktop` entry, icon and window rules. Call before
/// `run`; the first call wins and later calls are ignored. Override per window with
/// [`App::app_id`](crate::App::app_id) or [`WindowSpec::app_id`](crate::WindowSpec::app_id).
///
/// Accepts either a static string literal or an owned `String` built at runtime:
///
/// ```no_run
/// rune::set_app_id("dev.example.app");
///
/// let suffix = std::env::var("APP_SUFFIX").unwrap_or_default();
/// rune::set_app_id(format!("dev.example.app{suffix}"));
/// ```
pub fn set_app_id(id: impl Into<String>) {
    set_app_id_in(&APP_ID, id);
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[doc(hidden)] pub fn app_id() -> Option<&'static str> {
    app_id_in(&APP_ID)
}

#[doc(hidden)] pub fn set_app_id_in(slot: &OnceLock<String>, id: impl Into<String>) {
    let mut id = Some(id);
    set_app_id_once(slot, &mut || {
        id.take().expect("OnceLock init runs once").into()
    });
}

#[inline(never)]
fn set_app_id_once(slot: &OnceLock<String>, make: &mut dyn FnMut() -> String) {
    slot.get_or_init(make);
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[doc(hidden)] pub fn app_id_in(slot: &OnceLock<String>) -> Option<&str> {
    slot.get().map(String::as_str)
}

/// Whether this process runs headless: its arguments ask for an offscreen render, a scripted
/// run, a trace or a listing rather than a window, as `Args::headless` decides. Parsed from the
/// process's arguments once, so it answers before `run` (to skip a tray, global shortcuts or
/// network work in a scripted run, say), with `--help` and a malformed flag handled as `run`
/// handles them. In a release build without Rune's `tooling` feature, process arguments are not
/// parsed and this returns `false`. An app that passes `App::args` asks
/// `Args::parse_from(..).headless()` instead.
pub fn is_headless() -> bool {
    static HEADLESS: OnceLock<bool> = OnceLock::new();
    let headless = *HEADLESS.get_or_init(super::tooling_hooks::is_process_headless);
    if headless {
        rune_core::headless::set_headless(true);
        #[cfg(feature = "media")]
        crate::audio::set_headless_audio(true);
    }
    headless
}
