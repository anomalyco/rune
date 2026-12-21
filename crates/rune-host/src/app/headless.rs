//! Headless [`Runtime`](crate::Runtime) construction from an [`App`](crate::App) without a window,
//! for tests and offline tooling.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::runtime::{RuntimeCore, Waker};
use crate::{App, Env, Runtime};

#[inline(never)]
fn connect_headless_wakers(shared_core: &Arc<super::SharedCore>) -> (Arc<AtomicBool>, Waker) {
    let woken = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&woken);
    shared_core.connect(Arc::new(move || {
        flag.store(true, Ordering::Release);
    }));
    let core = Arc::clone(shared_core);
    let setup_waker: Waker = Arc::new(move || core.wake_app());
    (woken, setup_waker)
}

#[inline(never)]
fn wire_headless_core(
    core: &mut RuntimeCore,
    primary_key: &str,
    chrome: super::Chrome,
    titlebar: Option<crate::Titlebar>,
    borderless: bool,
) {
    core.host.foreground_lease.arm();
    // Keep Live updates on their own `live_pending()` lane (matching desktop hosts) so they do
    // not trip `AppHandle::wake`'s `woken` flag.
    core.set_live_waker(Arc::new(|| {}));
    core.set_window_key(Some(primary_key));
    core.headless_chrome(chrome, titlebar, borderless);
}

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
    /// [`Runtime::request_close_window`], and its playground attached, closed, if it's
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

    #[inline(never)]
    fn build_headless_runtime(mut self, size: (f32, f32), env: Env, run_on_ready: bool) -> Runtime<S> {
        #[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
        let playground = self.playground.take();
        let (chrome, titlebar, borderless) = (self.chrome, self.titlebar, self.window_options.borderless);
        let on_ready = if run_on_ready { self.on_ready.take() } else { None };
        let mut lifecycle = crate::app::shared_runtime::HeadlessLifecycle {
            on_close_request: self.on_close_request,
            on_quit_request: self.on_quit_request,
            on_quit_key: self.on_quit_key,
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
        let shared_defaults = crate::app::shared_runtime::SharedWindowDefaults::from_app(&self);
        let primary_key = self.primary_window_key().to_owned();
        let startup_shared: Vec<_> = std::mem::take(&mut self.windows)
            .into_iter()
            .filter_map(|w| w.into_shared_spec::<S>().ok())
            .collect();
        super::headless_run::note_headless_runtime();
        let (spec, state, shared, mut runtime) = self.into_parts(None);
        runtime.respect_user_font_smoothing = false;
        let (woken, setup_waker) = connect_headless_wakers(&shared.core);
        lifecycle.cleanup_wake = Some(Arc::clone(&setup_waker));
        let mut rt =
            super::runtime_for_configured(&spec, state, size, env, setup_waker, Some(runtime));
        wire_headless_core(rt.core_mut(), &primary_key, chrome, titlebar, borderless);
        shared.menus.sync_app_menu_title(rt.core_mut());
        #[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
        if let Some(playground) = playground.filter(super::tooling_hooks::ErasedPlayground::is_enabled) {
            playground.attach_headless(&mut rt, &spec);
        }
        rt.attach_headless_lifecycle(Box::new(lifecycle));
        let shared_windows = crate::app::shared_runtime::HeadlessSharedState::new_host(
            &rt,
            shared,
            woken,
            shared_defaults,
            env,
            startup_shared,
        );
        rt.attach_headless_shared_windows(Box::new(shared_windows));
        *rt
    }
}

use crate::render::Gpu;
use super::headless_stepper::{HeadlessStepper, HeadlessStepperConfig};

#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
impl<S: 'static> App<S> {
    /// Builds a pull-based deterministic [`HeadlessStepper`] for this app, creating a headless
    /// GPU device (or adopting [`App::with_gpu`] when provided).
    #[inline]
    pub fn headless_stepper(self, config: HeadlessStepperConfig) -> Result<HeadlessStepper<S>, String> {
        HeadlessStepper::new(self, config)
    }

    /// Builds a pull-based deterministic [`HeadlessStepper`] sharing an existing [`Arc<Gpu>`].
    #[inline]
    pub fn headless_stepper_with_gpu(
        self,
        gpu: Arc<Gpu>,
        config: HeadlessStepperConfig,
    ) -> Result<HeadlessStepper<S>, String> {
        HeadlessStepper::with_gpu(self, gpu, config)
    }
}

#[cfg(not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")))]
impl<S: 'static> App<S> {
    #[doc(hidden)]
    #[inline]
    pub fn headless_stepper(self, config: HeadlessStepperConfig) -> Result<HeadlessStepper<S>, String> {
        HeadlessStepper::new(self, config)
    }

    #[doc(hidden)]
    #[inline]
    pub fn headless_stepper_with_gpu(
        self,
        gpu: Arc<Gpu>,
        config: HeadlessStepperConfig,
    ) -> Result<HeadlessStepper<S>, String> {
        HeadlessStepper::with_gpu(self, gpu, config)
    }
}
