//! Startup, lifetime flags, and event-loop entry points on [`App`].

use super::*;

impl<S: 'static> App<S> {
    /// Build the first state with `f` instead of [`AppSpec::init`], so it can capture and move
    /// handles the host already made (such as a channel, observer, or [`AppHandle`]) without
    /// thread-local globals. Scenes (`--scene`) and saved-state restoration still apply on top.
    ///
    /// See also [`App::new_with`], [`App::with_state`], [`AppSpec::without_init`], and
    /// [`AppSpec::with_init`].
    pub fn init(mut self, f: impl FnOnce() -> S + 'static) -> Self {
        self.init = Some(Box::new(f));
        self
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
        self.keep_running = true;
        self
    }

    /// Whether this app (or any secondary window / overlay registered on it) opens or prewarms a
    /// native surface at launch rather than starting completely windowless.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    pub(crate) fn opens_at_launch(&self) -> bool {
        self.open
            || self.windows.iter().any(crate::AnyWindowSpec::opens_at_launch)
            || self.overlays.iter().any(|o| o.opens_at_launch())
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

    /// Runs until the app quits. Agent-tooling arguments (`--snap`, `--tree`, ...) render
    /// headless instead: the window requests are ignored there, and updates apply each frame.
    /// Prints the error to stderr and exits 1 when the app can't start (no display, or the first
    /// window can't be created) or loses its display connection, or exits 2 when a headless
    /// tooling run (`--snap`, `--tree`, ...) fails (panics on wasm32); use [`App::try_run`] to
    /// receive the error instead of exiting. See `keep_running`.
    pub fn run(self) {
        #[cfg(target_arch = "wasm32")]
        crate::tooling::started(self.try_run());
        #[cfg(target_os = "android")]
        if let Err(err) = self.try_run() {
            eprintln!("rune: android host failed to start: {err}");
        }
        #[cfg(target_os = "ios")]
        if let Err(err) = self.try_run() {
            eprintln!("rune: iOS host failed to start: {err}");
        }
        #[cfg(all(not(target_arch = "wasm32"), not(target_os = "android"), not(target_os = "ios")))]
        crate::tooling::finish_start(self.run_start(crate::tooling::RunScope::Process).map(|_| ()));
    }

    /// `run`, returning an error instead of exiting when CLI argument, scene, or headless tooling
    /// checks fail, the event loop can't start or fails, or the first window can't be created
    /// (unless `keep_running` or `windowless` is set). `--help` prints help to stderr and returns
    /// `Ok(())`. Extra CLI arguments and headless run state stay scoped to this thread/call so
    /// consecutive and parallel tests remain isolated.
    #[cfg(target_arch = "wasm32")]
    pub fn try_run(mut self) -> Result<(), String> {
        if let Some(argv) = self.argv.take() {
            crate::tooling::set_extra_args(argv);
        }
        crate::platform::web::run(self)
    }

    #[cfg(target_os = "android")]
    pub fn try_run(self) -> Result<(), String> {
        crate::platform::android::run(self)
    }

    #[cfg(target_os = "ios")]
    pub fn try_run(self) -> Result<(), String> {
        crate::platform::ios::run(self)
    }

    #[cfg(all(not(target_arch = "wasm32"), not(target_os = "android"), not(target_os = "ios")))]
    pub fn try_run(self) -> Result<(), String> {
        self.try_run_report().map(|_| ())
    }

    /// [`Self::try_run`], also returning the completed
    /// [`HeadlessRun`](crate::tooling::HeadlessRun) report when this call ran headlessly and
    /// published one (`None` for windowed runs, `--help`, `--html`, or `--list-*`). Keeps
    /// [`crate::tooling::headless_run`] scoped to the call and restores the previous slot on
    /// return or unwind.
    #[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
    pub fn try_run_report(self) -> Result<Option<&'static crate::tooling::HeadlessRun>, String> {
        self.try_run().map(|()| None)
    }

    /// [`Self::try_run`], also returning the completed
    /// [`HeadlessRun`](crate::tooling::HeadlessRun) report when this call ran headlessly and
    /// published one (`None` for windowed runs, `--help`, `--html`, or `--list-*`). Keeps
    /// [`crate::tooling::headless_run`] scoped to the call and restores the previous slot on
    /// return or unwind.
    #[cfg(all(not(target_arch = "wasm32"), not(target_os = "android"), not(target_os = "ios")))]
    pub fn try_run_report(self) -> Result<Option<&'static crate::tooling::HeadlessRun>, String> {
        crate::tooling::finish_try_start_report(self.run_start(crate::tooling::RunScope::Scoped))
    }

    #[cfg(all(not(target_arch = "wasm32"), not(target_os = "android"), not(target_os = "ios")))]
    fn run_start(mut self, scope: crate::tooling::RunScope) -> Result<Option<&'static crate::tooling::HeadlessRun>, crate::tooling::StartError> {
        let (args, extra) = match self.argv.take() {
            Some(argv) => Args::try_parse_from(argv)?,
            None => Args::try_parse_process_split()?,
        };
        let _extra = match scope {
            crate::tooling::RunScope::Scoped => Some(crate::tooling::ExtraArgsGuard::push(extra)),
            crate::tooling::RunScope::Process => {
                crate::tooling::set_process_extra_args(extra);
                None
            }
        };
        // Windows' word dictionaries start loading now, on their own thread (`rune_text::segmenter`).
        #[cfg(all(target_os = "windows", not(feature = "segmenter-dictionaries")))]
        rune_text::segmenter::install();
        if args.headless() {
            #[cfg(any(feature = "tooling", debug_assertions))]
            {
                let headless = match scope {
                    crate::tooling::RunScope::Scoped => Some(crate::tooling::HeadlessScopeGuard::enter()),
                    crate::tooling::RunScope::Process => {
                        #[cfg(not(test))]
                        rune_core::headless::set_headless(true);
                        #[cfg(test)]
                        rune_core::headless::set_headless_for_thread(Some(true));
                        #[cfg(all(not(test), feature = "media"))]
                        crate::audio::set_headless_audio(true);
                        #[cfg(all(test, feature = "media"))]
                        crate::audio::set_headless_audio_for_thread(Some(true));
                        None
                    }
                };
                if matches!(scope, crate::tooling::RunScope::Process) {
                    rune_core::handoff::enter_if_not_yet(false);
                    crate::platform::ready_signal::run_starts();
                }
                crate::render::discard_prewarm();
                crate::tooling::try_headless(self, args)?;
                if matches!(scope, crate::tooling::RunScope::Process) {
                    crate::platform::ready_signal::note_ready(
                        crate::platform::ready_signal::ReadySource::Headless,
                    );
                }
                Ok(headless.as_ref().and_then(crate::tooling::HeadlessScopeGuard::report))
            }
            #[cfg(not(any(feature = "tooling", debug_assertions)))]
            Err(crate::tooling::StartError::Window(crate::tooling::WITHOUT_TOOLING.into()))
        } else {
            if self.open && let Some(name) = args.scene.as_deref() {
                crate::tooling::resolve_scene(&self.spec, name).map_err(crate::tooling::StartError::Headless)?;
            }
            crate::window::run(self, args).map_err(crate::tooling::StartError::Window)?;
            Ok(None)
        }
    }
}

impl<S: 'static> App<S> {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn resolve_args(&mut self, inherited: Args) -> Args {
        self.argv.take().map_or(inherited, Args::parse_from)
    }

    pub(crate) fn try_resolve_args(&mut self, inherited: Args) -> Result<Args, crate::tooling::StartError> {
        match self.argv.take() {
            Some(argv) => Args::try_parse_from(argv).map(|(args, _)| args),
            None => Ok(inherited),
        }
    }

    /// On web: the canvas sits inline in the page (`canvas_id` without `full_viewport`, or with
    /// `fit_content_height`) rather than covering the viewport.
    #[cfg_attr(not(any(test, target_arch = "wasm32")), allow(dead_code))]
    pub(crate) fn web_inline(&self) -> bool {
        self.canvas_id.is_some() && (self.fit_content_height || !self.full_viewport)
    }

    /// The state is boxed as soon as `init` returns it, and passed on as a pointer
    /// (`tooling::runtime_for_configured`): an unoptimised build gives each by-value move its own
    /// stack slot, so a large state's launch frames otherwise grew with its size.
    pub(crate) fn into_parts(self, scene: Option<&str>) -> (AppSpec<S>, Box<S>, Arc<Shared<S>>, RuntimeConfig<S>) {
        self.try_into_parts(scene).unwrap_or_else(|e| crate::tooling::die(&e))
    }

    /// Fallible counterpart of [`Self::into_parts`]; validates `scene` before running `init`.
    pub(crate) fn try_into_parts(
        mut self,
        scene: Option<&str>,
    ) -> Result<(AppSpec<S>, Box<S>, Arc<Shared<S>>, RuntimeConfig<S>), String> {
        let scene_fn = scene.map(|name| crate::tooling::resolve_scene(&self.spec, name)).transpose()?;
        let (state, scene_setup, scene_windows) = crate::with_scene_setup_windows(|| {
            crate::tooling::perf_warn::launch::init(|| {
                let mut state = Box::new(match self.init {
                    Some(init) => init(),
                    None => (self.spec.init)(),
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
        Ok((self.spec, state, self.shared, self.runtime))
    }
}
