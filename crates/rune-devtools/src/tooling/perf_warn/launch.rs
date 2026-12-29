//! How long launch took to put the first frame up, split into the app's parts (`main` before
//! `run`, `init` and the first view build) and Rune's (window, GPU and drawing). Warns once
//! when the app's parts pass 100 ms: they are what `on_ready` can take off the first frame.
//! Rune's own time doesn't count toward it, so a debug build's slow GPU setup stays quiet.

#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
use std::{sync::Mutex, time::{Duration, Instant}};

/// The app's share of the first frame, in ms, before it warns.
#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
const APP_MS: f64 = 100.0;

#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
#[derive(Default)]
struct Launch {
    /// When `run` started, and how long the process had run by then.
    run: Option<(Instant, Option<Duration>)>,
    init: Option<Duration>,
    view: Option<Duration>,
    done: bool,
}

#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
static LAUNCH: Mutex<Launch> = Mutex::new(Launch { run: None, init: None, view: None, done: false });

/// `App::run` starts a window.
#[cfg(debug_assertions)]
#[inline(always)]
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn run_starts() {
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    {
        super::warm();
        let age = process_age();
        LAUNCH.lock().unwrap().run.get_or_insert((crate::time::now(), age));
    }
}

/// Runs the app's `init`.
#[cfg(debug_assertions)]
#[inline(always)]
#[doc(hidden)] pub fn init<T>(f: impl FnOnce() -> T) -> T {
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    let start = crate::time::now();
    let out = super::timed("init", f);
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    {
        let mut launch = LAUNCH.lock().unwrap();
        if launch.run.is_some() && launch.init.is_none() { launch.init = Some(start.elapsed()); }
    }
    out
}

/// Records the first window commit duration `elapsed` after [`run_starts`].
#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
#[doc(hidden)] pub fn record_first_view(elapsed: Duration) {
    let mut launch = LAUNCH.lock().unwrap();
    if launch.run.is_some() && launch.view.is_none() { launch.view = Some(elapsed); }
}

/// The first window's first frame is ready.
#[cfg(debug_assertions)]
#[inline(always)]
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn first_frame() {
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    {
        let mut launch = LAUNCH.lock().unwrap();
        let Some((run, age)) = launch.run.filter(|_| !launch.done) else { return };
        launch.done = true;
        let ms = |d: Option<Duration>| d.map_or(0.0, |d| d.as_secs_f64() * 1000.0);
        let (setup, init, view) = (ms(age), ms(launch.init), ms(launch.view));
        let total = setup + ms(Some(run.elapsed()));
        drop(launch);
        if let Some(message) = report(setup, init, view, total) { super::warn_once("first frame".into(), || message); }
    }
}

/// The warning for a first frame `total` ms after the process started, `setup` ms of it in
/// `main` before `run`, `init` in `init` and `view` in the first view build; none while the
/// app's parts stay under `APP_MS`.
#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
#[doc(hidden)] pub fn report(setup: f64, init: f64, view: f64, total: f64) -> Option<String> {
    if setup + init + view <= APP_MS { return None }
    let rune = (total - setup - init - view).max(0.0);
    let parts = [(setup, "setup in `main` before `run`"), (init, "`init`"), (view, "the first `view`")];
    let slowest = parts.iter().max_by(|a, b| a.0.total_cmp(&b.0)).map_or("", |p| p.1);
    Some(format!(
        "first frame took {total:.0} ms (setup {setup:.0} ms, init {init:.0} ms, first view {view:.0} ms, window and \
         GPU {rune:.0} ms); the slowest is {slowest}: start slow work from `on_ready`"
    ))
}

pub use rune_host::platform::process_age::*;
