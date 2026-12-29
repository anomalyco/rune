//! Startup, lifetime flags, and event-loop entry points on [`App`].

use std::cell::RefCell;
use std::rc::Rc;

use super::{Args, HeadlessRun};

use super::*;

/// Explicit lifecycle state machine for an [`App::init_send`] background prewarm task.
enum PrewarmInitState<T> {
    /// Prewarm closure has not been spawned yet (headless runs, invalid `--scene` exits,
    /// `wasm32`, or before the native event loop begins building).
    Cold(Box<dyn FnOnce() -> T + Send>),
    /// Prewarm closure is executing on `"rune-app-init"` in parallel with event-loop startup.
    #[cfg(not(target_arch = "wasm32"))]
    Running(std::thread::JoinHandle<T>),
    /// Prewarm result has been consumed by [`App::try_into_parts`].
    Taken,
}

impl<T: Send + 'static> PrewarmInitState<T> {
    #[cfg(not(target_arch = "wasm32"))]
    fn start(&mut self) {
        let prev = std::mem::replace(self, Self::Taken);
        match prev {
            Self::Cold(prewarm) => {
                // Keep the closure recoverable if `Builder::spawn` fails (e.g. OS thread limit)
                // so `take()` can still run it synchronously rather than losing the initializer.
                let slot = Arc::new(std::sync::Mutex::new(Some(prewarm)));
                let worker_slot = Arc::clone(&slot);
                match std::thread::Builder::new()
                    .name("rune-app-init".into())
                    .spawn(move || {
                        #[cfg(target_os = "macos")]
                        crate::platform::macos::launch::interactive();
                        let f = worker_slot
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .take()
                            .expect("prewarm init closure taken once");
                        f()
                    })
                {
                    Ok(handle) => *self = Self::Running(handle),
                    Err(_) => {
                        if let Some(f) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                            *self = Self::Cold(f);
                        }
                    }
                }
            }
            Self::Running(handle) => *self = Self::Running(handle),
            Self::Taken => {}
        }
    }

    fn take(&mut self) -> T {
        match std::mem::replace(self, Self::Taken) {
            Self::Cold(prewarm) => prewarm(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Running(handle) => match handle.join() {
                Ok(value) => value,
                Err(payload) => std::panic::resume_unwind(payload),
            },
            Self::Taken => unreachable!("PrewarmInitState::take called after Taken"),
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    fn is_running(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            matches!(self, Self::Running(_))
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }
}

/// RAII wrapper around [`PrewarmInitState`] that joins and reaps any still-`Running`
/// `"rune-app-init"` worker when dropped before [`PrewarmInitState::take`] (e.g. `EventLoop::build()`
/// failure, invalid `--scene`, or early drop) without double-panicking on unwind.
struct PrewarmInitSlot<T>(PrewarmInitState<T>);

impl<T> Drop for PrewarmInitSlot<T> {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let PrewarmInitState::Running(handle) =
            std::mem::replace(&mut self.0, PrewarmInitState::Taken)
        {
            let _reaped = handle.join().is_ok();
        }
    }
}

#[doc(hidden)] pub trait PrewarmInit<S> {
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    fn start(&mut self);
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    fn starter(&self) -> Box<dyn FnOnce()>;
    fn finish(self: Box<Self>) -> S;
    #[cfg(any(test, feature = "test-hooks"))]
    fn is_running(&self) -> bool;
}

struct TypedPrewarmInit<T, F> {
    state: Rc<RefCell<PrewarmInitSlot<T>>>,
    finish: Option<F>,
}

impl<S, T, F> PrewarmInit<S> for TypedPrewarmInit<T, F>
where
    T: Send + 'static,
    F: FnOnce(T) -> S + 'static,
{
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    fn start(&mut self) {
        self.state.borrow_mut().0.start();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn starter(&self) -> Box<dyn FnOnce()> {
        let state = Rc::clone(&self.state);
        Box::new(move || state.borrow_mut().0.start())
    }

    fn finish(mut self: Box<Self>) -> S {
        let finish = self.finish.take().expect("PrewarmInit::finish called once");
        let prewarmed = self.state.borrow_mut().0.take();
        finish(prewarmed)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    fn is_running(&self) -> bool {
        self.state.borrow().0.is_running()
    }
}

#[doc(hidden)] pub enum AppInit<S> {
    Spec,
    Sync(Box<dyn FnOnce() -> S>),
    Prewarm(Box<dyn PrewarmInit<S>>),
}

impl<S: 'static> App<S> {
    /// Build the first state with `f` instead of [`AppSpec::init`], so it can capture and move
    /// handles the host already made (such as a channel, observer, or [`AppHandle`]) without
    /// thread-local globals. Scenes (`--scene`) and saved-state restoration still apply on top.
    ///
    /// See also [`App::init_send`], [`App::new_with`], [`App::with_state`],
    /// [`AppSpec::without_init`], and [`AppSpec::with_init`].
    pub fn init(mut self, f: impl FnOnce() -> S + 'static) -> Self {
        self.init = AppInit::Sync(Box::new(f));
        self
    }

    /// Split state initialization into a `Send` `prewarm` stage that overlaps native event-loop
    /// startup on a dedicated worker thread (`"rune-app-init"`) and a main-thread `finish` stage
    /// that assembles the final state `S` (allowing `!Send` handles such as `Rc` or `AppHandle`).
    ///
    /// On native windowed runs, `prewarm` begins right before the OS event loop initializes;
    /// headless runs, `--scene` failures, and `wasm32` keep `prewarm` lazy (running it
    /// synchronously only after scene validation succeeds, or dropping it unused on error).
    /// Panics inside `prewarm` propagate onto the main thread when `finish` joins it; if startup
    /// fails before `finish` runs (for example `EventLoop::build()` returns an error), dropping
    /// `App` joins and reaps the in-flight worker cleanly without double-panicking. Scenes
    /// (`--scene`) and saved-state restoration still apply on top.
    pub fn init_send<T, P, F>(mut self, prewarm: P, finish: F) -> Self
    where
        T: Send + 'static,
        P: FnOnce() -> T + Send + 'static,
        F: FnOnce(T) -> S + 'static,
    {
        self.init = AppInit::Prewarm(Box::new(TypedPrewarmInit {
            state: Rc::new(RefCell::new(PrewarmInitSlot(PrewarmInitState::Cold(Box::new(prewarm))))),
            finish: Some(finish),
        }));
        self
    }

    /// Starts any [`App::init_send`] prewarm closure on `"rune-app-init"` if still `Cold`.
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn start_prewarm_init(&mut self) {
        if let AppInit::Prewarm(prewarm) = &mut self.init {
            prewarm.start();
        }
    }

    /// Captures a main-thread starter closure that transitions an [`App::init_send`] state from
    /// `Cold` to `Running` right before `EventLoop::build()` blocks on platform startup.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    #[doc(hidden)] pub fn prewarm_init_starter(&self) -> Option<Box<dyn FnOnce()>> {
        match &self.init {
            AppInit::Prewarm(prewarm) => Some(prewarm.starter()),
            AppInit::Spec | AppInit::Sync(_) => None,
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn prewarm_init_is_running(&self) -> bool {
        match &self.init {
            AppInit::Prewarm(prewarm) => prewarm.is_running(),
            AppInit::Spec | AppInit::Sync(_) => false,
        }
    }

    /// Seed the app with an already-constructed initial `state` instead of calling
    /// [`AppSpec::init`]. Scenes (`--scene`) and saved-state restoration still apply on top.
    ///
    /// Equivalent to `self.init(move || state)`.
    pub fn with_state(self, state: S) -> Self {
        self.init(move || state)
    }

    /// Read Rune's flags from `argv` (without the program name) instead of the process's
    /// arguments. An app that owns its command line passes only what it means for Rune, often
    /// nothing.
    pub fn args(mut self, argv: impl IntoIterator<Item = String>) -> Self {
        self.argv = Some(argv.into_iter().collect());
        self
    }

    /// Start without a window; `AppHandle::open` or `activate` shows it. Implies `keep_running`.
    pub fn windowless(mut self) -> Self {
        self.open = false;
        self.windowless_if = None;
        self.keep_running = true;
        self
    }

    /// Decide whether to start without a window once the OS [`LaunchReason`](super::LaunchReason)
    /// is captured, before the first window is created.
    ///
    /// On macOS, AppKit only delivers the launch `kAEOpenApplication` Apple Event during
    /// `applicationDidFinishLaunching:` (after `App` is built), so this predicate runs there and
    /// skips speculative pre-launch GPU/font warm-up and early pre-`finishLaunching` init. When
    /// `predicate` returns `true`, the app starts without a window and implies
    /// [`keep_running`](Self::keep_running), matching [`windowless`](Self::windowless).
    pub fn windowless_if(
        mut self,
        predicate: impl FnOnce(super::LaunchReason) -> bool + 'static,
    ) -> Self {
        self.windowless_if = Some(Box::new(predicate));
        self
    }

    /// Start without a window when the OS launched this process as a login item
    /// ([`LaunchReason::LoginItem`](super::LaunchReason::LoginItem)); otherwise open normally.
    ///
    /// Equivalent to `self.windowless_if(LaunchReason::is_login_item)`.
    pub fn windowless_at_login(self) -> Self {
        self.windowless_if(super::LaunchReason::is_login_item)
    }

    /// Evaluates any deferred [`windowless_if`](Self::windowless_if) predicate against `reason`.
    #[doc(hidden)]
    pub fn apply_launch_reason(&mut self, reason: super::LaunchReason) {
        if let Some(predicate) = self.windowless_if.take()
            && predicate(reason)
        {
            self.open = false;
            self.keep_running = true;
        }
    }

    /// Whether this app must wait for the OS launch reason before creating its first window.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    pub(crate) fn needs_launch_reason(&self) -> bool {
        self.windowless_if.is_some()
    }

    /// Whether this app itself (ignoring attached secondary windows) opens or prewarms a native
    /// surface at launch.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    pub(crate) fn opens_at_launch_self(&self) -> bool {
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        let has_launch_overlay = self.overlays.iter().any(|o| o.opens_at_launch());
        #[cfg(any(target_os = "ios", target_os = "android"))]
        let has_launch_overlay = false;
        (self.open && self.windowless_if.is_none()) || has_launch_overlay
    }

    /// Whether this app (or any secondary window / overlay registered on it) opens or prewarms a
    /// native surface at launch rather than starting completely windowless.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    #[doc(hidden)] pub fn opens_at_launch(&self) -> bool {
        self.opens_at_launch_self()
            || self.windows.iter().any(crate::AnyWindowSpec::opens_at_launch)
    }

    /// Closing the window, or a failed window creation, keeps the app and event loop running
    /// until `AppHandle::quit` or `Tx::quit` (for tray apps and apps that retry on `window_error`).
    pub fn keep_running(mut self) -> Self {
        self.keep_running = true;
        self
    }

    /// Closing the window also releases the GPU device and renderer (and destroys the window
    /// everywhere), so an app idling without a window holds no UI GPU memory. Reopening
    /// recreates them, which costs a device creation.
    pub fn release_gpu_when_closed(mut self) -> Self {
        self.release_gpu = true;
        self
    }

    /// Releases this window's GPU device, renderer, and swap-chain surface once the window stays
    /// minimized for `after`, while keeping the native window, node tree, focus, scroll state,
    /// and timers intact. Restoring the window recreates the GPU device and surface automatically
    /// without counting as a device loss or software-fallback strike.
    ///
    /// Disabled by default (`None`): windows keep their GPU device while minimized unless you
    /// opt in. Reattaching on restore costs a device and surface creation. Ignored under
    /// [`GpuLossPolicy::Terminal`](crate::GpuLossPolicy::Terminal), on mobile, and on the web.
    ///
    /// ```no_run
    /// use std::time::Duration;
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Tray Tool", (800.0, 600.0), || (), |_, _| el()))
    ///     .release_gpu_when_minimized(Duration::from_secs(30))
    ///     .run();
    /// ```
    pub fn release_gpu_when_minimized(mut self, after: std::time::Duration) -> Self {
        self.release_gpu_minimized = Some(after);
        self
    }

    /// On macOS, detaches and releases only this window's `CAMetalLayer` surface once the window
    /// stays hidden, minimized, or inside a hidden application (`Tx::hide_app` / Command-H) for
    /// `after`, while keeping the native window, GPU device, renderer, node tree, focus, scroll
    /// state, and GPU caches intact. This frees the last presented full-size drawable retained by
    /// `CAMetalLayer`'s image queue without paying for a window or GPU device rebuild on reopen.
    ///
    /// Showing, unminimizing, or uncovering the window recreates the surface on the same GPU
    /// device automatically without counting as a device loss or software-fallback strike.
    /// Detaching waits until any pending native full-screen exit or in-flight drawable finishes.
    ///
    /// Disabled by default (`None`). Ignored on launchers, non-macOS platforms, mobile, and the
    /// web.
    ///
    /// ```no_run
    /// use std::time::Duration;
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Tray Tool", (800.0, 600.0), || (), |_, _| el()))
    ///     .release_surface_when_hidden(Duration::from_secs(5))
    ///     .run();
    /// ```
    pub fn release_surface_when_hidden(mut self, after: std::time::Duration) -> Self {
        self.release_surface_hidden = Some(after);
        self
    }

    /// Runs until the app quits. Agent-tooling arguments (`--snap`, `--tree`, ...) render
    /// headless instead: the window requests are ignored there, and updates apply each frame.
    /// Prints the error to stderr and exits 1 when the app can't start (no display, or the first
    /// window can't be created) or loses its display connection, or exits 2 when a headless
    /// tooling run (`--snap`, `--tree`, ...) fails (panics on wasm32); use [`App::try_run`] to
    /// receive the error instead of exiting. See `keep_running`.
    pub fn run(self) {
        #[cfg(target_arch = "wasm32")]
        started(self.try_run());
        #[cfg(target_os = "android")]
        if let Err(err) = self.try_run() {
            eprintln!("rune: android host failed to start: {err}");
        }
        #[cfg(target_os = "ios")]
        if let Err(err) = self.try_run() {
            eprintln!("rune: iOS host failed to start: {err}");
        }
        #[cfg(all(not(target_arch = "wasm32"), not(target_os = "android"), not(target_os = "ios")))]
        finish_start(self.run_start(RunScope::Process).map(|_| ()));
    }

    /// `run`, returning an error instead of exiting when CLI argument, scene, or headless tooling
    /// checks fail, the event loop can't start or fails, or the first window can't be created
    /// (unless `keep_running` or `windowless` is set). `--help` prints help to stderr and returns
    /// `Ok(())`. Extra CLI arguments and headless run state stay scoped to this thread/call so
    /// consecutive and parallel tests remain isolated.
    #[cfg(target_arch = "wasm32")]
    pub fn try_run(mut self) -> Result<(), String> {
        if let Some(argv) = self.argv.take() {
            set_extra_args(argv);
        }
        web_try_run(self)
    }

    #[cfg(target_os = "android")]
    pub fn try_run(self) -> Result<(), String> {
        android_try_run(self)
    }

    #[cfg(target_os = "ios")]
    pub fn try_run(self) -> Result<(), String> {
        ios_try_run(self)
    }

    #[cfg(all(not(target_arch = "wasm32"), not(target_os = "android"), not(target_os = "ios")))]
    pub fn try_run(self) -> Result<(), String> {
        self.try_run_report().map(|_| ())
    }

    /// [`Self::try_run`], also returning the completed
    /// [`HeadlessRun`] report when this call ran headlessly and
    /// published one (`None` for windowed runs, `--help`, `--html`, or `--list-*`). Keeps
    /// [`headless_run`](fn@super::headless_run) scoped to the call and restores the previous slot on
    /// return or unwind.
    #[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
    pub fn try_run_report(self) -> Result<Option<&'static HeadlessRun>, String> {
        self.try_run().map(|()| None)
    }

    /// [`Self::try_run`], also returning the completed
    /// [`HeadlessRun`] report when this call ran headlessly and
    /// published one (`None` for windowed runs, `--help`, `--html`, or `--list-*`). Keeps
    /// [`headless_run`](fn@super::headless_run) scoped to the call and restores the previous slot on
    /// return or unwind.
    #[cfg(all(not(target_arch = "wasm32"), not(target_os = "android"), not(target_os = "ios")))]
    pub fn try_run_report(self) -> Result<Option<&'static HeadlessRun>, String> {
        finish_try_start_report(self.run_start(RunScope::Scoped))
    }

    #[cfg(all(not(target_arch = "wasm32"), not(target_os = "android"), not(target_os = "ios")))]
    fn run_start(mut self, scope: RunScope) -> Result<Option<&'static HeadlessRun>, StartError> {
        let (args, extra) = match self.argv.take() {
            Some(argv) => tooling_hooks::try_parse_from(argv)?,
            None => tooling_hooks::try_parse_process_split()?,
        };
        let _extra = match scope {
            RunScope::Scoped => Some(ExtraArgsGuard::push(extra)),
            RunScope::Process => {
                set_process_extra_args(extra);
                None
            }
        };
        // Windows' word dictionaries start loading now, on their own thread (`rune_text::segmenter`).
        #[cfg(target_os = "windows")]
        rune_text::segmenter::install();
        if args.headless() {
            #[cfg(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"))]
            {
                let primary_key = self.primary_window_key().to_owned();
                let multi = !self.windows.is_empty()
                    || self.has_pending_headless_overlays()
                    || args.desktop.is_some();
                let windows = std::mem::take(&mut self.windows);
                let accessory = self.accessory;
                let main: crate::AnyWindowSpec = if multi {
                    crate::WindowSpec::from_app(primary_key, self).into()
                } else {
                    let options = self.window_options.clone();
                    crate::WindowSpec { key: primary_key, app: self, options, on_created: None }.into()
                };
                tooling_hooks::run_headless_app(main, windows, accessory, multi, args, scope)
            }
            #[cfg(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")))]
            Err(StartError::Window(WITHOUT_TOOLING.into()))
        } else {
            self.prepare_crash_capture();
            if self.open && let Some(name) = args.scene.as_deref() {
                resolve_scene(&self.spec, name).map_err(StartError::Headless)?;
            }
            crate::window::run(self, args).map_err(StartError::Window)?;
            Ok(None)
        }
    }
}

impl<S: 'static> App<S> {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn resolve_args(&mut self, inherited: Args) -> Args {
        self.argv.take().map_or(inherited, tooling_hooks::parse_from)
    }

    #[doc(hidden)] pub fn try_resolve_args(&mut self, inherited: Args) -> Result<Args, StartError> {
        match self.argv.take() {
            Some(argv) => tooling_hooks::try_parse_from(argv).map(|(args, _)| args),
            None => Ok(inherited),
        }
    }

    /// On web: the canvas sits inline in the page (`canvas_id` without `full_viewport`, or with
    /// `fit_content_height`) rather than covering the viewport.
    #[cfg_attr(not(any(test, feature = "test-hooks", target_arch = "wasm32")), allow(dead_code))]
    #[doc(hidden)] pub fn web_inline(&self) -> bool {
        self.canvas_id.is_some() && (self.fit_content_height || !self.full_viewport)
    }

    /// The state is boxed as soon as `init` returns it, and passed on as a pointer
    /// (`app::runtime_for_configured`): an unoptimised build gives each by-value move its own
    /// stack slot, so a large state's launch frames otherwise grew with its size.
    #[doc(hidden)] pub fn into_parts(self, scene: Option<&str>) -> (AppSpec<S>, Box<S>, Arc<Shared<S>>, RuntimeConfig<S>) {
        self.try_into_parts(scene).unwrap_or_else(|e| die(&e))
    }

    /// Fallible counterpart of [`Self::into_parts`]; validates `scene` before running `init`.
    #[doc(hidden)] pub fn try_into_parts(
        mut self,
        scene: Option<&str>,
    ) -> Result<(AppSpec<S>, Box<S>, Arc<Shared<S>>, RuntimeConfig<S>), String> {
        let scene_fn = scene.map(|name| resolve_scene(&self.spec, name)).transpose()?;
        let (state, scene_setup, scene_windows) = crate::with_scene_setup_windows(|| {
            tooling_hooks::time_init(|| {
                let mut state = Box::new(match self.init {
                    AppInit::Spec => (self.spec.init)(),
                    AppInit::Sync(init) => init(),
                    AppInit::Prewarm(prewarm) => prewarm.finish(),
                });
                if let Some(bytes) = self.saved_state.take_initial() {
                    let _ = self.saved_state.restore(&mut state, &bytes);
                }
                if let Some(f) = scene_fn { f(&mut state); }
                state
            })
        });
        #[cfg(not(target_arch = "wasm32"))]
        for spec in crate::downcast_scene_windows::<S>(scene_windows) {
            let handle = crate::WindowHandle::new(&spec.key);
            let _ = self.shared.push_shared_window(spec, handle);
        }
        #[cfg(target_arch = "wasm32")]
        drop(scene_windows);
        if !scene_setup.is_empty() {
            self.runtime.scene_setup = Some(scene_setup);
        }
        if let Some(policy) = self.window_options.blur_policy_override() {
            self.runtime.blur_policy = policy;
        }
        if let Some(policy) = self.window_options.backdrop_blur_batching_override() {
            self.runtime.backdrop_blur_batching = policy;
        }
        if let Some(on) = self.window_options.text_drag_and_drop_override() {
            self.runtime.text_drag_and_drop = on;
        }
        Ok((self.spec, state, self.shared, self.runtime))
    }
}

#[cfg(target_arch = "wasm32")]
fn web_try_run<S: 'static>(app: App<S>) -> Result<(), String> {
    crate::platform::target_hooks::web_run_app(crate::platform::target_hooks::ErasedWebApp::from_app(app))
}

#[cfg(target_os = "android")]
fn android_try_run<S: 'static>(mut app: App<S>) -> Result<(), String> {
    let inspect = app.inspect_socket.take();
    let render_policy = crate::platform::target_hooks::AndroidRenderPolicy::from_app(&app);
    let key = app.primary_window_key().to_owned();
    crate::platform::target_hooks::android_run_windows(
        Box::new(move |_| vec![crate::WindowSpec::from_app(key, app).into()]),
        inspect,
        Some(render_policy),
    )
}

#[cfg(target_os = "ios")]
fn ios_try_run<S: 'static>(app: App<S>) -> Result<(), String> {
    crate::platform::target_hooks::ios_run(crate::platform::target_hooks::ErasedIosApp::from_app(app))
}
