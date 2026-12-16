//! Offscreen deterministic frame loop, timeline resolution and `--chrome` traffic-light checks.

#[cfg(any(feature = "tooling", feature = "devtools", test))]
use std::sync::Arc;

#[cfg(any(feature = "tooling", feature = "devtools", test))]
use crate::time::Instant;

use super::*;

/// Bound on extra zero-dt layout-callback passes `--settle` runs at the capture frame.
pub(in crate::tooling) const SETTLE_PASSES: usize = 3;

#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[path = "headless/app.rs"]
mod app;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[path = "headless/capture.rs"]
mod capture;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[path = "headless/clip.rs"]
mod clip;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[path = "headless/chrome.rs"]
mod chrome;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[path = "headless/frame.rs"]
mod frame;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[path = "headless/gpu_sink.rs"]
mod gpu_sink;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[path = "headless/hdr_encode.rs"]
pub(super) mod hdr_encode;
#[cfg(all(not(target_arch = "wasm32"), any(feature = "devtools", test)))]
#[path = "headless/inspect.rs"]
mod inspect;
#[cfg(all(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")), any(feature = "tooling", feature = "devtools", test)))]
#[path = "headless/overlay.rs"]
mod overlay;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[path = "headless/plan.rs"]
mod plan;
#[path = "headless/rgba.rs"]
mod rgba;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[path = "headless/run_pool.rs"]
mod run_pool;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[path = "headless/shared.rs"]
mod shared;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[path = "headless/shutter.rs"]
mod shutter;
#[cfg(not(any(feature = "tooling", feature = "devtools", test)))]
mod shutter {
    /// Maximum number of temporal subframes per captured frame for `--shutter` / [`Shutter`].
    pub const MAX_SHUTTER_SAMPLES: u32 = 64;
    /// Default film-style shutter angle in degrees (`180°`, half the frame interval).
    pub const DEFAULT_SHUTTER_ANGLE: f64 = 180.0;

    /// Temporal supersampling (motion blur) shutter configuration for headless capture and
    /// [`super::HeadlessStepper`].
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Shutter {
        pub samples: u32,
        pub angle: f64,
    }

    #[cold]
    #[inline(never)]
    fn spec_shape_err(spec: &str) -> String {
        format!("--shutter expects N or N:ANGLE (samples in 1..={MAX_SHUTTER_SAMPLES}, angle in (0, 360]): {spec}")
    }

    #[cold]
    #[inline(never)]
    fn samples_parse_err(spec: &str) -> String {
        format!("--shutter expects an integer sample count in 1..={MAX_SHUTTER_SAMPLES}, got {spec:?}")
    }

    #[cold]
    #[inline(never)]
    fn angle_parse_err(spec: &str) -> String {
        format!("--shutter angle must be a number in (0, 360] degrees, got {spec:?}")
    }

    impl Default for Shutter {
        fn default() -> Self {
            Self { samples: 1, angle: DEFAULT_SHUTTER_ANGLE }
        }
    }

    impl Shutter {
        #[inline]
        pub const fn new(samples: u32, angle: f64) -> Self { Self { samples, angle } }
        #[inline]
        pub const fn samples(samples: u32) -> Self { Self { samples, angle: DEFAULT_SHUTTER_ANGLE } }
        #[inline]
        pub const fn is_active(self) -> bool { self.samples > 1 }
        #[inline]
        pub const fn exposure_fraction(self) -> f64 { self.angle / 360.0 }

        pub fn validate(self) -> Result<(), String> {
            if self.samples == 0 || self.samples > MAX_SHUTTER_SAMPLES {
                return Err(format!("--shutter samples must be an integer in 1..={MAX_SHUTTER_SAMPLES}, got {}", self.samples));
            }
            if !self.angle.is_finite() || self.angle <= 0.0 || self.angle > 360.0 {
                return Err(format!("--shutter angle must be finite in (0, 360] degrees, got {}", self.angle));
            }
            Ok(())
        }

        pub fn parse(spec: &str) -> Result<Self, String> {
            let trimmed = spec.trim();
            let (samples_str, angle_str) = match trimmed.split_once(':') {
                Some((n, a)) => (n.trim(), Some(a.trim())),
                None => (trimmed, None),
            };
            if samples_str.is_empty() { return Err(spec_shape_err(spec)); }
            let samples = samples_str.parse::<u32>().map_err(|_| samples_parse_err(spec))?;
            let angle = match angle_str {
                None => DEFAULT_SHUTTER_ANGLE,
                Some(a) if a.is_empty() || a.contains(':') => return Err(spec_shape_err(spec)),
                Some(a) => a.parse::<f64>().map_err(|_| angle_parse_err(spec))?,
            };
            let shutter = Self { samples, angle };
            shutter.validate()?;
            Ok(shutter)
        }
    }
}
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[path = "headless/stepper.rs"]
mod stepper;
#[cfg(not(any(feature = "tooling", feature = "devtools", test)))]
#[path = "headless/stepper"]
mod stepper {
    mod stub;
    pub use stub::HeadlessStepper;

    impl<S: 'static> crate::app::App<S> {
        #[doc(hidden)]
        #[inline]
        pub fn headless_stepper(self, config: super::rgba::HeadlessStepperConfig) -> Result<HeadlessStepper<S>, String> {
            HeadlessStepper::new(self, config)
        }

        #[doc(hidden)]
        #[inline]
        pub fn headless_stepper_with_gpu(
            self,
            gpu: std::sync::Arc<crate::render::Gpu>,
            config: super::rgba::HeadlessStepperConfig,
        ) -> Result<HeadlessStepper<S>, String> {
            HeadlessStepper::with_gpu(self, gpu, config)
        }
    }
}
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[path = "headless/timeline.rs"]
mod timeline;
#[path = "headless/timings.rs"]
mod timings;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[path = "headless/windows.rs"]
mod windows;

pub use rgba::{HeadlessPixelFormat, HeadlessStepperConfig, LinearRgbaFrame, RgbaFrame};
pub use shutter::{DEFAULT_SHUTTER_ANGLE, MAX_SHUTTER_SAMPLES, Shutter};
pub use stepper::HeadlessStepper;
pub use timings::{PassTimings, RenderPassTiming};

#[cfg(test)]
use app::HeadlessApp;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
use capture::{OutputSink, rebind_capture_target, report_run_summary, resize_capture_target};
#[cfg(any(feature = "tooling", feature = "devtools", test))]
pub(super) use chrome::paint_traffic_lights;
#[cfg(test)]
pub(super) use chrome::traffic_light_overlaps;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
use chrome::report_traffic_light_overlaps;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
use frame::{HeadlessFrame, HeadlessLoop};
#[cfg(any(feature = "tooling", feature = "devtools", test))]
pub(crate) use timeline::Timeline;
#[cfg(all(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")), any(feature = "tooling", feature = "devtools", test)))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)), allow(unused_imports))]
pub(crate) use overlay::headless_overlay_standalone;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
pub(crate) use windows::{HostedWindow, OpenedGuard};
#[cfg(any(feature = "tooling", feature = "devtools", test))]
use windows::{WindowPool, await_key_in_pool, fire_in_pool};
#[cfg(any(feature = "tooling", feature = "devtools", test))]
use run_pool::run_headless_pool;

#[cfg(test)]
pub(crate) use crate::render::surface_alpha::straight_alpha;

#[cfg(not(any(feature = "tooling", feature = "devtools", test)))]
#[derive(Clone, Default)]
pub(crate) struct HeadlessWake;

#[cfg(not(any(feature = "tooling", feature = "devtools", test)))]
#[allow(dead_code)]
pub(crate) struct HostedWindow;

#[cfg(all(debug_assertions, feature = "json", not(any(feature = "tooling", feature = "devtools", test))))]
#[allow(dead_code, clippy::too_many_arguments)]
impl HostedWindow {
    pub(crate) fn from_spec<S: 'static>(
        _: crate::WindowSpec<S>,
        _: Option<crate::WindowHandle>,
        _: bool,
        _: &Args,
        _: bool,
        _: bool,
        _: f32,
        _: bool,
        _: HeadlessWake,
    ) -> Result<Self, StartError> {
        Err(StartError::Window(WITHOUT_TOOLING.into()))
    }

    pub(crate) fn from_shared_spec<S: 'static>(
        _: crate::SharedWindowSpec<S>,
        _: std::rc::Rc<crate::runtime::SharedState<S>>,
        _: crate::WindowHandle,
        _: &Args,
        _: bool,
        _: f32,
        _: bool,
        _: HeadlessWake,
    ) -> Self {
        Self
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    pub(crate) fn from_overlay(
        _: crate::overlay::OverlayHost,
        _: &Args,
        _: bool,
        _: bool,
        _: f32,
        _: bool,
        _: HeadlessWake,
    ) -> Result<Self, StartError> {
        Err(StartError::Window(WITHOUT_TOOLING.into()))
    }
}

#[cfg(all(debug_assertions, feature = "json", not(any(feature = "tooling", feature = "devtools", test))))]
#[allow(dead_code)]
pub(crate) fn enter_headless_scope(_scope: RunScope) -> Option<HeadlessScopeGuard> {
    None
}

#[cfg(all(not(target_arch = "wasm32"), debug_assertions, feature = "json", not(any(feature = "tooling", feature = "devtools", test))))]
#[allow(dead_code)]
pub(crate) fn signal_process_headless_ready() {}

#[cfg(all(debug_assertions, feature = "json", not(any(feature = "tooling", feature = "devtools", test))))]
#[allow(dead_code)]
pub(crate) fn try_headless<S: 'static>(_app: crate::app::App<S>, _args: Args) -> Result<(), StartError> {
    Err(StartError::Window(WITHOUT_TOOLING.into()))
}

#[cfg(all(debug_assertions, feature = "json", not(any(feature = "tooling", feature = "devtools", test))))]
#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn headless_window_spec_keyed<S: 'static>(
    _: String,
    _: crate::app::App<S>,
    _: crate::WindowOptions,
    _: Option<crate::WindowHandle>,
    _: bool,
    _: Args,
    _: f32,
) -> Result<(), StartError> {
    Err(StartError::Window(WITHOUT_TOOLING.into()))
}

#[cfg(all(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")), debug_assertions, feature = "json", not(any(feature = "tooling", feature = "devtools", test))))]
#[allow(dead_code)]
pub(crate) fn headless_overlay_standalone(
    _: crate::overlay::OverlayHost,
    _: Args,
    _: f32,
) -> Result<(), StartError> {
    Err(StartError::Window(WITHOUT_TOOLING.into()))
}

#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[derive(Clone, Default)]
pub(crate) struct HeadlessWake(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);

#[cfg(any(feature = "tooling", feature = "devtools", test))]
impl HeadlessWake {
    pub(super) fn waker(&self) -> crate::runtime::Waker {
        let inner = self.0.clone();
        Arc::new(move || {
            let (lock, cvar) = &*inner;
            let Ok(mut notified) = lock.lock() else { return };
            *notified = true;
            drop(notified);
            cvar.notify_one();
        })
    }

    /// Waits up to `dur` for a wake notification, returning `true` when woken by a
    /// notification (including one already pending) and `false` on timeout or a zero wait
    /// with no pending notification.
    pub(super) fn wait_timeout(&self, dur: std::time::Duration) -> bool {
        let (lock, cvar) = &*self.0;
        let Ok(mut notified) = lock.lock() else { return false };
        if *notified {
            *notified = false;
            return true;
        }
        if dur.is_zero() {
            return false;
        }
        let Ok((mut guard, _)) = cvar.wait_timeout(notified, dur) else { return false };
        std::mem::replace(&mut *guard, false)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn wait_indefinitely(&self) {
        let (lock, cvar) = &*self.0;
        let Ok(mut notified) = lock.lock() else { return };
        while !*notified {
            let Ok(guard) = cvar.wait(notified) else { return };
            notified = guard;
        }
        *notified = false;
    }
}

/// Enters headless mode for `scope`, engaging process-level lazy handoff entry
/// (`enter_if_not_yet()` + `ready_signal::run_starts`) strictly before any app factory or
/// headless session runs so user code never touches storage before Linux `'G'`.
#[cfg(all(
    any(not(target_arch = "wasm32"), feature = "tooling"),
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test),
))]
pub(crate) fn enter_headless_scope(scope: RunScope) -> Option<HeadlessScopeGuard> {
    match scope {
        RunScope::Scoped => Some(HeadlessScopeGuard::enter()),
        RunScope::Process => {
            #[cfg(not(test))]
            rune_core::headless::set_headless(true);
            #[cfg(test)]
            rune_core::headless::set_headless_for_thread(Some(true));
            #[cfg(all(not(test), feature = "media"))]
            crate::audio::set_headless_audio(true);
            #[cfg(all(test, feature = "media"))]
            crate::audio::set_headless_audio_for_thread(Some(true));
            #[cfg(not(target_arch = "wasm32"))]
            enter_process_headless_handoff();
            None
        }
    }
}

/// Lazy handoff pipe entry and startup clock anchor for process-level headless runs (both
/// single-window `App::run` and multi-window `run_windows*` / `--desktop` / `--inspect-socket`).
#[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "devtools", test)))]
pub(crate) fn enter_process_headless_handoff() {
    #[cfg(not(test))]
    if !crate::tooling::headless_run::is_scoped() {
        rune_core::handoff::enter_if_not_yet();
        crate::platform::ready_signal::run_starts();
    }
}

/// Signals process-level headless readiness (`'R'` + optional `$RUNE_READY_DIR`, without triggering
/// `image_pages::first_frame`) as soon as Frame 1 / initial headless setup completes.
#[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "devtools", test)))]
pub(crate) fn signal_process_headless_ready() {
    #[cfg(not(test))]
    if !crate::tooling::headless_run::is_scoped() {
        crate::platform::ready_signal::note_ready(
            crate::platform::ready_signal::ReadySource::Headless,
        );
    }
}

#[cfg(any(feature = "tooling", feature = "devtools", test))]
fn wait_for_profiler() -> Instant {
    // RUNE_HEADLESS_WAIT=SECS holds the run before it starts, so a sampling profiler can attach.
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(wait) = rune_core::env::var("RUNE_HEADLESS_WAIT").and_then(|s| s.parse::<f64>().ok()).and_then(|secs| std::time::Duration::try_from_secs_f64(secs).ok()) {
        std::thread::sleep(wait);
    }
    crate::time::now()
}

#[cfg(all(
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")),
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test),
))]
pub(super) fn run_headless_app(
    main: crate::AnyWindowSpec,
    windows: Vec<crate::AnyWindowSpec>,
    accessory: bool,
    multi: bool,
    args: Args,
    scope: RunScope,
) -> Result<Option<&'static HeadlessRun>, StartError> {
    struct DiscardPrewarmOnExit(bool);
    impl Drop for DiscardPrewarmOnExit {
        fn drop(&mut self) {
            if self.0 {
                crate::render::discard_prewarm();
            }
        }
    }
    let headless = enter_headless_scope(scope);
    if !args.first_pixels {
        crate::render::discard_prewarm();
    }
    let result = (|| -> Result<(), StartError> {
        let _discard_unclaimed_prewarm = DiscardPrewarmOnExit(args.first_pixels);
        let _opened = OpenedGuard::new();
        if multi {
            return try_headless_multi(main, windows, args, accessory);
        }
        let scale = args.scale.unwrap_or(2.0);
        let script = try_read_script(&args).map_err(StartError::Headless)?;
        let displays = try_desktop(&args, script.as_ref()).map_err(StartError::Headless)?.displays();
        crate::window::displays::reset();
        crate::window::displays::remember(&displays);
        if args.list_windows {
            if args.scene.is_some() {
                list_windows_with_scene(vec![main], &args, scale)?;
            } else {
                println!("{}", main.key());
            }
            signal_process_headless_ready();
            return Ok(());
        }
        main.headless(args, scale)
    })();
    result?;
    signal_process_headless_ready();
    Ok(headless.as_ref().and_then(HeadlessScopeGuard::report))
}

#[cfg(any(feature = "tooling", feature = "devtools", test))]
fn try_headless_multi(main: crate::AnyWindowSpec, windows: Vec<crate::AnyWindowSpec>, args: Args, accessory: bool) -> Result<(), StartError> {
    let script = try_read_script(&args).map_err(StartError::Headless)?;
    let displays = try_desktop(&args, script.as_ref()).map_err(StartError::Headless)?.displays();
    crate::window::displays::reset();
    crate::window::displays::remember(&displays);
    headless_window(std::iter::once(main).chain(windows).collect(), &displays, args, crate::RunOptions { accessory }, crate::CpuFirst::Auto)
}

pub fn headless<S: 'static>(app: crate::app::App<S>, args: Args) {
    #[cfg(test)]
    if let Err(error) = try_headless(app, args) {
        panic!("{}", error.message());
    }
    #[cfg(all(not(test), any(feature = "tooling", feature = "devtools")))]
    finish_start(try_headless(app, args));
    #[cfg(not(any(feature = "tooling", feature = "devtools", test)))]
    {
        let _ = (app, args);
        finish_start(Err(StartError::Window(WITHOUT_TOOLING.into())));
    }
}

/// `headless`, returning the error when argument/script/scene parsing or GPU/renderer setup fails,
/// when a window whose own arguments aren't headless can't open, or when `--html` fails to write.
#[cfg(any(feature = "tooling", feature = "devtools", test))]
pub(crate) fn try_headless<S: 'static>(mut app: crate::app::App<S>, args: Args) -> Result<(), StartError> {
    struct DiscardPrewarmOnExit(bool);
    impl Drop for DiscardPrewarmOnExit {
        fn drop(&mut self) {
            if self.0 {
                crate::render::discard_prewarm();
            }
        }
    }
    if !args.first_pixels {
        crate::render::discard_prewarm();
    }
    let _discard_unclaimed_prewarm = DiscardPrewarmOnExit(args.first_pixels);
    let _opened = OpenedGuard::new();
    let primary_key = app.primary_window_key().to_owned();
    if app.windows.is_empty() && !app.has_pending_headless_overlays() && args.desktop.is_none() {
        let scale = args.scale.unwrap_or(2.0);
        let script = try_read_script(&args).map_err(StartError::Headless)?;
        let displays = try_desktop(&args, script.as_ref()).map_err(StartError::Headless)?.displays();
        crate::window::displays::reset();
        crate::window::displays::remember(&displays);
        if args.list_windows {
            if args.scene.is_some() {
                let main = crate::WindowSpec::from_app(primary_key, app).into();
                list_windows_with_scene(vec![main], &args, scale)?;
            } else {
                println!("{primary_key}");
            }
            #[cfg(not(target_arch = "wasm32"))]
            signal_process_headless_ready();
            return Ok(());
        }
        let options = app.window_options.clone();
        return headless_window_spec_keyed(primary_key, app, options, None, false, args, scale);
    }
    let windows = std::mem::take(&mut app.windows);
    let accessory = app.accessory;
    let main = crate::WindowSpec::from_app(primary_key, app).into();
    try_headless_multi(main, windows, args, accessory)
}

#[cfg(any(feature = "tooling", feature = "devtools", test))]
pub(crate) fn headless_window_spec_keyed<S: 'static>(
    key: String,
    mut app: crate::app::App<S>,
    options: crate::WindowOptions,
    handle: Option<crate::WindowHandle>,
    secondary: bool,
    args: Args,
    scale: f32,
) -> Result<(), StartError> {
    let _opened = OpenedGuard::new();
    let target_is_self = args.window.as_deref().is_none_or(|k| k == key);
    if target_is_self {
        if let Some((w, h)) = options.physical_size {
            app.spec.size = (w as f32 / scale, h as f32 / scale);
        }
        if args.html.is_some() {
            crate::tooling::html::export(app, &key, &args)?;
            #[cfg(not(target_arch = "wasm32"))]
            signal_process_headless_ready();
            return Ok(());
        }
        if super::discovery::list(&mut app, &args).map_err(StartError::Headless)? {
            #[cfg(not(target_arch = "wasm32"))]
            signal_process_headless_ready();
            return Ok(());
        }
        if args.plan.is_some() {
            plan::run(key, app, options, handle, secondary, args, scale)?;
            #[cfg(not(target_arch = "wasm32"))]
            signal_process_headless_ready();
            return Ok(());
        }
        #[cfg(feature = "hot")]
        if args.snap_on_patch.is_some() {
            crate::hot::snap_window(app, args).map_err(StartError::Headless)?;
            #[cfg(not(target_arch = "wasm32"))]
            signal_process_headless_ready();
            return Ok(());
        }
    } else if args.html.is_some() || args.list_scenes || args.list_stories.is_some() || args.plan.is_some() {
        return Err(StartError::Headless(format!("no window {:?}; use --list-windows", args.window.as_deref().unwrap_or(""))));
    }
    let initial_size = args.size.unwrap_or(app.spec.size);
    run_headless_pool(args, scale, initial_size, move |args, scale, dark, wake| {
        Ok(vec![HostedWindow::from_app(key, app, options, handle, secondary, args, target_is_self, true, scale, dark, wake)?])
    })
}

/// Runs a headless session with one or more initial windows when `--window KEY` is waiting for
/// a window opened dynamically via `rune::open_window`.
#[cfg(any(feature = "tooling", feature = "devtools", test))]
pub(crate) fn run_headless_windows(windows: Vec<crate::AnyWindowSpec>, args: Args, scale: f32) -> Result<(), StartError> {
    let _opened = OpenedGuard::new();
    if args.html.is_some() || args.list_scenes || args.list_stories.is_some() || args.plan.is_some() {
        return Err(StartError::Headless(format!("no window {:?}; use --list-windows", args.window.as_deref().unwrap_or(""))));
    }
    let initial_size = args.size.unwrap_or((800.0, 600.0));
    run_headless_pool(args, scale, initial_size, move |args, scale, dark, wake| {
        windows
            .into_iter()
            .enumerate()
            .map(|(i, w)| w.into_headless(args, false, i == 0, scale, dark, wake.clone()))
            .collect()
    })
}

/// Runs a headless session hosting all initial windows together when one or more windows share
/// app state `S`, selecting `selected_index` as the capture target.
#[cfg(any(feature = "tooling", feature = "devtools", test))]
pub(crate) fn run_headless_windows_selected(
    windows: Vec<crate::AnyWindowSpec>,
    selected_index: usize,
    args: Args,
    scale: f32,
) -> Result<(), StartError> {
    let _opened = OpenedGuard::new();
    let initial_size = args.size.unwrap_or((800.0, 600.0));
    let scene_index = if windows.get(selected_index).is_some_and(crate::AnyWindowSpec::is_shared) {
        0
    } else {
        selected_index
    };
    run_headless_pool(args, scale, initial_size, move |args, scale, dark, wake| {
        windows
            .into_iter()
            .enumerate()
            .map(|(i, w)| {
                w.into_headless(args, i == selected_index, i == scene_index, scale, dark, wake.clone())
            })
            .collect()
    })
}

/// Lists static window keys plus any windows opened by `--scene` on window 0.
#[cfg(any(feature = "tooling", feature = "devtools", test))]
pub(crate) fn list_windows_with_scene(windows: Vec<crate::AnyWindowSpec>, args: &Args, scale: f32) -> Result<(), StartError> {
    let _opened = OpenedGuard::new();
    let source = try_read_script(args).map_err(StartError::Headless)?;
    let desktop = try_desktop(args, source.as_ref()).map_err(StartError::Headless)?;
    let dark = args.theme.as_deref() != Some("light");
    let wake = HeadlessWake::default();
    let hosted: Vec<HostedWindow> = windows
        .into_iter()
        .enumerate()
        .map(|(i, w)| w.into_headless(args, false, i == 0, scale, dark, wake.clone()))
        .collect::<Result<_, _>>()?;
    let pool = WindowPool::new(hosted, args, &desktop, scale, dark, wake)?;
    for w in &pool.windows {
        println!("{}", w.key);
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn headless_configured<S: 'static>(app: crate::app::App<S>, args: Args, transparent: bool) {
    let primary_key = app.primary_window_key().to_owned();
    let options = crate::WindowOptions { transparent, ..app.window_options.clone() };
    let scale = args.scale.unwrap_or(2.0);
    if let Err(error) = headless_window_spec_keyed(primary_key, app, options, None, false, args, scale) {
        panic!("{}", error.message());
    }
}

#[cfg(any(feature = "tooling", feature = "devtools", test))]
fn publish_run(args: &Args, script: &[Ev], timeline: &Timeline, scale: f32, size: (f32, f32)) {
    crate::tooling::headless_run::publish(crate::tooling::headless_run::HeadlessRun {
        script: args.script.clone(),
        events: script.iter().map(Ev::public).collect(),
        scale,
        fps: timeline.fps,
        size,
        start: timeline.start_frame as f64 * timeline.dt,
        frames: timeline.frames,
        end: timeline.last_frame as f64 * timeline.dt,
        desktop: None,
        windows: Default::default(),
    });
}

#[cfg(any(feature = "tooling", feature = "devtools", test))]
fn dims_px(size: (f32, f32), scale: f32) -> (u32, u32) {
    (((size.0 * scale).round() as u32).max(1), ((size.1 * scale).round() as u32).max(1))
}

/// A frame whose pixels are being read back, and where they go.
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Shot {
    pub k: usize,
    pub dump: bool,
    pub video: bool,
    pub sink: bool,
    pub snap: bool,
}

/// Maximum sleep interval between element checks while a keyed script event waits (`wait_s`).
#[cfg(any(feature = "tooling", feature = "devtools", test))]
const AWAIT_KEY_POLL_STEP: std::time::Duration = std::time::Duration::from_millis(20);

/// Waits up to `wait_s` wall seconds for an element with `key` to exist, pumping zero-dt frames
/// with the clock stopped so queued updates and `poll` land deterministically. Checks `find`
/// rather than `find_shown` so an element that exists but is clipped or scrolled out of view
/// still reports its own visibility error in `script_point`. Returns `Ok(true)` if it waited,
/// `Ok(false)` if the element was already present.
#[cfg(test)]
fn await_key(
    app: &mut dyn HeadlessApp,
    wake: &HeadlessWake,
    mut pump: impl FnMut(&mut dyn HeadlessApp),
    key: &str,
    wait_s: f64,
) -> Result<bool, String> {
    if app.rt().find(key).is_some() {
        return Ok(false);
    }
    let deadline = script::wait_until(crate::time::now(), wait_s)?;
    loop {
        pump(app);
        if app.rt().find(key).is_some() {
            return Ok(true);
        }
        let remaining = deadline.saturating_duration_since(crate::time::now());
        if remaining.is_zero() {
            return Err(format!("no element with key {key:?} after {wait_s} s"));
        }
        wake.wait_timeout(remaining.min(AWAIT_KEY_POLL_STEP));
    }
}

/// Waits until `deadline` on the wall clock for a `--realtime` frame tick, waking early on
/// `wake` notifications to run `on_wake` (draining queued updates and requests) before waiting
/// out whatever time remains until `deadline`.
#[cfg(all(test, not(target_arch = "wasm32")))]
fn wait_realtime_tick(
    wake: &HeadlessWake,
    deadline: Instant,
    mut on_wake: impl FnMut(),
) {
    loop {
        let remaining = deadline.saturating_duration_since(crate::time::now());
        if remaining.is_zero() {
            break;
        }
        if wake.wait_timeout(remaining) {
            on_wake();
        }
    }
}

#[cfg(test)]
#[path = "headless/await_key_tests.rs"]
mod await_key_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "headless/realtime_tests.rs"]
mod realtime_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "headless/open_window_tests.rs"]
mod open_window_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "headless/shared_window_tests.rs"]
mod shared_window_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "headless/shared_window_local_tests.rs"]
mod shared_window_local_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "headless/scene_window_tests.rs"]
mod scene_window_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "headless/gpu_sink_tests.rs"]
mod gpu_sink_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "headless/hdr_encode_tests.rs"]
mod hdr_encode_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "headless/overlay_tests.rs"]
mod overlay_tests;
#[cfg(test)] #[path = "headless/stepper_tests.rs"] mod stepper_tests;
