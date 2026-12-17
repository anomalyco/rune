//! Agent tooling: headless deterministic rendering, synthetic input scripts, element-tree dumps,
//! motion-lint traces and frame strips. Same renderer as the window, fixed virtual clock.

#[cfg(any(
    not(all(target_arch = "wasm32", not(feature = "tooling"))),
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test,
))]
use std::path::PathBuf;

#[cfg(any(feature = "json", target_arch = "wasm32", test))]
use serde_json::Value;

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
use crate::edit::KeyEvent;
#[cfg(test)]
use crate::el::El;
#[cfg(all(test, not(all(target_arch = "wasm32", not(feature = "tooling")))))]
use crate::el::Tx;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
use crate::runtime::Env;
#[cfg(test)]
use crate::runtime::{Cx, Runtime};

pub use crate::app::headless_run::headless_run;
pub use crate::app::{
    HeadlessRun, PointerAction, ScriptEvent, ScriptPoint, TimedEvent, WindowFrame,
};

pub use crate::app::{
    AppSpec, CaptureEncode, CapturedFrame, CapturedGpuFrame, Chrome, FnFrameSink, FrameSink,
    GpuFrameRequest, GpuFrameSink, RELAUNCH_DROPS, capture_color_info, extra_args, frame_sink_fn,
    initial_state, is_headless, run, run_windows, run_windows_with, run_windows_with_args,
    run_windows_with_cpu_first, run_with, set_app_id, set_extra_args, try_run_windows_with,
    try_run_windows_with_args, try_run_windows_with_args_report, try_run_windows_with_cpu_first,
    try_run_windows_with_report, without_relaunch_drops,
};
// Compatibility re-exports kept for callers outside crate::app during crate extraction.
#[allow(unused_imports)]
pub(crate) use crate::app::{
    ExtraArgsGuard, RunScope, StartError, app_id, apply_scene, die, finish_start,
    finish_try_start_report, resolve_scene, runtime_for_configured, set_process_extra_args,
    started, try_apply_scene, with_scene,
};
#[cfg(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)))]
#[allow(unused_imports)]
pub(crate) use crate::app::WITHOUT_TOOLING;
#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use crate::app::{finish_try_start, runtime_for, with_process_exit_allowed};

#[cfg(any(feature = "json", target_arch = "wasm32", test))]
type TreeHook = std::sync::Arc<dyn Fn(&mut Value) + Send + Sync>;

#[cfg(all(not(test), any(feature = "json", target_arch = "wasm32")))]
static TREE_HOOK: std::sync::RwLock<Option<TreeHook>> = std::sync::RwLock::new(None);
#[cfg(test)]
thread_local! { static TREE_HOOK: std::cell::RefCell<Option<TreeHook>> = const { std::cell::RefCell::new(None) }; }

/// Scopes headless runtime, audio, `headless_run()`, timing gate, and virtual display state to
/// the current thread, restoring every slot on drop (including during unwind).
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test))), allow(dead_code))]
#[must_use = "hold the guard for the duration of the scoped headless run"]
pub(crate) struct HeadlessScopeGuard {
    _runtime: crate::credentials::HeadlessRuntimeGuard,
    run: headless_run::ScopedRunGuard,
    _gate: interaction::gate::HeadlessGateGuard,
    _displays: crate::window::displays::DisplaysGuard,
}

#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test))), allow(dead_code))]
impl HeadlessScopeGuard {
    pub(crate) fn enter() -> Self {
        Self {
            _runtime: crate::credentials::HeadlessRuntimeGuard::enter(),
            run: headless_run::ScopedRunGuard::enter(),
            _gate: interaction::gate::HeadlessGateGuard::enter(),
            _displays: crate::window::displays::DisplaysGuard::enter(),
        }
    }

    pub(crate) fn report(&self) -> Option<&'static HeadlessRun> {
        self.run.report()
    }
}

#[cfg(all(debug_assertions, feature = "json", not(any(feature = "tooling", feature = "devtools", test))))]
#[allow(dead_code)]
pub(crate) struct HeadlessScopeGuard;
#[cfg(all(debug_assertions, feature = "json", not(any(feature = "tooling", feature = "devtools", test))))]
#[allow(dead_code)]
impl HeadlessScopeGuard { pub(crate) fn report(&self) -> Option<&'static HeadlessRun> { None } }

/// Registers a hook that runs on each element tree JSON (`--tree`, `--tree-at`, `--desktop --tree`)
/// right before it is written, so a host can attach its own state (such as app-managed focus) to
/// the dump. Calling this again replaces the previous hook.
#[cfg(any(feature = "json", target_arch = "wasm32", test))]
pub fn set_tree_hook(f: impl Fn(&mut Value) + Send + Sync + 'static) { set_tree_hook_inner(std::sync::Arc::new(f)); }
#[cfg(any(feature = "json", target_arch = "wasm32", test))]
#[inline(never)]
fn set_tree_hook_inner(hook: TreeHook) {
    #[cfg(test)] { TREE_HOOK.with(|slot| *slot.borrow_mut() = Some(hook)); }
    #[cfg(not(test))] { *TREE_HOOK.write().unwrap_or_else(|e| e.into_inner()) = Some(hook); }
}

#[cfg(test)]
pub(crate) fn clear_tree_hook() { TREE_HOOK.with(|slot| *slot.borrow_mut() = None); }

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
pub(crate) fn apply_tree_hook(tree: &mut Value) {
    #[cfg(test)] let hook = TREE_HOOK.with(|slot| slot.borrow().clone());
    #[cfg(not(test))] let hook = TREE_HOOK.read().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(hook) = hook { hook(tree); }
}

/// Output path for `--tree-at` entry `index`: `<stem>.<index>.json` when `base` ends with
/// `.json`, otherwise `<base>.<index>.json`.
#[cfg(any(feature = "tooling", feature = "devtools", test))]
pub(crate) fn tree_at_path(base: &std::path::Path, index: usize) -> PathBuf {
    if base.extension().is_some_and(|ext| ext == "json") {
        base.with_extension(format!("{index}.json"))
    } else {
        let mut s = base.as_os_str().to_os_string();
        s.push(format!(".{index}.json"));
        PathBuf::from(s)
    }
}

#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)), allow(dead_code))]
pub(crate) fn try_write_tree_file(path: &std::path::Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() && !parent.as_os_str().is_empty() {
        std::fs::create_dir_all(parent).ok();
    }
    std::fs::write(path, text).map_err(|e| path_error(path, &e))
}

/// `"{path}: {err}"` for a failed file operation, outlined so callers' success paths stay small.
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
#[cold] #[inline(never)]
pub(crate) fn path_error(path: &std::path::Path, err: &dyn std::fmt::Display) -> String {
    format!("{}: {err}", path.display())
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[cfg_attr(not(any(feature = "tooling", feature = "devtools", test)), allow(unused_imports))]
use {crate::edit::{Key, Mods}, crate::render::write_png, crate::runtime::RuntimeCore, serde_json::json};

#[path = "tooling/args.rs"] mod args;
#[cfg(any(feature = "tooling", feature = "devtools", test))] #[path = "tooling/crop.rs"] mod crop;
#[cfg(any(feature = "tooling", feature = "devtools", test))] mod discovery;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))] #[path = "tooling/eased_input.rs"] mod eased_input;
#[cfg(any(feature = "tooling", feature = "devtools", test))] pub(crate) use eased_input::step_resize;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))] #[path = "tooling/events.rs"] mod events;
#[path = "tooling/flags.rs"] mod flags;
#[path = "tooling/headless.rs"] mod headless;
#[cfg(any(feature = "tooling", feature = "devtools", test))] #[path = "tooling/loop_check.rs"] mod loop_check;
#[cfg(any(feature = "tooling", feature = "devtools", test))] #[path = "tooling/html.rs"] pub(crate) mod html;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))] #[path = "tooling/key_names.rs"] mod key_names;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))] #[path = "tooling/script.rs"] mod script;
#[cfg(any(feature = "tooling", feature = "devtools", test))] #[path = "tooling/strip.rs"] mod strip;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))] #[path = "tooling/trace.rs"] mod trace;

pub use crate::app::Args;
pub use flags::{FlagSpec, FlagValue, flags};
#[cfg(any(
    not(all(target_arch = "wasm32", not(feature = "tooling"))),
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test,
))]
pub(crate) use args::*;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))] pub(crate) use events::*;
pub use headless::{
    DEFAULT_SHUTTER_ANGLE, HeadlessPixelFormat, HeadlessStepper, HeadlessStepperConfig,
    LinearRgbaFrame, MAX_SHUTTER_SAMPLES, PassTimings, RenderPassTiming, RgbaFrame, Shutter,
    headless,
};
pub use perf_warn::launch::process_age;
pub(crate) use headless::*;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))] pub(crate) use key_names::{key_named, script_key_base, script_mods};
#[cfg(test)] use script::parse_script;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))] pub(crate) use script::{try_parse_script, try_parse_script_bounded};
#[cfg(any(feature = "tooling", feature = "devtools", test))] pub(crate) use strip::*;
#[cfg(test)] pub(crate) use trace::tree_json;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))] pub(crate) use trace::{FrameTiming, Trace, tree_json_core};
#[cfg(any(feature = "tooling", feature = "devtools", test))] use trace::r2;

#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test),
))]
fn parse_process_extra_args() {
    let _ = Args::parse();
}

#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test),
))]
fn is_process_headless() -> bool {
    Args::parse_process().headless()
}

#[cfg(debug_assertions)]
fn time_init(f: &mut dyn FnMut()) {
    perf_warn::launch::init(f);
}

/// Lazily populates [`crate::app::tooling_hooks`] on first use by `crate::app`.
pub(crate) fn ensure_registered() {
    crate::app::tooling_hooks::register(crate::app::tooling_hooks::ToolingHooks {
        #[cfg(all(
            not(target_arch = "wasm32"),
            any(
                feature = "tooling",
                feature = "hot",
                all(debug_assertions, feature = "devtools"),
                test
            ),
        ))]
        parse_process_extra_args,
        #[cfg(all(
            not(target_arch = "wasm32"),
            any(
                feature = "tooling",
                feature = "hot",
                all(debug_assertions, feature = "devtools"),
                test
            ),
        ))]
        is_process_headless,
        #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
        help_text: || args::HELP.as_str(),
        parse_from: Args::parse_from,
        try_parse_from: Args::try_parse_from,
        try_parse_process_split: Args::try_parse_process_split,
        #[cfg(all(
            not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")),
            any(feature = "tooling", all(debug_assertions, feature = "devtools"), test),
        ))]
        run_headless_app: headless::run_headless_app,
        #[cfg(all(
            any(not(target_arch = "wasm32"), feature = "tooling"),
            any(feature = "tooling", all(debug_assertions, feature = "devtools"), test),
        ))]
        run_headless_window_factory,
        #[cfg(debug_assertions)]
        time_init,
    });
}

#[cfg(all(
    debug_assertions,
    not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
))]
fn perf_warn_timed(name: &'static str, f: &mut dyn FnMut()) {
    perf_warn::timed(name, f);
}

#[cfg(all(
    not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
    any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test),
))]
fn start_inspect_bridge(
    path: &std::path::Path,
    wake: crate::runtime::Waker,
    default_window: Option<String>,
    background_locked: bool,
) -> Result<crate::window::tooling_hooks::InspectBridge, String> {
    let server = inspect_socket::transport::InspectServer::bind(path, dev_tooling_enabled(), wake)?;
    Ok(crate::window::tooling_hooks::InspectBridge::new(
        server,
        default_window,
        background_locked,
    ))
}

#[cfg(all(
    not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
    any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test),
))]
impl crate::window::tooling_hooks::TraceRecorder for Trace {
    fn frame_timed(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        t_ms: f64,
        cpu_ms: f64,
        timing: crate::window::tooling_hooks::TraceFrameTiming,
    ) {
        self.frame_timed_core(
            rt,
            t_ms,
            cpu_ms,
            FrameTiming {
                target_ms: timing.target_ms,
                drawable: timing.drawable,
                continuous: timing.continuous,
                hz: timing.hz,
            },
        );
    }

    fn settle_presents(&mut self, wait: std::time::Duration) {
        Trace::settle_presents(self, wait);
    }
}

#[cfg(all(
    not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
    any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test),
))]
fn open_window_trace(
    open: crate::window::tooling_hooks::TraceOpen<'_>,
) -> crate::window::tooling_hooks::TraceHandle {
    let mut trace = Trace::open_clock(open.path, open.size, open.fps, open.scale, "wall");
    trace.all = open.all;
    #[cfg(target_os = "macos")]
    if let Some((source, start)) = open.present {
        trace.record_presents(source, start);
    }
    trace.record_surface(open.surface, open.app_stats);
    Box::new(trace)
}

/// Lazily populates [`crate::window::tooling_hooks`] on first use by desktop `crate::window`.
#[cfg(all(
    not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
    any(debug_assertions, feature = "tooling", feature = "hot", feature = "devtools", test),
))]
pub(crate) fn ensure_window_hooks() {
    crate::window::tooling_hooks::register(crate::window::tooling_hooks::WindowToolingHooks {
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "devtools"),
            test,
        ))]
        dev_tooling_enabled,
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test,
        ))]
        check_inspect_launch_support: || {
            inspect_socket::check_launch_support(dev_tooling_enabled())
        },
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test,
        ))]
        start_inspect_bridge,
        #[cfg(debug_assertions)]
        launch_run_starts: perf_warn::launch::run_starts,
        #[cfg(debug_assertions)]
        launch_first_frame: perf_warn::launch::first_frame,
        #[cfg(debug_assertions)]
        perf_warn_timed,
        #[cfg(any(feature = "tooling", feature = "devtools", test))]
        flush_interaction: interaction::flush,
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test,
        ))]
        open_trace: open_window_trace,
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test,
        ))]
        read_window_script: events::read_window_script,
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test,
        ))]
        script_point: events::script_point,
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test,
        ))]
        script_input_at: events::script_input_at,
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test,
        ))]
        headless_overlay_standalone: headless::headless_overlay_standalone,
    });
}

#[cfg(test)]
pub(crate) fn window_args(args: Option<Vec<String>>, process: impl FnOnce() -> Args) -> Args {
    args.map_or_else(process, Args::parse_from)
}

#[cfg(all(
    any(not(target_arch = "wasm32"), feature = "tooling"),
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test),
))]
fn run_headless_window_factory(
    options: crate::RunOptions,
    cpu_first: crate::CpuFirst,
    args: Args,
    scope: RunScope,
    factory: crate::app::WindowFactory,
) -> Result<Option<&'static HeadlessRun>, StartError> {
    let headless = enter_headless_scope(scope);
    crate::render::discard_prewarm();
    let _opened = OpenedGuard::new();
    let script = try_read_script(&args).map_err(StartError::Headless)?;
    let displays = try_desktop(&args, script.as_ref()).map_err(StartError::Headless)?.displays();
    crate::window::displays::reset();
    crate::window::displays::remember(&displays);
    headless_window(factory(&displays), &displays, args, options, cpu_first)?;
    #[cfg(not(target_arch = "wasm32"))]
    signal_process_headless_ready();
    Ok(headless.as_ref().and_then(HeadlessScopeGuard::report))
}

/// Lists the windows, or renders the one `--window KEY` selects (the first by default) with its
/// own state. Windows that apps added with `App::window` or opened with `open_window` are
/// selectable too.
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)), allow(dead_code))]
fn headless_window(windows: Vec<crate::AnyWindowSpec>, displays: &[crate::Display], args: Args, options: crate::RunOptions, cpu_first: crate::CpuFirst) -> Result<(), StartError> {
    let mut windows = crate::windows::flatten_with_overlays(windows.into_iter().chain(crate::windows::take_opened()));
    crate::windows::validate(&windows).map_err(StartError::Headless)?;
    let scale = displays.iter().find(|d| d.primary).unwrap_or(&displays[0]).scale as f32;
    if args.list_windows {
        if args.scene.is_some() && !windows.is_empty() {
            return list_windows_with_scene(windows, &args, scale);
        }
        for window in windows { println!("{}", window.key()); }
        return Ok(());
    }
    if windows.is_empty() {
        return Err(StartError::Headless("the app created no windows".into()));
    }
    let static_index = match args.window.as_deref() {
        Some(key) => windows.iter().position(|w| w.key() == key),
        None => Some(0),
    };
    if args.desktop.is_some() {
        crate::tooling::interaction::gate::headless();
        return crate::desktop::run(windows, static_index, args, options.accessory);
    }
    let Some(index) = static_index else {
        return run_headless_windows(windows, args, scale);
    };
    if windows.len() > 1
        && (windows.iter().any(|w| w.is_shared() || w.is_overlay()) || args.inspect_socket.is_some())
        && args.html.is_none()
        && !args.list_scenes
        && args.list_stories.is_none()
        && args.plan.is_none()
    {
        return run_headless_windows_selected(windows, index, args, scale);
    }
    let mut window = windows.remove(index);
    let args = window.try_resolve_args(args)?;
    if !args.headless() {
        return crate::window::run_windows(Box::new(move |_| vec![window]), args, options, cpu_first).map_err(StartError::Window);
    }
    window.headless(args, scale)
}

/// The script's displays and pointer, which headless `place()` resolves against. Without
/// scripted displays, a `--desktop` run has one display the size of its output: `--size`, else
/// the backdrop's pixels at `--scale`.
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)), allow(dead_code))]
pub(crate) fn try_desktop(args: &Args, script: Option<&Value>) -> Result<crate::desktop::displays::VirtualDesktop, String> {
    let scale = f64::from(args.scale.unwrap_or(2.0));
    let size = args.desktop.as_ref().map(|path| -> Result<(f64, f64), String> { match args.size {
        Some((w, h)) => Ok((f64::from(w), f64::from(h))),
        None => {
            #[cfg(feature = "png")]
            {
                let (w, h) = probe_image_dimensions(path)?;
                Ok((f64::from(w) / scale, f64::from(h) / scale))
            }
            #[cfg(not(feature = "png"))]
            {
                let _ = (path, scale);
                Err("desktop backdrop images require rune's `png` feature".to_owned())
            }
        }
    }}).transpose()?;
    crate::desktop::displays::VirtualDesktop::from_script_sized(script, scale, size)
}

/// Reads bounded header bytes from `path` and probes its encoded `(width, height)` via
/// `rune_image::probe_raster` without decoding pixel data.
#[cfg(all(feature = "png", any(feature = "tooling", feature = "devtools", test)))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)), allow(dead_code))]
fn probe_image_dimensions(path: &std::path::Path) -> Result<(u32, u32), String> {
    use std::io::Read as _;
    const HEADER_PROBE_BYTES: u64 = 256 * 1024;
    let file = std::fs::File::open(path).map_err(|e| path_error(path, &e))?;
    let mut buf = Vec::new();
    file.take(HEADER_PROBE_BYTES)
        .read_to_end(&mut buf)
        .map_err(|e| path_error(path, &e))?;
    let limits = crate::image::ImageLimits::new()
        .with_max_source_side(u32::MAX)
        .with_max_source_pixels(u64::MAX)
        .with_max_source_alloc(u64::MAX);
    let info = crate::image::probe_raster(&buf, limits).map_err(|e| path_error(path, &e))?;
    Ok((info.encoded_size[0], info.encoded_size[1]))
}

#[cfg(test)]
include!("tooling/parser_tests.rs");

pub(crate) mod headless_run {
    #[allow(unused_imports)]
    pub(crate) use crate::app::headless_run::*;
}
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)), allow(dead_code))]
pub(crate) mod inspect_socket;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) mod interaction;
pub(crate) mod perf_warn;
#[cfg(any(
    not(target_arch = "wasm32"),
    debug_assertions,
    feature = "tooling",
    feature = "devtools",
    test,
))]
mod runtime_hooks;
#[cfg(any(
    not(target_arch = "wasm32"),
    debug_assertions,
    feature = "tooling",
    feature = "devtools",
    test,
))]
pub(crate) use runtime_hooks::ensure_runtime_hooks;
#[cfg(all(
    any(target_os = "android", target_os = "ios"),
    any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test,
    ),
))]
pub(crate) use runtime_hooks::ensure_mobile_inspect_hooks;
#[cfg(feature = "devtools")] pub mod preview;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[cfg_attr(not(any(feature = "tooling", feature = "devtools", test)), allow(dead_code, unused_imports))]
pub(crate) mod record;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)), allow(dead_code, unused_imports))]
pub(crate) mod virtual_desktop;
#[cfg(not(any(feature = "tooling", feature = "devtools", test)))] #[path = "tooling/lean_stubs.rs"] mod lean_stubs;
#[cfg(all(
    not(target_arch = "wasm32"),
    not(any(feature = "tooling", feature = "devtools", test)),
))]
pub(crate) use lean_stubs::interaction;
#[cfg(all(
    not(target_arch = "wasm32"),
    not(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test)),
))]
pub(crate) use lean_stubs::record;
#[cfg(not(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test)))] pub(crate) use lean_stubs::virtual_desktop;
#[cfg(all(debug_assertions, feature = "json", not(any(feature = "tooling", feature = "devtools", test))))]
#[allow(dead_code)]
pub(crate) mod virtual_desktop {
    pub(crate) use super::lean_stubs::virtual_desktop::{Member, displays};
    pub(crate) struct Window;
    impl Member for Window {}
    impl Window {
        pub(crate) fn try_new<S: 'static>(_: crate::WindowSpec<S>, _: Option<crate::WindowHandle>, _: &super::Args, _: bool, _: bool, _: f32) -> Result<Self, super::StartError> { Err(super::StartError::Window(super::WITHOUT_TOOLING.into())) }
        pub(crate) fn new_shared<S: 'static>(_: crate::SharedWindowSpec<S>, _: std::rc::Rc<crate::runtime::SharedState<S>>, _: crate::WindowHandle, _: &super::Args, _: bool, _: f32) -> Self { Self }
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    pub(crate) struct DesktopOverlay;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] impl Member for DesktopOverlay {}
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] impl DesktopOverlay {
        pub(crate) fn try_new(_: crate::overlay::OverlayHost, _: &super::Args, _: bool, _: f32) -> Result<Self, super::StartError> { Err(super::StartError::Window(super::WITHOUT_TOOLING.into())) }
    }
}
#[cfg(test)]
pub(crate) mod test_alloc;
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) mod test_png;
#[cfg(all(test, not(all(target_arch = "wasm32", not(feature = "tooling")))))]
#[path = "tooling/args_tests.rs"]
mod args_tests;
#[cfg(all(test, target_arch = "wasm32", not(feature = "tooling")))]
mod wasm_args_tests {
    use std::sync::OnceLock;

    use crate::app::{ExtraArgsGuard, extra_args_in, set_extra_args_in};
    use super::args::Args;
    use super::flags::flags;

    #[test]
    fn stripped_wasm_passes_args_through_and_sets_extra_args() {
        let _: fn(Vec<String>) = crate::tooling::set_extra_args;
        let raw = vec![
            "--snap".to_owned(),
            "out.png".to_owned(),
            "--server".to_owned(),
            "http://127.0.0.1:4096".to_owned(),
        ];
        let (parsed, extra) =
            Args::try_parse_from(raw.clone()).expect("stripped wasm try_parse_from never fails");
        assert!(!parsed.headless());
        assert!(parsed.snap.is_none());
        assert_eq!(parsed.fps, 60.0);
        assert_eq!(extra, raw);
        assert!(flags().is_empty());
        assert!(Args::flags().is_empty());

        let slot = OnceLock::new();
        set_extra_args_in(&slot, raw.clone());
        set_extra_args_in(&slot, vec!["--ignored".to_owned()]);
        assert_eq!(extra_args_in(&slot), raw.as_slice());

        let _guard = ExtraArgsGuard::push(vec!["--scoped".to_owned()]);
        assert_eq!(crate::extra_args(), ["--scoped"].as_slice());
    }
}
#[cfg(test)]
#[path = "tooling/window_tests.rs"]
mod window_tests;

#[cfg(all(test, not(all(target_arch = "wasm32", not(feature = "tooling")))))]
#[path = "tooling/tests.rs"]
mod tests;
#[cfg(all(test, not(all(target_arch = "wasm32", not(feature = "tooling")))))]
#[path = "tooling/tree_at_drag_tests.rs"]
mod tree_at_drag_tests;
#[cfg(test)]
#[path = "tooling/strip_tests.rs"]
mod strip_tests;
#[cfg(test)]
#[path = "tooling/scene_setup_tests.rs"]
mod scene_setup_tests;
#[cfg(test)]
#[path = "tooling/prefer_tests.rs"]
mod prefer_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "tooling/frame_sink_tests.rs"]
mod frame_sink_tests;
