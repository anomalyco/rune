//! Agent tooling: headless deterministic rendering, synthetic input scripts, element-tree dumps,
//! motion-lint traces and frame strips. Same renderer as the window, fixed virtual clock.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::compose::Compositor;
use crate::edit::{Key, KeyEvent, Mods};
use crate::el::{El, Tx};
use crate::render::write_png;
use crate::runtime::{Cx, Env, Runtime, RuntimeCore, Waker};
use crate::text::TextSystem;

pub use crate::tooling::headless_run::{HeadlessRun, PointerAction, ScriptEvent, ScriptPoint, TimedEvent, WindowFrame, headless_run};

pub struct AppSpec<S: 'static> {
    pub title: &'static str,
    pub size: (f32, f32),
    /// The smallest window the user can resize to, in points (None: 420×400).
    pub min_size: Option<(f32, f32)>,
    pub init: fn() -> S,
    pub view: fn(&S, &mut Cx<S>) -> El,
    /// Named states for snapshots: each modifies the initial state.
    #[allow(clippy::type_complexity)]
    pub scenes: &'static [(&'static str, fn(&mut S))],
    /// Font files replacing the built-in Inter (empty keeps it), and the sans/mono family names
    /// (CSS lists; defaults to `("Inter", "ui-monospace")` on native, where `ui-monospace` stands
    /// for [`Family::SystemMono`](crate::Family::SystemMono)'s families loaded lazily on first
    /// mono use, and `("Inter", "IBM Plex Mono")` on web when `fonts` is empty).
    pub fonts: &'static [&'static [u8]],
    pub families: (&'static str, &'static str),
    /// Called once at startup with a waker other threads use when new data arrives.
    /// With `rune/hot` enabled, also re-runs through the patch table after each live edit
    /// before the view recommits so theme and font edits take effect without a restart.
    pub setup: Option<fn(&mut S, Waker)>,
    /// Called at the start of every frame with seconds since start (virtual when headless;
    /// skipped when a resting timer's poll already stood for it) so background data and timers
    /// can update the tree before input routes. Queued input and event handlers then run;
    /// whenever a non-`live_only` handler runs, `poll` runs again at the same frame clock before
    /// the view commits, alternating with any input `poll` itself queues (`Tx::send_key`) up to
    /// 4 follow-up rounds so work queued in a turn never waits for the next mouse move or wake.
    /// Idle frames, animation-only frames, `Tx::live_only` handlers, layout observers, and apps
    /// without `poll` run no extra poll; call `Tx::request_poll` from a `live_only` handler or
    /// outside a frame when one is still needed. Return true when state changed.
    pub poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
    /// Keys unhandled by the focused control, or every key while nothing has focus
    /// (`Tx::focused` tells which); true consumes the key. The rune README's "Key routing"
    /// lists the whole order.
    pub on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
}

impl<S: 'static> AppSpec<S> {
    /// The required parts; everything else at its default. Literals that set a few more fields
    /// end with `..AppSpec::new(..)`, so new fields don't break them.
    pub fn new(title: &'static str, size: (f32, f32), init: fn() -> S, view: fn(&S, &mut Cx<S>) -> El) -> Self {
        AppSpec {
            title,
            size,
            min_size: None,
            init,
            view,
            scenes: &[],
            fonts: &[],
            families: ("Inter", "ui-monospace"),
            setup: None,
            poll: None,
            on_key: None,
        }
    }
}

/// Window frame options. Elements marked `.window_drag()` move the window on every platform;
/// a double press there zooms (macOS follows System Settings' titlebar double-click action;
/// elsewhere it toggles maximised).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Chrome {
    /// macOS: the content view fills the window under a transparent, title-less titlebar (the
    /// app draws its own titlebar area). Off: a standard titled window. Other platforms keep
    /// their native frame either way.
    pub full_size_content: bool,
    /// macOS: the close button's top-left, in points from the window's top-left, kept there
    /// across resizes and full screen (Electron's `trafficLightPosition`). `None` leaves
    /// AppKit's placement. The three buttons keep AppKit's own size and spacing.
    pub traffic_lights: Option<(f32, f32)>,
    /// macOS: only `.window_drag()` regions move the window, so content under a full-size
    /// titlebar stays clickable (Electron's app regions). Off: AppKit's titlebar band drags too.
    /// Applies only to this window's content view when borderless or full-size-content.
    /// Ordinary titled windows and NSPanel overlays keep their native behaviour.
    pub drag_regions: bool,
}

impl Chrome {
    pub const DEFAULT: Chrome = Chrome { full_size_content: true, traffic_lights: None, drag_regions: false };
    /// Headless `--chrome` overlay and checks: macOS 26 draws 14 pt buttons on a 23 pt pitch.
    pub const TRAFFIC_LIGHT: f32 = 14.0;
    pub const TRAFFIC_PITCH: f32 = 23.0;

    /// Where macOS will draw the three buttons (x, y, w, h in points), assuming macOS 26 metrics
    /// and AppKit's default origin (7, 6) when unpositioned.
    pub fn traffic_light_rects(&self) -> Option<[[f32; 4]; 3]> {
        self.traffic_light_rects_in(0.0, false)
    }

    /// Where macOS will draw the three buttons (x, y, w, h in points) inside a window `width`
    /// points wide; right to left mirrors them to the right edge with Close outermost, matching
    /// native macOS placement and [`Chrome::titlebar_inset`].
    pub(crate) fn traffic_light_rects_in(&self, width: f32, rtl: bool) -> Option<[[f32; 4]; 3]> {
        if !self.full_size_content && self.traffic_lights.is_none() {
            return None;
        }
        let (x, y) = self.traffic_lights.unwrap_or((7.0, 6.0));
        Some(std::array::from_fn(|i| {
            let at = x + i as f32 * Self::TRAFFIC_PITCH;
            let left = if rtl { width - at - Self::TRAFFIC_LIGHT } else { at };
            [left, y, Self::TRAFFIC_LIGHT, Self::TRAFFIC_LIGHT]
        }))
    }

    /// The trailing edge of [`Chrome::traffic_light_rects`]' zoom button, or 0 without them:
    /// what [`Cx::titlebar_inset`](crate::Cx::titlebar_inset) reports in a headless run.
    pub fn titlebar_inset(&self) -> f32 {
        self.traffic_light_rects().map_or(0.0, |r| r[2][0] + r[2][2])
    }
}

impl Default for Chrome {
    fn default() -> Self {
        Chrome::DEFAULT
    }
}

type TreeHook = std::sync::Arc<dyn Fn(&mut Value) + Send + Sync>;

static EXTRA: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
static APP_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static TREE_HOOK: std::sync::RwLock<Option<TreeHook>> = std::sync::RwLock::new(None);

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

/// Latches `extra` into the process-wide `EXTRA` slot (for CLI `run*` entry points).
pub(crate) fn set_process_extra_args(extra: Vec<String>) {
    EXTRA.set(extra).ok();
}

/// Whether a run latches process-wide CLI/headless state (`App::run`, `run_windows*`) or scopes
/// it to the calling thread via RAII guards (`App::try_run`, `try_run_windows*`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunScope {
    Process,
    Scoped,
}

/// Scopes headless runtime, audio, `headless_run()`, timing gate, and virtual display state to
/// the current thread, restoring every slot on drop (including during unwind).
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", debug_assertions))), allow(dead_code))]
#[must_use = "hold the guard for the duration of the scoped headless run"]
pub(crate) struct HeadlessScopeGuard {
    _runtime: crate::credentials::HeadlessRuntimeGuard,
    run: headless_run::ScopedRunGuard,
    _gate: interaction::gate::HeadlessGateGuard,
    _displays: crate::window::displays::DisplaysGuard,
}

#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", debug_assertions))), allow(dead_code))]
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

/// Registers a hook that runs on each element tree JSON (`--tree`, `--tree-at`, `--desktop --tree`)
/// right before it is written, so a host can attach its own state (such as app-managed focus) to
/// the dump. Calling this again replaces the previous hook.
pub fn set_tree_hook(f: impl Fn(&mut Value) + Send + Sync + 'static) {
    *TREE_HOOK.write().unwrap_or_else(|e| e.into_inner()) = Some(std::sync::Arc::new(f));
}

#[cfg(test)]
pub(crate) fn clear_tree_hook() {
    *TREE_HOOK.write().unwrap_or_else(|e| e.into_inner()) = None;
}

pub(crate) fn apply_tree_hook(tree: &mut Value) {
    let hook = TREE_HOOK.read().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(hook) = hook { hook(tree); }
}

/// Output path for `--tree-at` entry `index`: `<stem>.<index>.json` when `base` ends with
/// `.json`, otherwise `<base>.<index>.json`.
pub(crate) fn tree_at_path(base: &std::path::Path, index: usize) -> PathBuf {
    if base.extension().is_some_and(|ext| ext == "json") {
        base.with_extension(format!("{index}.json"))
    } else {
        let mut s = base.as_os_str().to_os_string();
        s.push(format!(".{index}.json"));
        PathBuf::from(s)
    }
}

#[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
pub(crate) fn try_write_tree_file(path: &std::path::Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() && !parent.as_os_str().is_empty() {
        std::fs::create_dir_all(parent).ok();
    }
    std::fs::write(path, text).map_err(|e| path_error(path, &e))
}

/// `"{path}: {err}"` for a failed file operation, outlined so callers' success paths stay small.
#[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
#[cold] #[inline(never)]
pub(crate) fn path_error(path: &std::path::Path, err: &dyn std::fmt::Display) -> String {
    format!("{}: {err}", path.display())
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
pub(crate) fn app_id() -> Option<&'static str> {
    app_id_in(&APP_ID)
}

fn set_app_id_in(slot: &std::sync::OnceLock<String>, id: impl Into<String>) {
    let _ = slot.get_or_init(|| id.into());
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn app_id_in(slot: &std::sync::OnceLock<String>) -> Option<&str> {
    slot.get().map(String::as_str)
}

/// Command-line arguments Rune didn't recognise, in order, for the app to interpret. Ready
/// before any window: called before `run` (to pick the file a window opens, say), it reads
/// Rune's flags from the process's arguments as `run` will, `--help` and a malformed flag
/// included. In a release build without Rune's `tooling` feature, Rune parses no process flags
/// and returns every argument untouched. The first read wins, so an app that passes `App::args`
/// reads this after `run` starts.
pub fn extra_args() -> &'static [String] {
    if let Some(scoped) = SCOPED_EXTRA.with(std::cell::Cell::get) {
        return scoped;
    }
    if EXTRA.get().is_none() { Args::parse(); }
    EXTRA.get().map_or(&[], |v| v.as_slice())
}

#[cfg_attr(not(any(target_os = "macos", target_os = "ios", desktop_embed, test)), allow(dead_code))]
pub(crate) fn runtime_for<S: 'static>(spec: &AppSpec<S>, state: S, size: (f32, f32), env: Env, waker: Waker) -> Runtime<S> {
    *runtime_for_configured(spec, Box::new(state), size, env, waker, None)
}

/// The state comes in boxed and the runtime goes out boxed: an unoptimised build gives every move
/// of a value its own stack slot, so moving an app's state and its runtime by value through the
/// launch made the debug frames grow with the state's size (a large state overflowed Windows' 1 MB
/// main-thread stack).
pub(crate) fn runtime_for_configured<S: 'static>(
    spec: &AppSpec<S>,
    state: Box<S>,
    size: (f32, f32),
    env: Env,
    waker: Waker,
    config: Option<crate::app::RuntimeConfig<S>>,
) -> Box<Runtime<S>> {
    crate::marks::mark("text.begin");
    let text = TextSystem::for_window(spec.fonts, spec.families);
    crate::marks::mark("text.fonts");
    let mut rt = Runtime::boxed(state, spec.view, size, env, text);
    rt.poll = spec.poll;
    rt.on_key = spec.on_key;
    rt.core_mut().enable_motion_needs_cause();
    rt.host.window_title.start(spec.title);
    // The capture presets (`RUNE_CONTRAST`, `RUNE_INCREASE_CONTRAST`,
    // `RUNE_REDUCE_TRANSPARENCY`, `RUNE_TEXT_SCALE`), never the machine's own settings, so a
    // headless snap shows an app in a contrast theme, under Increase Contrast / Reduce
    // Transparency, or at a scaled system text size.
    rt.set_system_contrast(crate::platform::preferences::contrast_preset());
    rt.set_system_increased_contrast(crate::platform::preferences::increased_contrast_preset());
    rt.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency_preset());
    if let Some(text_scale) = crate::platform::text_scale::preset() {
        rt.set_system_text_scale(text_scale);
    }
    rt.set_live_waker(waker.clone());
    #[cfg(feature = "hot")]
    if crate::hot::enabled() {
        rt.frame.set_hot(crate::hot::Session::connect(waker.clone()));
    }
    // Apply App-level runtime settings (including `emoji_family` and `font_smoothing`) before
    // `setup` runs so measurements in `setup` use the window's configured `TextSystem` and keep
    // their shaped layouts warm into the first frame.
    if let Some(config) = config {
        rt.configure(config);
    }
    if let Some(f) = spec.setup {
        #[cfg(feature = "hot")]
        {
            rt.hooks.setup = Some((f, waker.clone()));
        }
        crate::marks::mark("app.setup");
        let ((), setup, scene_windows) = crate::with_scene_setup_windows(|| {
            crate::text::lend(&mut rt.text, || {
                #[cfg(feature = "hot")]
                if crate::hot::enabled() {
                    crate::hot::patched_or_original!("setup", f, &mut rt.state, waker);
                    return;
                }
                f(&mut rt.state, waker);
            })
        });
        rt.core_mut().frame.merge_scene_setup(setup);
        #[cfg(not(target_arch = "wasm32"))]
        for spec in crate::downcast_scene_windows::<S>(scene_windows) {
            let handle = crate::WindowHandle::new(&spec.key);
            rt.core_mut()
                .host
                .pending_shared_windows
                .push(crate::el::SharedWindowRequest::new(spec, handle));
        }
        #[cfg(target_arch = "wasm32")]
        drop(scene_windows);
        crate::marks::mark("app.setup.done");
    }
    rt
}

#[path = "tooling/args.rs"]
mod args;
#[path = "tooling/crop.rs"]
mod crop;
mod discovery;
#[path = "tooling/eased_input.rs"]
mod eased_input;
pub(crate) use eased_input::step_resize;
#[path = "tooling/events.rs"]
mod events;
#[path = "tooling/flags.rs"]
mod flags;
#[path = "tooling/frame_sink.rs"]
mod frame_sink;
#[path = "tooling/headless.rs"]
mod headless;
#[path = "tooling/loop_check.rs"]
mod loop_check;
#[path = "tooling/html.rs"]
pub(crate) mod html;
#[path = "tooling/key_names.rs"]
mod key_names;
#[path = "tooling/script.rs"]
mod script;
#[path = "tooling/strip.rs"]
mod strip;
#[path = "tooling/trace.rs"]
mod trace;

pub use args::{Args, is_headless};
pub use args::{RELAUNCH_DROPS, without_relaunch_drops};
pub use flags::{FlagSpec, FlagValue, flags};
pub use frame_sink::{CaptureEncode, CapturedFrame, CapturedGpuFrame, FnFrameSink, FrameSink, GpuFrameRequest, GpuFrameSink, capture_color_info, frame_sink_fn};
pub(crate) use args::*;
pub(crate) use events::*;
pub use headless::{
    DEFAULT_SHUTTER_ANGLE, HeadlessPixelFormat, HeadlessStepper, HeadlessStepperConfig,
    LinearRgbaFrame, MAX_SHUTTER_SAMPLES, PassTimings, RenderPassTiming, RgbaFrame, Shutter,
    headless,
};
pub use perf_warn::launch::process_age;
pub(crate) use headless::*;
pub(crate) use key_names::{key_named, script_key_base, script_mods};
#[cfg(test)]
use script::parse_script;
pub(crate) use script::{try_parse_script, try_parse_script_bounded};
pub(crate) use strip::*;
#[cfg(test)]
pub(crate) use trace::tree_json;
pub(crate) use trace::{FrameTiming, Trace, tree_json_core};
use trace::r2;

/// Opens the app's window and quits when it closes (`App` for other lifetimes), or renders
/// headless for the tooling arguments.
pub fn run<S: 'static>(spec: AppSpec<S>) {
    crate::app::App::new(spec).run();
}

/// Create independent windows from a display-aware factory. Headless tools invoke the same
/// factory with one virtual display and select one retained tree using `--window KEY`.
/// Windows may have different state types: return `AnyWindowSpec`s (`WindowSpec::boxed`).
pub fn run_windows<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(factory: impl FnOnce(&[crate::Display]) -> I + 'static) {
    run_windows_with(crate::RunOptions::default(), factory);
}

/// Run a window factory with process-level options, such as macOS accessory activation.
pub fn run_windows_with<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(options: crate::RunOptions, factory: impl FnOnce(&[crate::Display]) -> I + 'static) {
    finish_start(run_window_factory_args(options, None, RunScope::Process, erase(factory)).map(|_| ()));
}

/// `run_windows_with`, returning an error instead of exiting when CLI/tooling parsing fails, the
/// event loop can't start (no display over ssh or in CI, no Wayland or X11 server), fails, or no
/// initial window can be created. `--help` prints help and returns `Ok(())`.
pub fn try_run_windows_with<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(options: crate::RunOptions, factory: impl FnOnce(&[crate::Display]) -> I + 'static) -> Result<(), String> {
    try_run_windows_with_report(options, factory).map(|_| ())
}

/// [`try_run_windows_with`], also returning the completed [`HeadlessRun`] report when this call
/// ran headlessly and published one (`None` for windowed runs, `--help`, `--html`, or `--list-*`).
/// Keeps [`headless_run`] scoped to the call and restores the previous slot on return or unwind.
pub fn try_run_windows_with_report<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(options: crate::RunOptions, factory: impl FnOnce(&[crate::Display]) -> I + 'static) -> Result<Option<&'static HeadlessRun>, String> {
    finish_try_start_report(run_window_factory_args(options, None, RunScope::Scoped, erase(factory)))
}

/// Run a window factory with explicit Rune arguments, without reading the host CLI.
/// Pass `[]` to isolate an embedding application's flags before display discovery.
pub fn run_windows_with_args<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(options: crate::RunOptions, args: impl IntoIterator<Item = String>, factory: impl FnOnce(&[crate::Display]) -> I + 'static) {
    finish_start(run_window_factory_args(options, Some(args.into_iter().collect()), RunScope::Process, erase(factory)).map(|_| ()));
}

/// `run_windows_with_args`, returning an error instead of exiting when CLI/tooling parsing fails,
/// the event loop can't start, fails, or no initial window can be created. `--help` prints help
/// and returns `Ok(())`.
pub fn try_run_windows_with_args<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(options: crate::RunOptions, args: impl IntoIterator<Item = String>, factory: impl FnOnce(&[crate::Display]) -> I + 'static) -> Result<(), String> {
    try_run_windows_with_args_report(options, args, factory).map(|_| ())
}

/// [`try_run_windows_with_args`], also returning the completed [`HeadlessRun`] report when this
/// call ran headlessly and published one (`None` for windowed runs, `--help`, `--html`, or
/// `--list-*`). Keeps [`headless_run`] scoped to the call and restores the previous slot on return
/// or unwind.
pub fn try_run_windows_with_args_report<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(options: crate::RunOptions, args: impl IntoIterator<Item = String>, factory: impl FnOnce(&[crate::Display]) -> I + 'static) -> Result<Option<&'static HeadlessRun>, String> {
    finish_try_start_report(run_window_factory_args(options, Some(args.into_iter().collect()), RunScope::Scoped, erase(factory)))
}

/// What `run` says to a release build without the `tooling` feature asked for a headless run.
#[cfg(not(any(feature = "tooling", debug_assertions)))]
pub(crate) const WITHOUT_TOOLING: &str = "this build has no agent tooling (--snap, --tree, --script, --trace, --strip, --video, ...): \
    a release build has it with Rune's `tooling` feature (rune = { ..., features = [\"tooling\"] }); debug builds always do";

/// Distinguishes window startup errors (CLI exit 1), CLI/scene/headless tooling errors (CLI exit
/// 2), failed post-run checks (CLI exit 3), and `--help` (CLI exit 0) so fallible `try_run*` paths
/// return `Result<(), String>` without terminating a test process while CLI `run*` entry points
/// keep their exact exit codes and output.
#[derive(Debug)]
pub(crate) enum StartError {
    Window(String),
    Headless(String),
    #[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", debug_assertions))), allow(dead_code))]
    CheckFailed(String),
    Help,
}

impl StartError {
    pub(crate) fn message(self) -> String {
        match self {
            Self::Window(error) | Self::Headless(error) | Self::CheckFailed(error) => error,
            Self::Help => String::new(),
        }
    }
}

/// Reports a failed startup and exits the process on native targets. wasm32 has no process
/// exit, so there it panics.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn started(result: Result<(), String>) {
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn started(result: Result<(), String>) {
    if let Err(error) = result { panic!("{error}"); }
}

/// Like `started`, preserving exit codes 0 (`--help`), 2 (CLI/tooling), and 3 (check summary).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn finish_start(result: Result<(), StartError>) {
    match result {
        Ok(()) => {}
        Err(StartError::Help) => {
            eprintln!("{}", *args::HELP);
            std::process::exit(0);
        }
        Err(StartError::Window(error)) => started(Err(error)),
        Err(StartError::Headless(error)) => die(&error),
        Err(StartError::CheckFailed(_)) => std::process::exit(3),
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn finish_start(result: Result<(), StartError>) {
    match result {
        Ok(()) => {}
        Err(StartError::Help) => eprintln!("{}", *args::HELP),
        Err(error) => started(Err(error.message())),
    }
}

/// Resolves a fallible `try_run*` outcome without exiting the process.
#[cfg(test)]
pub(crate) fn finish_try_start(result: Result<(), StartError>) -> Result<(), String> {
    finish_try_start_report(result.map(|()| None)).map(|_| ())
}

/// Resolves a fallible `try_run*_report` outcome without exiting the process, returning `Ok(None)`
/// for `--help`.
pub(crate) fn finish_try_start_report(result: Result<Option<&'static HeadlessRun>, StartError>) -> Result<Option<&'static HeadlessRun>, String> {
    match result {
        Ok(report) => Ok(report),
        Err(StartError::Help) => {
            eprintln!("{}", *args::HELP);
            Ok(None)
        }
        Err(error) => Err(error.message()),
    }
}

type Factory = Box<dyn FnOnce(&[crate::Display]) -> Vec<crate::AnyWindowSpec>>;

fn erase<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(factory: impl FnOnce(&[crate::Display]) -> I + 'static) -> Factory {
    Box::new(move |displays| factory(displays).into_iter().map(Into::into).collect())
}

#[cfg(test)]
pub(crate) fn window_args(args: Option<Vec<String>>, process: impl FnOnce() -> Args) -> Args {
    args.map_or_else(process, Args::parse_from)
}

fn run_window_factory_args(options: crate::RunOptions, argv: Option<Vec<String>>, scope: RunScope, factory: Factory) -> Result<Option<&'static HeadlessRun>, StartError> {
    let (args, extra) = match argv {
        Some(argv) => Args::try_parse_from(argv)?,
        None => Args::try_parse_process_split()?,
    };
    let _extra = match scope {
        RunScope::Scoped => Some(ExtraArgsGuard::push(extra)),
        RunScope::Process => {
            set_process_extra_args(extra);
            None
        }
    };
    run_window_factory(options, args, scope, factory)
}

fn run_window_factory(options: crate::RunOptions, args: Args, scope: RunScope, factory: Factory) -> Result<Option<&'static HeadlessRun>, StartError> {
    if args.headless() {
        #[cfg(any(feature = "tooling", debug_assertions))]
        {
            let headless = match scope {
                RunScope::Scoped => Some(HeadlessScopeGuard::enter()),
                RunScope::Process => {
                    #[cfg(not(test))]
                    crate::audio::set_headless_audio(true);
                    #[cfg(test)]
                    crate::audio::set_headless_audio_for_thread(Some(true));
                    None
                }
            };
            crate::render::discard_prewarm();
            let _opened = OpenedGuard::new();
            let script = try_read_script(&args).map_err(StartError::Headless)?;
            let displays = try_desktop(&args, script.as_ref()).map_err(StartError::Headless)?.displays();
            crate::window::displays::reset();
            crate::window::displays::remember(&displays);
            headless_window(factory(&displays), &displays, args, options)?;
            Ok(headless.as_ref().and_then(HeadlessScopeGuard::report))
        }
        #[cfg(not(any(feature = "tooling", debug_assertions)))]
        {
            let _ = scope;
            Err(StartError::Window(WITHOUT_TOOLING.into()))
        }
    } else {
        crate::window::run_windows(factory, args, options).map_err(StartError::Window)?;
        Ok(None)
    }
}

/// Lists the windows, or renders the one `--window KEY` selects (the first by default) with its
/// own state. Windows that apps added with `App::window` or opened with `open_window` are
/// selectable too.
fn headless_window(windows: Vec<crate::AnyWindowSpec>, displays: &[crate::Display], args: Args, options: crate::RunOptions) -> Result<(), StartError> {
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
        return crate::window::run_windows(Box::new(move |_| vec![window]), args, options).map_err(StartError::Window);
    }
    window.headless(args, scale)
}

/// `run` with a compositor drawing every frame (see `compose`); `App::compositor` for other lifetimes.
pub fn run_with<S: 'static>(spec: AppSpec<S>, compositor: impl Compositor<S>) {
    crate::app::App::new(spec).compositor(compositor).run();
}

pub fn initial_state<S: 'static>(spec: &AppSpec<S>, scene: Option<&str>) -> S {
    with_scene(spec, (spec.init)(), scene)
}

/// `state` with the named scene applied.
pub(crate) fn with_scene<S: 'static>(spec: &AppSpec<S>, mut s: S, scene: Option<&str>) -> S {
    apply_scene(spec, &mut s, scene);
    s
}

struct SceneList<'a, S>(&'a [(&'static str, fn(&mut S))]);

impl<S> std::fmt::Display for SceneList<'_, S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, (name, _)) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            f.write_str(name)?;
        }
        Ok(())
    }
}

/// Resolves `name` in `spec.scenes`, returning the scene callback or the CLI error message.
pub(crate) fn resolve_scene<S: 'static>(spec: &AppSpec<S>, name: &str) -> Result<fn(&mut S), String> {
    spec.scenes
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, f)| *f)
        .ok_or_else(|| format!("no scene {name:?}; scenes: {}", SceneList(spec.scenes)))
}

/// Applies the named scene to `s`, returning an error when `scene` is not in `spec.scenes`.
pub(crate) fn try_apply_scene<S: 'static>(spec: &AppSpec<S>, s: &mut S, scene: Option<&str>) -> Result<(), String> {
    if let Some(name) = scene {
        let f = resolve_scene(spec, name)?;
        f(s);
    }
    Ok(())
}

/// Applies the named scene to `s`.
pub(crate) fn apply_scene<S: 'static>(spec: &AppSpec<S>, s: &mut S, scene: Option<&str>) {
    try_apply_scene(spec, s, scene).unwrap_or_else(|e| die(&e));
}

/// The script's displays and pointer, which headless `place()` resolves against. Without
/// scripted displays, a `--desktop` run has one display the size of its output: `--size`, else
/// the backdrop's pixels at `--scale`.
#[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
pub(crate) fn try_desktop(args: &Args, script: Option<&Value>) -> Result<crate::desktop::displays::VirtualDesktop, String> {
    let scale = f64::from(args.scale.unwrap_or(2.0));
    let size = args.desktop.as_ref().map(|path| -> Result<(f64, f64), String> { match args.size {
        Some((w, h)) => Ok((f64::from(w), f64::from(h))),
        None => {
            #[cfg(any(not(target_arch = "wasm32"), feature = "png"))]
            {
                let (w, h) = ::image::image_dimensions(path).map_err(|e| path_error(path, &e))?;
                Ok((f64::from(w) / scale, f64::from(h) / scale))
            }
            #[cfg(all(target_arch = "wasm32", not(feature = "png")))]
            {
                let _ = (path, scale);
                Err("desktop backdrop images require native or the `png` feature".to_owned())
            }
        }
    }}).transpose()?;
    crate::desktop::displays::VirtualDesktop::from_script_sized(script, scale, size)
}

#[cfg(test)]
include!("tooling/parser_tests.rs");

pub(crate) mod headless_run;
#[cfg_attr(not(any(feature = "tooling", feature = "hot", debug_assertions, test)), allow(dead_code))]
pub(crate) mod inspect_socket;
pub(crate) mod interaction;
pub(crate) mod perf_warn;
pub mod preview;
pub(crate) mod record;
// Only headless runs use it; a release build without `tooling` keeps the module but not its callers.
#[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code, unused_imports))]
pub(crate) mod virtual_desktop;
#[cfg(test)]
pub(crate) mod test_alloc;
#[cfg(test)]
#[path = "tooling/app_id_tests.rs"]
mod app_id_tests;
#[cfg(test)]
#[path = "tooling/args_tests.rs"]
mod args_tests;
#[cfg(test)]
#[path = "tooling/window_tests.rs"]
mod window_tests;

#[cfg(test)]
#[path = "tooling/tests.rs"]
mod tests;
#[cfg(test)]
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
