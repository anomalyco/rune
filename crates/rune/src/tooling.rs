//! Agent tooling: headless deterministic rendering, synthetic input scripts, element-tree dumps,
//! motion-lint traces and frame strips. Same renderer as the window, fixed virtual clock.

use std::path::PathBuf;

#[cfg(any(feature = "json", target_arch = "wasm32", test))]
use serde_json::Value;

use crate::compose::Compositor;
use crate::edit::KeyEvent;
use crate::el::{El, Tx};
use crate::runtime::{Cx, Env, Runtime, Waker};
use crate::text::TextSystem;


pub use crate::tooling::headless_run::{HeadlessRun, PointerAction, ScriptEvent, ScriptPoint, TimedEvent, WindowFrame, headless_run};

pub struct AppSpec<S: 'static> {
    pub title: &'static str,
    pub size: (f32, f32),
    /// The smallest window the user can resize to, in points (None: 420×400).
    pub min_size: Option<(f32, f32)>,
    /// Stateless initial-state constructor.
    ///
    /// Use [`AppSpec::with_init`], [`AppSpec::with_state`],
    /// [`App::new_with`](crate::App::new_with), [`App::init`](crate::App::init), or
    /// [`App::with_state`](crate::App::with_state) when initial state must capture pre-launch
    /// handles (such as channels, observers, or [`AppHandle`](crate::AppHandle)s) without
    /// thread-local globals; pair with [`AppSpec::without_init`] when `S` has no stateless
    /// constructor.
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

    /// Like [`Self::new`], for state types initialized via a capturing closure or pre-built value
    /// ([`Self::with_init`], [`Self::with_state`], [`App::new_with`](crate::App::new_with),
    /// [`App::init`](crate::App::init), or [`App::with_state`](crate::App::with_state)) rather
    /// than a stateless `fn() -> S`.
    ///
    /// Launching the resulting spec without supplying an initializer panics with guidance pointing
    /// to those methods.
    pub fn without_init(title: &'static str, size: (f32, f32), view: fn(&S, &mut Cx<S>) -> El) -> Self {
        Self::new(title, size, missing_spec_init::<S>, view)
    }

    /// Converts this spec into an [`App`](crate::App) whose initial state is built by `init`
    /// instead of [`Self::init`], allowing callers to move pre-launch handles into `S` without
    /// thread-local globals. Scenes (`--scene`) and saved-state restoration still apply on top.
    ///
    /// Equivalent to [`App::new_with(self, init)`](crate::App::new_with).
    pub fn with_init(self, init: impl FnOnce() -> S + 'static) -> crate::App<S> {
        crate::App::new_with(self, init)
    }

    /// Converts this spec into an [`App`](crate::App) seeded with an already-constructed `state`
    /// instead of calling [`Self::init`]. Scenes (`--scene`) and saved-state restoration still
    /// apply on top.
    ///
    /// Equivalent to `App::new(self).with_state(state)`.
    pub fn with_state(self, state: S) -> crate::App<S> {
        crate::App::new(self).with_state(state)
    }
}

#[cold]
#[inline(never)]
fn missing_spec_init<S>() -> S {
    panic!(
        "AppSpec::without_init requires a state initializer: supply one with \
         AppSpec::with_init, AppSpec::with_state, App::new_with, App::init, or App::with_state"
    );
}

#[cfg(any(feature = "json", target_arch = "wasm32", test))]
type TreeHook = std::sync::Arc<dyn Fn(&mut Value) + Send + Sync>;

static EXTRA: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
static APP_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
#[cfg(all(not(test), any(feature = "json", target_arch = "wasm32")))]
static TREE_HOOK: std::sync::RwLock<Option<TreeHook>> = std::sync::RwLock::new(None);
#[cfg(test)]
thread_local! { static TREE_HOOK: std::cell::RefCell<Option<TreeHook>> = const { std::cell::RefCell::new(None) }; }

/// Whether a run latches process-wide CLI/headless state (`App::run`, `run_windows*`) or scopes
/// it to the calling thread via RAII guards (`App::try_run`, `try_run_windows*`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunScope {
    Process,
    Scoped,
}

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
    let mut id = Some(id);
    set_app_id_once(slot, &mut || id.take().expect("OnceLock init runs once").into());
}
#[inline(never)]
fn set_app_id_once(slot: &std::sync::OnceLock<String>, make: &mut dyn FnMut() -> String) { slot.get_or_init(make); }

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn app_id_in(slot: &std::sync::OnceLock<String>) -> Option<&str> {
    slot.get().map(String::as_str)
}

#[cfg(test)]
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
            rt.in_turn_scope(|rt| {
                crate::text::lend(&mut rt.text, || {
                    #[cfg(feature = "hot")]
                    if crate::hot::enabled() {
                        crate::hot::patched_or_original!("setup", f, &mut rt.state, waker);
                        return;
                    }
                    f(&mut rt.state, waker);
                })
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

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[cfg_attr(not(any(feature = "tooling", feature = "devtools", test)), allow(unused_imports))]
use {crate::edit::{Key, Mods}, crate::render::write_png, crate::runtime::RuntimeCore, serde_json::json};

mod app_args;
#[path = "tooling/args.rs"] mod args;
mod chrome_spec;
#[cfg(any(feature = "tooling", feature = "devtools", test))] #[path = "tooling/crop.rs"] mod crop;
#[cfg(any(feature = "tooling", feature = "devtools", test))] mod discovery;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))] #[path = "tooling/eased_input.rs"] mod eased_input;
#[cfg(any(feature = "tooling", feature = "devtools", test))] pub(crate) use eased_input::step_resize;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))] #[path = "tooling/events.rs"] mod events;
#[path = "tooling/flags.rs"] mod flags;
#[path = "tooling/frame_sink.rs"] mod frame_sink;
#[path = "tooling/headless.rs"] mod headless;
#[cfg(any(feature = "tooling", feature = "devtools", test))] #[path = "tooling/loop_check.rs"] mod loop_check;
#[cfg(any(feature = "tooling", feature = "devtools", test))] #[path = "tooling/html.rs"] pub(crate) mod html;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))] #[path = "tooling/key_names.rs"] mod key_names;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))] #[path = "tooling/script.rs"] mod script;
#[cfg(any(feature = "tooling", feature = "devtools", test))] #[path = "tooling/strip.rs"] mod strip;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))] #[path = "tooling/trace.rs"] mod trace;

pub use app_args::{extra_args, set_extra_args};
pub(crate) use app_args::{ExtraArgsGuard, set_process_extra_args};
pub use args::{Args, is_headless};
pub use args::{RELAUNCH_DROPS, without_relaunch_drops};
pub use chrome_spec::Chrome;
pub use flags::{FlagSpec, FlagValue, flags};
pub use frame_sink::{CaptureEncode, CapturedFrame, CapturedGpuFrame, FnFrameSink, FrameSink, GpuFrameRequest, GpuFrameSink, capture_color_info, frame_sink_fn};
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
    run_windows_with_cpu_first(options, crate::CpuFirst::Auto, factory);
}

/// Like [`run_windows_with`], with an explicit [`CpuFirst`](crate::CpuFirst) macOS prewarm hint
/// applied before the window factory runs.
///
/// Setting `CpuFirst::Only` skips spawning background Metal `prewarm_gpu()` when every window
/// opens on the CPU renderer. Ignored on non-macOS targets; `RUNE_CPU_FIRST` still takes
/// precedence over `cpu_first`. Callers must also set [`App::cpu_first`](crate::App::cpu_first) or
/// [`WindowSpec::cpu_first`](crate::WindowSpec::cpu_first) on the returned windows.
pub fn run_windows_with_cpu_first<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(options: crate::RunOptions, cpu_first: crate::CpuFirst, factory: impl FnOnce(&[crate::Display]) -> I + 'static) {
    finish_start(run_window_factory_args(options, cpu_first, None, RunScope::Process, erase(factory)).map(|_| ()));
}

/// `run_windows_with`, returning an error instead of exiting when CLI/tooling parsing fails, the
/// event loop can't start (no display over ssh or in CI, no Wayland or X11 server), fails, or no
/// initial window can be created. `--help` prints help and returns `Ok(())`.
pub fn try_run_windows_with<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(options: crate::RunOptions, factory: impl FnOnce(&[crate::Display]) -> I + 'static) -> Result<(), String> {
    try_run_windows_with_report(options, factory).map(|_| ())
}

/// Like [`try_run_windows_with`], with an explicit [`CpuFirst`](crate::CpuFirst) macOS prewarm
/// hint applied before the window factory runs.
///
/// Setting `CpuFirst::Only` skips spawning background Metal `prewarm_gpu()` when every window
/// opens on the CPU renderer. Ignored on non-macOS targets; `RUNE_CPU_FIRST` still takes
/// precedence over `cpu_first`. Callers must also set [`App::cpu_first`](crate::App::cpu_first) or
/// [`WindowSpec::cpu_first`](crate::WindowSpec::cpu_first) on the returned windows.
pub fn try_run_windows_with_cpu_first<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(options: crate::RunOptions, cpu_first: crate::CpuFirst, factory: impl FnOnce(&[crate::Display]) -> I + 'static) -> Result<(), String> {
    finish_try_start_report(run_window_factory_args(options, cpu_first, None, RunScope::Scoped, erase(factory))).map(|_| ())
}

/// [`try_run_windows_with`], also returning the completed [`HeadlessRun`] report when this call
/// ran headlessly and published one (`None` for windowed runs, `--help`, `--html`, or `--list-*`).
/// Keeps [`headless_run`] scoped to the call and restores the previous slot on return or unwind.
pub fn try_run_windows_with_report<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(options: crate::RunOptions, factory: impl FnOnce(&[crate::Display]) -> I + 'static) -> Result<Option<&'static HeadlessRun>, String> {
    finish_try_start_report(run_window_factory_args(options, crate::CpuFirst::Auto, None, RunScope::Scoped, erase(factory)))
}

/// Run a window factory with explicit Rune arguments, without reading the host CLI.
/// Pass `[]` to isolate an embedding application's flags before display discovery.
pub fn run_windows_with_args<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(options: crate::RunOptions, args: impl IntoIterator<Item = String>, factory: impl FnOnce(&[crate::Display]) -> I + 'static) {
    finish_start(run_window_factory_args(options, crate::CpuFirst::Auto, Some(args.into_iter().collect()), RunScope::Process, erase(factory)).map(|_| ()));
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
    finish_try_start_report(run_window_factory_args(options, crate::CpuFirst::Auto, Some(args.into_iter().collect()), RunScope::Scoped, erase(factory)))
}

/// What `run` says to a build without agent tooling asked for a headless run.
#[cfg(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)))]
pub(crate) const WITHOUT_TOOLING: &str = "this build has no agent tooling (--snap, --tree, --script, --trace, --strip, --video, ...): \
    enable Rune's `tooling` feature (rune = { ..., features = [\"tooling\"] }); debug builds include it when the default `json` feature is enabled";

/// Distinguishes window startup errors (CLI exit 1), CLI/scene/headless tooling errors (CLI exit
/// 2), failed post-run checks (CLI exit 3), and `--help` (CLI exit 0) so fallible `try_run*` paths
/// return `Result<(), String>` without terminating a test process while CLI `run*` entry points
/// keep their exact exit codes and output.
#[derive(Debug)]
pub(crate) enum StartError {
    Window(String),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] Headless(String),
    #[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test))), allow(dead_code))]
    CheckFailed(String),
    #[cfg_attr(all(target_arch = "wasm32", not(feature = "tooling")), allow(dead_code))]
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
        #[cfg(feature = "tooling")]
        Err(StartError::Help) => eprintln!("{}", *args::HELP),
        #[cfg(not(feature = "tooling"))]
        Err(StartError::Help) => {}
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
            #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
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

fn run_window_factory_args(options: crate::RunOptions, cpu_first: crate::CpuFirst, argv: Option<Vec<String>>, scope: RunScope, factory: Factory) -> Result<Option<&'static HeadlessRun>, StartError> {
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
    run_window_factory(options, cpu_first, args, scope, factory)
}

fn run_window_factory(options: crate::RunOptions, cpu_first: crate::CpuFirst, args: Args, scope: RunScope, factory: Factory) -> Result<Option<&'static HeadlessRun>, StartError> {
    if args.headless() {
        #[cfg(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test))]
        {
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
        #[cfg(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)))]
        {
            let _ = scope;
            Err(StartError::Window(WITHOUT_TOOLING.into()))
        }
    } else {
        crate::window::run_windows(factory, args, options, cpu_first).map_err(StartError::Window)?;
        Ok(None)
    }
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

#[cold]
#[inline(never)]
fn missing_scene_error(name: &str, names: &mut dyn Iterator<Item = &'static str>) -> String {
    let mut out = format!("no scene {name:?}; scenes: ");
    for (i, scene) in names.enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(scene);
    }
    out
}

/// Resolves `name` in `spec.scenes`, returning the scene callback or the CLI error message.
pub(crate) fn resolve_scene<S: 'static>(spec: &AppSpec<S>, name: &str) -> Result<fn(&mut S), String> {
    spec.scenes
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, f)| *f)
        .ok_or_else(|| missing_scene_error(name, &mut spec.scenes.iter().map(|(n, _)| *n)))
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

pub(crate) mod headless_run;
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)), allow(dead_code))]
pub(crate) mod inspect_socket;
#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test)))]
#[cfg_attr(target_arch = "wasm32", allow(unused_imports))] pub(crate) use crate::devtools::inspect_socket;
#[cfg(any(feature = "tooling", feature = "devtools", test))] pub(crate) mod interaction;
pub(crate) mod perf_warn;
#[cfg(feature = "devtools")] pub mod preview;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[cfg_attr(not(any(feature = "tooling", feature = "devtools", test)), allow(dead_code, unused_imports))]
pub(crate) mod record;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)), allow(dead_code, unused_imports))]
pub(crate) mod virtual_desktop;
#[cfg(not(any(feature = "tooling", feature = "devtools", test)))] #[path = "tooling/lean_stubs.rs"] mod lean_stubs;
#[cfg(not(any(feature = "tooling", feature = "devtools", test)))] pub(crate) use lean_stubs::interaction;
#[cfg(not(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test)))] pub(crate) use lean_stubs::{record, virtual_desktop};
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
#[cfg(test)]
#[path = "tooling/app_id_tests.rs"]
mod app_id_tests;
#[cfg(all(test, not(all(target_arch = "wasm32", not(feature = "tooling")))))]
#[path = "tooling/args_tests.rs"]
mod args_tests;
#[cfg(all(test, target_arch = "wasm32", not(feature = "tooling")))]
mod wasm_args_tests {
    use std::sync::OnceLock;

    use super::app_args::{ExtraArgsGuard, extra_args_in, set_extra_args_in};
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
