//! [`extra_args`]: the command-line arguments Rune leaves for the app, latched process-wide by
//! CLI `run*` entry points or scoped to one thread for a fallible `try_run*` call.

use super::{Args, EXTRA};

thread_local! {
    // Active thread-local `extra_args` slice for fallible `try_run*` calls so consecutive and
    // parallel tests stay isolated without latching the process-wide `EXTRA` `OnceLock`.
    static SCOPED_EXTRA: std::cell::Cell<Option<&'static [String]>> = const { std::cell::Cell::new(None) };
}

fn intern_extra_args(extra: Vec<String>) -> &'static [String] {
    if extra.is_empty() { return &[]; }
    static POOL: std::sync::Mutex<Vec<&'static [String]>> = std::sync::Mutex::new(Vec::new());
    let mut pool = POOL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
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
pub(crate) struct ExtraArgsGuard {
    prev: Option<&'static [String]>,
}

impl ExtraArgsGuard {
    pub(crate) fn push(extra: Vec<String>) -> Self {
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

pub(crate) fn set_extra_args_in(slot: &std::sync::OnceLock<Vec<String>>, args: Vec<String>) {
    slot.set(args).ok();
}

pub(crate) fn extra_args_in(slot: &std::sync::OnceLock<Vec<String>>) -> &[String] {
    slot.get().map_or(&[], Vec::as_slice)
}

/// Latches `extra` into the process-wide `EXTRA` slot (for CLI `run*` entry points).
pub(crate) fn set_process_extra_args(extra: Vec<String>) {
    set_extra_args(extra);
}

/// Command-line arguments Rune didn't recognise, in order, for the app to interpret. Ready
/// before any window: called before `run` (to pick the file a window opens, say), it reads
/// Rune's flags from the process's arguments as `run` will, `--help` and a malformed flag
/// included. In a release build without Rune's `tooling` feature, Rune parses no process flags
/// and returns every argument untouched. The first read wins, so an app that passes `App::args`
/// reads this after `run` starts, or calls [`set_extra_args`] up front.
pub fn extra_args() -> &'static [String] {
    if let Some(scoped) = SCOPED_EXTRA.with(std::cell::Cell::get) {
        return scoped;
    }
    if EXTRA.get().is_none() { Args::parse(); }
    extra_args_in(&EXTRA)
}
