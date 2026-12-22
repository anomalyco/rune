//! Offscreen deterministic frame loop, timeline resolution and `--chrome` traffic-light checks.

#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::time::Instant;

use super::*;

/// Bound on extra zero-dt layout-callback passes `--settle` runs at the capture frame.
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[doc(hidden)] pub use crate::app::headless_stepper::SETTLE_PASSES;

#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[path = "headless/app.rs"]
#[doc(hidden)] pub mod app;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[path = "headless/capture.rs"]
#[doc(hidden)] pub mod capture;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[path = "headless/clip.rs"]
#[doc(hidden)] pub mod clip;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[path = "headless/chrome.rs"]
#[doc(hidden)] pub mod chrome;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[path = "headless/frame.rs"]
#[doc(hidden)] pub mod frame;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[path = "headless/gpu_sink.rs"]
#[doc(hidden)] pub mod gpu_sink;
#[cfg(any(feature = "tooling", feature = "hot", feature = "devtools", all(not(target_arch = "wasm32"), debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[path = "headless/hdr_encode.rs"]
#[doc(hidden)] pub mod hdr_encode;
#[cfg(all(not(target_arch = "wasm32"), any(feature = "devtools", test, feature = "test-hooks")))]
#[path = "headless/inspect.rs"]
#[doc(hidden)] pub mod inspect;
#[cfg(all(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")), any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")))]
#[path = "headless/overlay.rs"]
#[doc(hidden)] pub mod overlay;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[path = "headless/plan.rs"]
#[doc(hidden)] pub mod plan;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[path = "headless/run_pool.rs"]
#[doc(hidden)] pub mod run_pool;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[path = "headless/shared.rs"]
#[doc(hidden)] pub mod shared;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[path = "headless/shutter.rs"]
#[doc(hidden)] pub mod shutter;
#[cfg(not(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks")))]
#[doc(hidden)] pub mod shutter {
    pub use crate::app::args::{DEFAULT_SHUTTER_ANGLE, MAX_SHUTTER_SAMPLES, Shutter};
}
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[path = "headless/timeline.rs"]
#[doc(hidden)] pub mod timeline;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[path = "headless/windows.rs"]
#[doc(hidden)] pub mod windows;

use crate::app::headless_stepper::{rgba, stepper, timings};

pub use rgba::{HeadlessPixelFormat, HeadlessStepperConfig, LinearRgbaFrame, RgbaFrame};
pub use shutter::{DEFAULT_SHUTTER_ANGLE, MAX_SHUTTER_SAMPLES, Shutter};
pub use stepper::HeadlessStepper;
pub use timings::{PassTimings, RenderPassTiming};

#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use app::HeadlessApp;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[allow(unused_imports)] use capture::{OutputSink, rebind_capture_target, report_run_summary, resize_capture_target};
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[doc(hidden)] pub use chrome::paint_traffic_lights;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use chrome::traffic_light_overlaps;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[allow(unused_imports)] use chrome::report_traffic_light_overlaps;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[allow(unused_imports)] use frame::{HeadlessFrame, HeadlessLoop};
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[doc(hidden)] pub use timeline::Timeline;
#[cfg(all(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")), any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(unused_imports))]
#[doc(hidden)] pub use overlay::headless_overlay_standalone;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[doc(hidden)] pub use windows::{AnyWindowSpecHeadlessExt, HostedWindow, OpenedGuard};
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[allow(unused_imports)] use windows::{WindowPool, await_key_in_pool, fire_in_pool};
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[allow(unused_imports)] use run_pool::run_headless_pool;

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use crate::render::surface_alpha::straight_alpha;

#[doc(hidden)] pub use crate::app::headless_stepper::HeadlessWake;

// Keeps lean-build `crate::tooling::headless::*`, `HeadlessWake`, and `crate::desktop` stub
// items marked used without touching `lib.rs`.
#[cfg(not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")))]
const _: (crate::tooling::HeadlessWake, Option<&'static dyn crate::desktop::Member>) =
    (crate::tooling::HeadlessWake, None);

#[cfg(not(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks")))]
#[allow(dead_code)]
#[doc(hidden)] pub struct HostedWindow;

// Keeps `virtual_desktop::frames` compiling in `rune-devtools --tests` on `wasm32-unknown-unknown`,
// where `rune-host` omits `test-hooks` and the GPU-sink/shutter `headless` modules stay gated off.
#[cfg(all(test, target_arch = "wasm32", target_os = "unknown", not(any(feature = "tooling", feature = "hot", feature = "test-hooks"))))]
#[allow(dead_code)]
#[doc(hidden)] pub struct OpenedGuard;
#[cfg(all(test, target_arch = "wasm32", target_os = "unknown", not(any(feature = "tooling", feature = "hot", feature = "test-hooks"))))]
#[allow(dead_code)]
impl OpenedGuard {
    #[doc(hidden)] pub fn new() -> Self { let _ = crate::windows::take_opened(); Self }
}
#[cfg(all(test, target_arch = "wasm32", target_os = "unknown", not(any(feature = "tooling", feature = "hot", feature = "test-hooks"))))]
impl Drop for OpenedGuard {
    fn drop(&mut self) { let _ = crate::windows::take_opened(); }
}

#[cfg(all(not(target_arch = "wasm32"), debug_assertions, feature = "json", not(any(feature = "tooling", feature = "hot", feature = "devtools", test, feature = "test-hooks"))))]
#[allow(dead_code, clippy::too_many_arguments)]
impl HostedWindow {
    #[doc(hidden)] pub fn from_spec<S: 'static>(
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

    #[doc(hidden)] pub fn from_shared_spec<S: 'static>(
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
    #[doc(hidden)] pub fn from_overlay(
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

#[cfg(all(not(target_arch = "wasm32"), debug_assertions, feature = "json", not(any(feature = "tooling", feature = "hot", feature = "devtools", test, feature = "test-hooks"))))]
#[allow(dead_code)]
#[doc(hidden)] pub fn enter_headless_scope(_scope: RunScope) -> Option<HeadlessScopeGuard> {
    None
}

#[cfg(all(not(target_arch = "wasm32"), debug_assertions, feature = "json", not(any(feature = "tooling", feature = "hot", feature = "devtools", test, feature = "test-hooks"))))]
#[allow(dead_code)]
#[doc(hidden)] pub fn signal_process_headless_ready() {}

#[cfg(all(not(target_arch = "wasm32"), debug_assertions, feature = "json", not(any(feature = "tooling", feature = "hot", feature = "devtools", test, feature = "test-hooks"))))]
#[allow(dead_code)]
#[doc(hidden)] pub fn try_headless<S: 'static>(_app: crate::app::App<S>, _args: Args) -> Result<(), StartError> {
    Err(StartError::Window(WITHOUT_TOOLING.into()))
}

#[cfg(all(not(target_arch = "wasm32"), debug_assertions, feature = "json", not(any(feature = "tooling", feature = "hot", feature = "devtools", test, feature = "test-hooks"))))]
#[allow(dead_code, clippy::too_many_arguments)]
#[doc(hidden)] pub fn headless_window_spec_keyed<S: 'static>(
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

#[cfg(all(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")), debug_assertions, feature = "json", not(any(feature = "tooling", feature = "hot", feature = "devtools", test, feature = "test-hooks"))))]
#[allow(dead_code)]
#[doc(hidden)] pub fn headless_overlay_standalone(
    _: crate::overlay::OverlayHost,
    _: Args,
    _: f32,
) -> Result<(), StartError> {
    Err(StartError::Window(WITHOUT_TOOLING.into()))
}

#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
impl crate::app::headless_stepper::HdrEncoder for hdr_encode::HdrEncodePass {
    fn encode(
        &self,
        device: &rune_gpu::Device,
        encoder: &mut rune_gpu::CommandEncoder,
        source_view: &rune_gpu::TextureView,
        target_view: &rune_gpu::TextureView,
    ) {
        hdr_encode::HdrEncodePass::encode(self, device, encoder, source_view, target_view);
    }
}

#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn make_hdr_encoder(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    format: rune_gpu::TextureFormat,
    encode: CaptureEncode,
) -> Box<dyn crate::app::headless_stepper::HdrEncoder> {
    Box::new(hdr_encode::HdrEncodePass::new(device, queue, format, encode))
}

/// Enters headless mode for `scope`, engaging process-level lazy handoff entry
/// (`enter_if_not_yet()` + `ready_signal::run_starts`) strictly before any app factory or
/// headless session runs so user code never touches storage before Linux `'G'`.
#[cfg(all(
    any(not(target_arch = "wasm32"), feature = "tooling"),
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"),
))]
#[doc(hidden)] pub fn enter_headless_scope(scope: RunScope) -> Option<HeadlessScopeGuard> {
    match scope {
        RunScope::Scoped => Some(HeadlessScopeGuard::enter()),
        // Cargo examples inherit the package's test-hooks dev-dependency.
        // Give them a report slot for the run. An explicit test turn already
        // owns one and can inspect it after the run returns.
        #[cfg(any(test, feature = "test-hooks"))]
        RunScope::Process if !headless_run::TEST_TURN_HELD.with(std::cell::Cell::get) => {
            Some(HeadlessScopeGuard::enter())
        }
        RunScope::Process => {
            #[cfg(not(any(test, feature = "test-hooks")))]
            rune_core::headless::set_headless(true);
            #[cfg(any(test, feature = "test-hooks"))]
            rune_core::headless::set_headless_for_thread(Some(true));
            #[cfg(all(not(any(test, feature = "test-hooks")), feature = "media"))]
            crate::audio::set_headless_audio(true);
            #[cfg(all(any(test, feature = "test-hooks"), feature = "media"))]
            crate::audio::set_headless_audio_for_thread(Some(true));
            #[cfg(not(target_arch = "wasm32"))]
            enter_process_headless_handoff();
            None
        }
    }
}

/// Lazy handoff pipe entry and startup clock anchor for process-level headless runs (both
/// single-window `App::run` and multi-window `run_windows*` / `--desktop` / `--inspect-socket`).
#[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")))]
#[doc(hidden)] pub fn enter_process_headless_handoff() {
    #[cfg(not(any(test, feature = "test-hooks")))]
    if !crate::tooling::headless_run::is_scoped() {
        rune_core::handoff::enter_if_not_yet();
        crate::platform::ready_signal::run_starts();
    }
}

/// Signals process-level headless readiness (`'R'` + optional `$RUNE_READY_DIR`, without triggering
/// `image_pages::first_frame`) as soon as Frame 1 / initial headless setup completes.
#[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")))]
#[doc(hidden)] pub fn signal_process_headless_ready() {
    #[cfg(not(any(test, feature = "test-hooks")))]
    if !crate::tooling::headless_run::is_scoped() {
        crate::platform::ready_signal::note_ready(
            crate::platform::ready_signal::ReadySource::Headless,
        );
    }
}

#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[doc(hidden)] pub fn wait_for_profiler() -> Instant {
    // RUNE_HEADLESS_WAIT=SECS holds the run before it starts, so a sampling profiler can attach.
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(wait) = rune_core::env::var("RUNE_HEADLESS_WAIT").and_then(|s| s.parse::<f64>().ok()).and_then(|secs| std::time::Duration::try_from_secs_f64(secs).ok()) {
        std::thread::sleep(wait);
    }
    crate::time::now()
}

/// Drops any unclaimed startup GPU prewarm when a headless entry point exits (normal return,
/// early `--list-*`/`--html`/`--plan` exit, `Err`, or unwind). Cheap no-op when a prewarmed GPU
/// was already claimed, discarded, or built under `test`/`test-hooks`.
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[must_use = "hold the guard for the duration of the headless run"]
#[doc(hidden)] pub struct DiscardPrewarmOnExit;

#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
impl Drop for DiscardPrewarmOnExit {
    fn drop(&mut self) {
        crate::render::discard_prewarm();
    }
}

#[cfg(all(
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")),
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"),
))]
#[doc(hidden)] pub fn run_headless_app(
    main: crate::AnyWindowSpec,
    windows: Vec<crate::AnyWindowSpec>,
    accessory: bool,
    multi: bool,
    args: Args,
    scope: RunScope,
) -> Result<Option<&'static HeadlessRun>, StartError> {
    let _discard_prewarm = DiscardPrewarmOnExit;
    let headless = enter_headless_scope(scope);
    let result = (|| -> Result<(), StartError> {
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

#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[doc(hidden)] pub fn try_headless_multi(main: crate::AnyWindowSpec, windows: Vec<crate::AnyWindowSpec>, args: Args, accessory: bool) -> Result<(), StartError> {
    let script = try_read_script(&args).map_err(StartError::Headless)?;
    let displays = try_desktop(&args, script.as_ref()).map_err(StartError::Headless)?.displays();
    crate::window::displays::reset();
    crate::window::displays::remember(&displays);
    headless_window(std::iter::once(main).chain(windows).collect(), &displays, args, crate::RunOptions { accessory }, crate::CpuFirst::Auto)
}

pub fn headless<S: 'static>(app: crate::app::App<S>, args: Args) {
    #[cfg(any(feature = "test-hooks", all(test, any(feature = "tooling", feature = "hot", not(all(target_arch = "wasm32", target_os = "unknown"))))))]
    if let Err(error) = try_headless(app, args) {
        panic!("{}", error.message());
    }
    #[cfg(all(not(any(test, feature = "test-hooks")), any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")))))]
    finish_start(try_headless(app, args));
    #[cfg(not(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks")))]
    {
        let _ = (app, args);
        finish_start(Err(StartError::Window(crate::app::WITHOUT_TOOLING.into())));
    }
}

/// `headless`, returning the error when argument/script/scene parsing or GPU/renderer setup fails,
/// when a window whose own arguments aren't headless can't open, or when `--html` fails to write.
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[doc(hidden)] pub fn try_headless<S: 'static>(mut app: crate::app::App<S>, args: Args) -> Result<(), StartError> {
    let _discard_prewarm = DiscardPrewarmOnExit;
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

#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[doc(hidden)] pub fn headless_window_spec_keyed<S: 'static>(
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

#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
fn build_hosted_windows(
    windows: Vec<crate::AnyWindowSpec>,
    args: &Args,
    scale: f32,
    dark: bool,
    wake: &HeadlessWake,
    selected: impl Fn(usize) -> bool,
    scene: impl Fn(usize) -> bool,
) -> Result<Vec<HostedWindow>, StartError> {
    let mut hosted = Vec::with_capacity(windows.len());
    for (i, w) in windows.into_iter().enumerate() {
        match w.into_headless(args, selected(i), scene(i), scale, dark, wake.clone()) {
            Ok(win) => hosted.push(win),
            Err(err) => {
                windows::quit::shutdown_hosted_windows(hosted, args, scale, dark, wake.clone());
                return Err(err);
            }
        }
    }
    Ok(hosted)
}

/// Runs a headless session with one or more initial windows when `--window KEY` is waiting for
/// a window opened dynamically via `rune::open_window`.
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[doc(hidden)] pub fn run_headless_windows(windows: Vec<crate::AnyWindowSpec>, args: Args, scale: f32) -> Result<(), StartError> {
    let _opened = OpenedGuard::new();
    if args.html.is_some() || args.list_scenes || args.list_stories.is_some() || args.plan.is_some() {
        return Err(StartError::Headless(format!("no window {:?}; use --list-windows", args.window.as_deref().unwrap_or(""))));
    }
    let initial_size = args.size.unwrap_or((800.0, 600.0));
    run_headless_pool(args, scale, initial_size, move |args, scale, dark, wake| {
        build_hosted_windows(windows, args, scale, dark, &wake, |_| false, |i| i == 0)
    })
}

/// Runs a headless session hosting all initial windows together when one or more windows share
/// app state `S`, selecting `selected_index` as the capture target.
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[doc(hidden)] pub fn run_headless_windows_selected(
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
        build_hosted_windows(windows, args, scale, dark, &wake, |i| i == selected_index, |i| i == scene_index)
    })
}

/// Lists static window keys plus any windows opened by `--scene` on window 0.
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[doc(hidden)] pub fn list_windows_with_scene(windows: Vec<crate::AnyWindowSpec>, args: &Args, scale: f32) -> Result<(), StartError> {
    let _opened = OpenedGuard::new();
    let source = try_read_script(args).map_err(StartError::Headless)?;
    let desktop = try_desktop(args, source.as_ref()).map_err(StartError::Headless)?;
    let dark = args.theme.as_deref() != Some("light");
    let wake = HeadlessWake::default();
    let hosted = build_hosted_windows(windows, args, scale, dark, &wake, |_| false, |i| i == 0)?;
    let mut pool = WindowPool::new(hosted, args, &desktop, scale, dark, wake)?;
    for w in &pool.windows {
        println!("{}", w.key);
    }
    pool.shutdown_for_exit(args, &desktop, 0.0);
    Ok(())
}

#[cfg(any(feature = "test-hooks", all(test, any(feature = "tooling", feature = "hot", not(all(target_arch = "wasm32", target_os = "unknown"))))))]
#[doc(hidden)] pub fn headless_configured<S: 'static>(app: crate::app::App<S>, args: Args, transparent: bool) {
    let primary_key = app.primary_window_key().to_owned();
    let options = { let mut __o: crate::WindowOptions = app.window_options.clone(); __o.transparent = transparent; __o };
    let scale = args.scale.unwrap_or(2.0);
    if let Err(error) = headless_window_spec_keyed(primary_key, app, options, None, false, args, scale) {
        panic!("{}", error.message());
    }
}

#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[doc(hidden)] pub fn publish_run(args: &Args, script: &[Ev], timeline: &Timeline, scale: f32, size: (f32, f32)) {
    crate::tooling::headless_run::publish(crate::tooling::headless_run::HeadlessRun::from_parts(
        args.script.clone(),
        script.iter().map(Ev::public).collect(),
        scale,
        timeline.fps,
        size,
        timeline.start_frame as f64 * timeline.dt,
        timeline.frames,
        timeline.last_frame as f64 * timeline.dt,
        None,
        Default::default(),
    ));
}

#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[doc(hidden)] pub fn dims_px(size: (f32, f32), scale: f32) -> (u32, u32) {
    (((size.0 * scale).round() as u32).max(1), ((size.1 * scale).round() as u32).max(1))
}

/// A frame whose pixels are being read back, and where they go.
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Shot {
    pub k: usize,
    pub dump: bool,
    pub video: bool,
    pub sink: bool,
    pub snap: bool,
}

/// Maximum sleep interval between element checks while a keyed script event waits (`wait_s`).
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[doc(hidden)] pub const AWAIT_KEY_POLL_STEP: std::time::Duration = std::time::Duration::from_millis(20);

/// Waits up to `wait_s` wall seconds for an element with `key` to exist, pumping zero-dt frames
/// with the clock stopped so queued updates and `poll` land deterministically. Checks `find`
/// rather than `find_shown` so an element that exists but is clipped or scrolled out of view
/// still reports its own visibility error in `script_point`. Returns `Ok(true)` if it waited,
/// `Ok(false)` if the element was already present.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn await_key(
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
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub fn wait_realtime_tick(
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
