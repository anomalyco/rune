//! The playground in an app's tests: [`App::headless_runtime`] attaches it, and
//! [`Runtime::open_playground`] opens a story the way `--playground NAME --variant V` does.

use super::*;
use crate::{App, ElementInfo, Env, Runtime};

impl<S: 'static> App<S> {
    /// A runtime for this app with no window, as a headless render builds it: the state from
    /// `AppSpec::init` (or [`App::init`]'s closure), `AppSpec::setup` given a thread-safe waker
    /// routed through the app's [`AppHandle`](crate::AppHandle) queue, the app's fonts, `poll`
    /// and `on_key`, its [`AppHandle`](crate::AppHandle) update queue drained at the start of
    /// [`Runtime::frame`], its main-window close/quit hooks ([`App::on_close_request`],
    /// [`App::on_quit_request`], [`App::on_quit_request_with_reason`], [`App::on_close`],
    /// [`App::on_quit`], [`App::on_quit_cleanup`], [`App::keep_visible_during_quit_cleanup`]) for
    /// [`Runtime::request_close`] / [`Runtime::request_quit`] / [`Runtime::quit_cleanup_status`],
    /// any startup
    /// [`App::shared_window`] or [`AppHandle::open_shared_window`](crate::AppHandle::open_shared_window)
    /// specs materialized for [`Runtime::with_window`] / [`Runtime::shared_window_keys`] /
    /// [`Runtime::request_close_window`], and its [`App::playground`] attached, closed, if it's
    /// enabled (by default, in debug builds, so in `cargo test`). Nothing is read from the command
    /// line. Call [`Runtime::frame`] to build the first frame.
    ///
    /// [`App::on_ready`] is skipped and dropped so tests do not accidentally start background work.
    /// Use [`Self::headless_runtime_with_on_ready`] to opt into running `on_ready` once after the
    /// first frame.
    pub fn headless_runtime(self, size: (f32, f32), env: Env) -> Runtime<S> {
        self.build_headless_runtime(size, env, false)
    }

    /// Same as [`Self::headless_runtime`], but retains [`App::on_ready`] and runs it once
    /// immediately after the primary runtime's first [`Runtime::frame`] completes.
    ///
    /// The first frame builds with the initial state (for example, a loading screen) before
    /// `on_ready` receives a headless [`WindowHandle`](crate::WindowHandle) whose
    /// [`key`](crate::WindowHandle::key) matches the primary runtime's window key (`"main"` by
    /// default). Any updates sent through [`AppHandle`](crate::AppHandle) during `on_ready` (or
    /// later from work it starts) stay queued and apply on the next [`Runtime::frame`]. Secondary
    /// shared windows opened through
    /// [`AppHandle::open_shared_window`](crate::AppHandle::open_shared_window) during `on_ready`
    /// materialize immediately after it returns; per-window
    /// [`SharedWindowSpec::on_ready`](crate::SharedWindowSpec::on_ready) hooks are not run.
    ///
    /// Closing the main window ([`Runtime::request_close`]) or accepting a quit
    /// ([`Runtime::request_quit`]) before the first frame skips and drops `on_ready`. Honors
    /// [`App::recover_panics`] ([`PanicPhase::Update`](crate::PanicPhase::Update)), matching the
    /// desktop runtime, and does not write the process-global `RUNE_READY_DIR` signal file.
    ///
    /// ```
    /// use rune::{App, AppSpec, Env, el};
    ///
    /// let size = (160.0, 100.0);
    /// let app = App::new(AppSpec::new("Ready", size, || 0u8, |_, _| el()));
    /// let handle = app.handle();
    /// let mut rt = app
    ///     .on_ready(move |_| handle.update(|count, _| *count += 1))
    ///     .headless_runtime_with_on_ready(size, Env::default());
    ///
    /// rt.frame(0.0);
    /// assert_eq!(rt.state, 0);
    /// rt.frame(1.0 / 60.0);
    /// assert_eq!(rt.state, 1);
    /// ```
    pub fn headless_runtime_with_on_ready(self, size: (f32, f32), env: Env) -> Runtime<S> {
        self.build_headless_runtime(size, env, true)
    }

    fn build_headless_runtime(mut self, size: (f32, f32), env: Env, run_on_ready: bool) -> Runtime<S> {
        let playground = self.playground.take();
        let (chrome, titlebar, borderless) = (self.chrome, self.titlebar, self.window_options.borderless);
        let on_ready = if run_on_ready { self.on_ready.take() } else { None };
        let mut lifecycle = crate::runtime::HeadlessLifecycle {
            on_close_request: self.on_close_request,
            on_quit_request: self.on_quit_request,
            on_close: self.on_close,
            on_quit: self.on_quit,
            on_quit_cleanup: self.on_quit_cleanup,
            keep_visible_during_quit_cleanup: self.keep_visible_during_quit_cleanup,
            cleanup_wake: None,
            on_ready,
            closed: false,
            quit_reason: None,
            quit_cleanup: Default::default(),
        };
        let shared_defaults = crate::runtime::SharedWindowDefaults::from_app(&self);
        let primary_key = self.primary_window_key().to_owned();
        let startup_shared: Vec<_> = std::mem::take(&mut self.windows)
            .into_iter()
            .filter_map(|w| w.into_shared_spec::<S>().ok())
            .collect();
        crate::credentials::note_headless_runtime();
        let (spec, state, shared, mut runtime) = self.into_parts(None);
        runtime.respect_user_font_smoothing = false;
        let woken = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let flag = std::sync::Arc::clone(&woken);
            shared.core.connect(std::sync::Arc::new(move || {
                flag.store(true, std::sync::atomic::Ordering::Release);
            }));
        }
        let setup_waker: std::sync::Arc<dyn Fn() + Send + Sync> = {
            let core = std::sync::Arc::clone(&shared.core);
            std::sync::Arc::new(move || core.wake_app())
        };
        lifecycle.cleanup_wake = Some(std::sync::Arc::clone(&setup_waker));
        let mut rt = crate::tooling::runtime_for_configured(&spec, state, size, env, setup_waker, Some(runtime));
        // Keep Live updates on their own `live_pending()` lane (matching desktop hosts) so they do
        // not trip `AppHandle::wake`'s `woken` flag.
        rt.set_live_waker(std::sync::Arc::new(|| {}));
        rt.set_window_key(Some(&primary_key));
        if let Some(playground) = playground.filter(Playground::is_enabled) {
            rt.attach_playground(Live::new(playground, &spec, false));
        }
        rt.headless_chrome(chrome, titlebar, borderless);
        rt.attach_headless_lifecycle(lifecycle);
        rt.attach_headless_shared_windows(shared, woken, shared_defaults, env, startup_shared);
        *rt
    }
}

impl<S: 'static> Runtime<S> {
    /// Opens the playground at `story` (its `"Group/Name"` path, its name, or its path's
    /// [`slug`]), on `variant` (by number from 1, or by name) if given,
    /// as `--playground NAME --variant V` and [`Tx::open_playground_at`] do. Like a handler's
    /// [`Tx::open_playground`], it applies on a frame; this one takes
    /// two that advance no time, so on return the stage is made and the steps its `'r'`
    /// trigger runs at once have run. Steps queued with [`Play::after`] run as later frames
    /// reach them. Opening the story already open makes a scene's stage again, and a story's
    /// only with a variant.
    ///
    /// Panics without a playground (see [`App::headless_runtime`]), or when it has no such
    /// story or variant, listing those it has.
    pub fn open_playground(&mut self, story: &str, variant: Option<&str>) {
        let live = self.hooks.playground.as_mut().expect(NO_PLAYGROUND);
        live.core.open_at(Some(story), variant).unwrap_or_else(|e| panic!("{e}"));
        self.settle_playground(Request::Open(Some(story.to_owned())));
    }

    /// Runs the open story's trigger on `key`, as its letter or its button in the side column
    /// does: `'r'` makes the stage again and replays. As with [`Runtime::open_playground`],
    /// its first step has run on return, and its [`Play::after`] steps wait for their frames.
    ///
    /// Panics when the playground isn't open, or its story has no trigger on `key`.
    pub fn playground_trigger(&mut self, key: char) {
        let live = self.hooks.playground.as_ref().expect("the playground isn't open: call Runtime::open_playground first");
        let request = live.core.require_trigger(key);
        self.settle_playground(request);
    }

    /// Queues `request` as a handler does, then takes two frames that advance no time: the
    /// first applies it, the second runs the steps it made due now.
    fn settle_playground(&mut self, request: Request) {
        self.update(move |_, tx| tx.cold_mut().playground.push(request));
        self.frame(0.0);
        self.frame(0.0);
    }

    /// The open story's stage state: a scene's `S`, or a [`Story`]'s own state. `None` while
    /// the playground is closed, on a [`Playground::page`] (whose stage is the real state,
    /// `self.state`), or when `P` isn't the stage's type. `self.state` stays the app's real
    /// state throughout.
    pub fn playground_state<P: 'static>(&self) -> Option<&P> {
        self.hooks.playground.as_ref()?.stage_state()?.downcast_ref()
    }

    /// The [`Env`] the open playground stage's view is built with (a story's, a scene's, or a
    /// [`Playground::page`]'s): `self.env` with `system_dark` set from the stage's appearance
    /// switch (or [`Playground::dark`] before the switch is toggled). `None` when no playground
    /// is attached or while the playground is closed.
    ///
    /// A [`Compositor`](crate::compose::Compositor) drawing over marks on the stage can read
    /// `f.rt.playground_env().unwrap_or(f.rt.env()).system_dark` so its ink follows the stage's
    /// appearance instead of only the host window's.
    pub fn playground_env(&self) -> Option<Env> {
        self.hooks.playground.as_ref()?.stage_env(&self.state, self.env)
    }

    /// The element keyed or pathed `key` on the open story's stage, as of the last frame: its
    /// rect, text, role and the rest. The playground's list and side column aren't searched;
    /// [`Runtime::find`] and [`Runtime::elements`] see the whole window.
    pub fn playground_element(&self, key: &str) -> Option<ElementInfo> {
        if !self.hooks.playground.as_ref().is_some_and(|p| p.is_open()) { return None; }
        let all = self.elements();
        let i = stage_element(&all, key)?;
        all.into_iter().nth(i)
    }
}

const NO_PLAYGROUND: &str = "this runtime has no playground: build it with App::headless_runtime from an App whose App::playground is enabled";

/// The index in `all` of the element keyed or pathed `key` on the stage, not exiting.
pub(crate) fn stage_element(all: &[ElementInfo], key: &str) -> Option<usize> {
    let named = |i: &usize| !all[*i].exiting && (all[*i].key.as_deref() == Some(key) || all[*i].path == key);
    let in_stage = |i: &usize| std::iter::successors(Some(*i), |&j| all[j].parent).any(|j| all[j].key.as_deref().is_some_and(is_stage));
    (0..all.len()).filter(named).find(in_stage)
}

impl<S: 'static> Live<S> {
    /// The open stage's own state: a scene's, or a story's.
    fn stage_state(&self) -> Option<&dyn Any> {
        if !self.core.open { return None; }
        if let Some(scene) = self.scene() { return Some(&scene.state); }
        self.core.own().map(|(own, stage)| own.state_ref(stage))
    }
}
