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
static APP_ID: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
static TREE_HOOK: std::sync::RwLock<Option<TreeHook>> = std::sync::RwLock::new(None);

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

pub(crate) fn write_tree_file(path: &std::path::Path, text: &str) {
    if let Some(parent) = path.parent() && !parent.as_os_str().is_empty() {
        std::fs::create_dir_all(parent).ok();
    }
    std::fs::write(path, text).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
}

/// The default application id windows report to the desktop (Wayland `app_id`, X11 `WM_CLASS`),
/// so compositors match them to the app's `.desktop` entry, icon and window rules. Call before
/// `run`. Override per window with [`App::app_id`](crate::App::app_id) or
/// [`WindowSpec::app_id`](crate::WindowSpec::app_id).
pub fn set_app_id(id: &'static str) {
    APP_ID.set(id).ok();
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn app_id() -> Option<&'static str> {
    APP_ID.get().copied()
}

/// Command-line arguments Rune didn't recognise, in order, for the app to interpret. Ready
/// before any window: called before `run` (to pick the file a window opens, say), it reads
/// Rune's flags from the process's arguments as `run` will, `--help` and a malformed flag
/// included. In a release build without Rune's `tooling` feature, Rune parses no process flags
/// and returns every argument untouched. The first read wins, so an app that passes `App::args`
/// reads this after `run` starts.
pub fn extra_args() -> &'static [String] {
    if EXTRA.get().is_none() { Args::parse(); }
    EXTRA.get().map_or(&[], |v| v.as_slice())
}

#[cfg_attr(not(any(target_os = "macos", target_os = "ios", test)), allow(dead_code))]
pub(crate) fn runtime_for<S: 'static>(spec: &AppSpec<S>, state: S, size: (f32, f32), env: Env, waker: Waker) -> Runtime<S> {
    runtime_for_configured(spec, state, size, env, waker, None)
}

pub(crate) fn runtime_for_configured<S: 'static>(
    spec: &AppSpec<S>,
    state: S,
    size: (f32, f32),
    env: Env,
    waker: Waker,
    config: Option<crate::app::RuntimeConfig<S>>,
) -> Runtime<S> {
    crate::marks::mark("text.begin");
    let text = TextSystem::for_window(spec.fonts, spec.families);
    crate::marks::mark("text.fonts");
    let mut rt = Runtime::with_text(state, spec.view, size, env, text);
    rt.poll = spec.poll;
    rt.on_key = spec.on_key;
    rt.motion.enable_motion_needs_cause();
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
        let ((), setup) = crate::with_scene_setup(|| {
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
        crate::marks::mark("app.setup.done");
    }
    rt
}

#[path = "tooling/args.rs"]
mod args;
#[path = "tooling/crop.rs"]
mod crop;
#[path = "tooling/eased_input.rs"]
mod eased_input;
pub(crate) use eased_input::step_resize;
#[path = "tooling/flags.rs"]
mod flags;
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
pub(crate) use args::*;
pub use headless::headless;
#[cfg(not(target_arch = "wasm32"))]
pub use perf_warn::launch::process_age;
pub(crate) use headless::*;
pub(crate) use key_names::{key_named, script_key_base, script_mods};
use script::parse_script;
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
    finish_start(run_window_factory(options, window_args(None, Args::parse), erase(factory)));
}

/// `run_windows_with`, returning an error instead of exiting when the event loop can't start
/// (no display over ssh or in CI, no Wayland or X11 server), fails, or no initial window can
/// be created.
pub fn try_run_windows_with<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(options: crate::RunOptions, factory: impl FnOnce(&[crate::Display]) -> I + 'static) -> Result<(), String> {
    run_window_factory(options, window_args(None, Args::parse), erase(factory)).map_err(StartError::message)
}

/// Run a window factory with explicit Rune arguments, without reading the host CLI.
/// Pass `[]` to isolate an embedding application's flags before display discovery.
pub fn run_windows_with_args<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(options: crate::RunOptions, args: impl IntoIterator<Item = String>, factory: impl FnOnce(&[crate::Display]) -> I + 'static) {
    finish_start(run_window_factory(options, window_args(Some(args.into_iter().collect()), Args::parse), erase(factory)));
}

/// `run_windows_with_args`, returning an error instead of exiting when the event loop can't
/// start, fails, or no initial window can be created.
pub fn try_run_windows_with_args<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(options: crate::RunOptions, args: impl IntoIterator<Item = String>, factory: impl FnOnce(&[crate::Display]) -> I + 'static) -> Result<(), String> {
    run_window_factory(options, window_args(Some(args.into_iter().collect()), Args::parse), erase(factory)).map_err(StartError::message)
}

/// What `run` says to a release build without the `tooling` feature asked for a headless run.
#[cfg(not(any(feature = "tooling", debug_assertions)))]
pub(crate) const WITHOUT_TOOLING: &str = "this build has no agent tooling (--snap, --tree, --script, --trace, --strip, --video, ...): \
    a release build has it with Rune's `tooling` feature (rune = { ..., features = [\"tooling\"] }); debug builds always do";

/// Distinguishes window startup errors (CLI exit 1) from headless tooling errors (CLI exit 2)
/// so fallible `try_run*` paths return `Err(String)` without terminating a test process while
/// CLI `run*` entry points keep their exit codes.
pub(crate) enum StartError {
    Window(String),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Headless(String),
}

impl StartError {
    pub(crate) fn message(self) -> String {
        match self {
            Self::Window(error) | Self::Headless(error) => error,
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

/// Like `started`, preserving exit code 2 for headless tooling failures.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn finish_start(result: Result<(), StartError>) {
    match result {
        Ok(()) => {}
        Err(StartError::Window(error)) => started(Err(error)),
        Err(StartError::Headless(error)) => die(&error),
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn finish_start(result: Result<(), StartError>) {
    started(result.map_err(StartError::message));
}

type Factory = Box<dyn FnOnce(&[crate::Display]) -> Vec<crate::AnyWindowSpec>>;

fn erase<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(factory: impl FnOnce(&[crate::Display]) -> I + 'static) -> Factory {
    Box::new(move |displays| factory(displays).into_iter().map(Into::into).collect())
}

pub(crate) fn window_args(args: Option<Vec<String>>, process: impl FnOnce() -> Args) -> Args {
    args.map_or_else(process, Args::parse_from)
}

fn run_window_factory(options: crate::RunOptions, args: Args, factory: Factory) -> Result<(), StartError> {
    if args.headless() {
        #[cfg(any(feature = "tooling", debug_assertions))]
        {
            crate::render::discard_prewarm();
            let _opened = OpenedGuard::new();
            let displays = desktop(&args, read_script(&args).as_ref()).displays();
            crate::window::displays::reset();
            crate::window::displays::remember(&displays);
            headless_window(factory(&displays), &displays, args, options)
        }
        #[cfg(not(any(feature = "tooling", debug_assertions)))]
        Err(StartError::Window(WITHOUT_TOOLING.into()))
    } else {
        crate::window::run_windows(factory, args, options).map_err(StartError::Window)
    }
}

/// Lists the windows, or renders the one `--window KEY` selects (the first by default) with its
/// own state. Windows that apps added with `App::window` or opened with `open_window` are
/// selectable too.
fn headless_window(windows: Vec<crate::AnyWindowSpec>, displays: &[crate::Display], args: Args, options: crate::RunOptions) -> Result<(), StartError> {
    let mut windows = crate::windows::flatten(windows);
    windows.extend(crate::windows::flatten(crate::windows::take_opened()));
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
        return crate::desktop::run(windows, static_index, args, options.accessory).map_err(StartError::Headless);
    }
    let Some(index) = static_index else {
        return run_headless_windows(windows, args, scale);
    };
    if windows.len() > 1
        && windows.iter().any(crate::AnyWindowSpec::is_shared)
        && args.html.is_none()
        && !args.list_scenes
    {
        return run_headless_windows_selected(windows, index, args, scale);
    }
    let mut window = windows.remove(index);
    let args = window.resolve_args(args);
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
    if let Some(name) = scene {
        let Some((_, f)) = spec.scenes.iter().find(|(n, _)| *n == name) else {
            let names: Vec<_> = spec.scenes.iter().map(|(n, _)| *n).collect();
            die(&format!("no scene {name:?}; scenes: {}", names.join(", ")));
        };
        f(&mut s);
    }
    s
}

// -------------------------------------------------------------------------------------------
// Scripts

#[derive(Clone, Debug)]
pub(crate) enum Pos {
    Xy(f32, f32),
    Key(String),
    /// Relative to the last pointer-down position.
    Rel(f32, f32),
    /// Eased fraction `0.0..=1.0` from the last pointer-down position toward the centre of
    /// `key`'s shown part, measured when the drag starts and cached in `drag_target`.
    Toward(String, f32),
}

#[derive(Clone, Debug)]
pub(crate) enum Kind {
    /// A named time with no input effect.
    Mark(String),
    /// Switch the active headless script window to the open window keyed by this string.
    SelectWindow(String),
    /// Waits in headless `--script` up to `wait_s` seconds until an element with `key` exists,
    /// pumping zero-dt frames with the clock stopped.
    AwaitKey { key: String, wait_s: f64 },
    Focus(bool),
    /// Focus the element keyed `key` (as `Tx::focus(key, ring)`), showing its focus ring when `ring`.
    FocusKey { key: String, ring: bool },
    /// The app reopened (macOS: its Dock icon clicked).
    Reopen,
    /// A system power or session-lock transition (`App::on_power`).
    Power(crate::PowerEvent),
    /// A user-initiated close request (`App::on_close_request`).
    CloseRequest,
    /// An OS-initiated application quit request (`App::on_quit_request` /
    /// `App::on_quit_request_with_reason`); `None` defaults to `QuitReason::User` and maps to
    /// `ScriptEvent::QuitRequest`.
    QuitRequest(Option<crate::QuitReason>),
    /// A link the system opened with the app (`App::on_open_url`).
    OpenUrl(String),
    /// Files the system opened with the app (`App::on_open_files`).
    OpenFiles(Vec<PathBuf>),
    Menu(String),
    /// Answers the open pop-up menu: an item's id, or `None` to dismiss it.
    PopupMenu(Option<String>),
    /// Answers the open file dialog: the chosen path, or `None` to cancel it.
    FileDialog(Option<PathBuf>),
    /// Answers the open file dialog with multiple chosen paths (`{"type": "file-dialog", "paths": [...]}`).
    FileDialogFiles(Vec<PathBuf>),
    Physical(crate::PhysicalInput),
    /// A registered global shortcut, delivered only to its handler.
    Shortcut(crate::Shortcut),
    Move,
    /// Relative mouse motion while pointer lock is held (`{"type": "pointer-motion", "dx": …, "dy": …}`).
    PointerMotion(f32, f32),
    Down,
    Up,
    SecondaryDown,
    SecondaryUp,
    /// The key and whether it is an auto-repeat.
    Key(KeyEvent, bool),
    /// A key press with its physical code (`{"type": "key", "code": …}`), as a native host sends it.
    PhysicalKey(crate::PhysicalInput, KeyEvent, Option<char>),
    Paste(crate::ClipboardContent),
    /// An input method's composition or commit.
    Ime(crate::Ime),
    /// A wheel delta (dx, dy) in points.
    Wheel(f32, f32),
    /// A release velocity (vx, vy) in points per second.
    Fling(f32, f32),
    /// A file drag from another app (`drag_files`, `drop_files`).
    Files(FileStep),
    /// `{"type": "wheel"}`: one delta with modifiers and a phase, at the pointer.
    WheelEvent(crate::WheelEvent),
    Magnify(crate::MagnifyEvent),
    Rotate(crate::RotateEvent),
    SmartMagnify,
    /// A button besides the primary and secondary (`"button": "middle"`).
    ButtonDown(crate::PointerButton),
    ButtonUp(crate::PointerButton),
    KeyUp(KeyEvent),
    /// A person dragging the window's corner, (dw, dh) from the size where (0, 0) started.
    Resize(f32, f32),
}

impl Kind {
    /// A press that later `Rel` positions are relative to.
    pub(crate) fn is_down(&self) -> bool { matches!(self, Kind::Down | Kind::SecondaryDown | Kind::ButtonDown(_)) }
    pub(crate) fn is_up(&self) -> bool { matches!(self, Kind::Up | Kind::SecondaryUp | Kind::ButtonUp(_)) }
    /// Without a position it lands where the pointer is, not at the last press.
    pub(crate) fn at_pointer(&self) -> bool {
        matches!(self, Kind::Wheel(..) | Kind::Fling(..) | Kind::WheelEvent(_) | Kind::Magnify(_) | Kind::Rotate(_) | Kind::SmartMagnify)
    }
}

/// Shared script input translation for both headless (`headless.rs`) and virtual-desktop
/// (`virtual_desktop`) hosts. `(x, y)` is in view points; scroll/wheel/fling deltas are in
/// window points and divided by `core.zoom()`, matching the desktop window host. Returns false
/// for orchestration-only kinds (`Mark`, `Reopen`, `OpenUrl`, `Shortcut`, `Menu`, `PopupMenu`,
/// `FileDialog`, `Resize`).
pub(crate) fn script_input(
    core: &mut crate::runtime::RuntimeCore,
    app: &mut dyn crate::runtime::AppDriver,
    kind: &Kind,
    (x, y): (f32, f32),
) -> bool {
    match kind {
        Kind::Focus(focused) => { core.window_focus(app, *focused); }
        Kind::FocusKey { key, ring } => core.script_focus_key(key.clone(), *ring),
        Kind::Move => core.pointer_move(app, x, y),
        Kind::PointerMotion(dx, dy) => core.pointer_motion(*dx, *dy),
        Kind::Down => core.pointer_down(app, x, y),
        Kind::Up => core.pointer_up(app, x, y),
        Kind::SecondaryDown => core.secondary_down(x, y),
        Kind::SecondaryUp => core.secondary_up(app, x, y),
        Kind::Key(k, false) => core.key(k.clone()),
        Kind::Key(k, true) => core.repeat_key(k.clone()),
        Kind::Physical(event) => core.physical_input(event.clone()),
        Kind::Paste(content) => core.paste_content(content.clone()),
        Kind::Ime(ime) => core.ime(ime.clone()),
        Kind::Wheel(dx, dy) => { let z = core.zoom(); wheel(core, (x, y), *dx / z, *dy / z); }
        Kind::Fling(vx, vy) => { let z = core.zoom(); fling(core, (x, y), *vx / z, *vy / z); }
        Kind::Files(step) => file_input(core, step, (x, y)),
        Kind::WheelEvent(ev) => {
            let z = core.zoom();
            let mut ev = ev.at(x, y);
            ev.dx /= z;
            ev.dy /= z;
            core.wheel_event(ev);
        }
        Kind::Magnify(ev) => core.magnify_event(ev.at(x, y)),
        Kind::Rotate(ev) => core.rotate_event(ev.at(x, y)),
        Kind::SmartMagnify => core.smart_magnify(x, y),
        Kind::ButtonDown(b) => core.button_down(app, x, y, *b),
        Kind::ButtonUp(b) => core.button_up(app, x, y, *b),
        Kind::KeyUp(k) => { core.key_up(app, k.clone()); }
        Kind::PhysicalKey(event, k, base) => core.physical_key_input(app, event.clone(), k.clone(), *base),
        Kind::Mark(_) | Kind::SelectWindow(_) | Kind::AwaitKey { .. } | Kind::Reopen | Kind::Power(_) | Kind::CloseRequest | Kind::QuitRequest(_) | Kind::OpenUrl(_) | Kind::OpenFiles(_) | Kind::Menu(_) | Kind::PopupMenu(_)
        | Kind::FileDialog(_) | Kind::FileDialogFiles(_) | Kind::Shortcut(_) | Kind::Resize(..) => return false,
    }
    true
}

/// Where a script event lands, in view points: a point over the view's zoom, the centre of the
/// shown part of an element found when the event runs (`RuntimeCore::find_shown`: an element no
/// part of which is shown is an error, not an event sent to a point nothing is drawn at), the
/// pointer for a wheel-like event without a point of its own, or an offset from the last press.
/// The headless host and `--window-script` both land events here.
pub(crate) fn script_point(
    rt: &RuntimeCore,
    e: &Ev,
    last_down: (f32, f32),
    drag_target: &mut Option<(f32, f32)>,
) -> Result<(f32, f32), String> {
    Ok(match &e.pos {
        // A script's points are the window's; the view's are over its zoom.
        Pos::Xy(x, y) => (*x / rt.zoom(), *y / rt.zoom()),
        Pos::Key(key) => rt.find_shown(key)?,
        Pos::Rel(_, _) if e.kind.at_pointer() => rt.pointer().unwrap_or((0.0, 0.0)),
        Pos::Rel(dx, dy) => (last_down.0 + dx, last_down.1 + dy),
        Pos::Toward(key, f) => {
            let target = match *drag_target {
                Some(target) => target,
                None => {
                    let measured = rt.find_shown(key)?;
                    *drag_target = Some(measured);
                    measured
                }
            };
            (last_down.0 + (target.0 - last_down.0) * *f, last_down.1 + (target.1 - last_down.1) * *f)
        }
    })
}

/// The `--window-script` file's events, parsed as `--script` parses its own. An unreadable or
/// unparsable file ends the process before any window opens.
pub(crate) fn read_window_script(args: &Args) -> Option<Vec<Ev>> {
    args.window_script.as_ref().map(|path| {
        let text = std::fs::read_to_string(path).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
        let value: Value = serde_json::from_str(&text).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
        load_script(&value)
    })
}

/// The canvas input of a script (`canvas_input.rs`) at window point (x, y); false for any
/// other kind.
#[cfg(test)]
pub(crate) fn canvas_input(
    core: &mut crate::runtime::RuntimeCore,
    app: &mut dyn crate::runtime::AppDriver,
    kind: &Kind,
    (x, y): (f32, f32),
) -> bool {
    match kind {
        Kind::WheelEvent(_) | Kind::Magnify(_) | Kind::Rotate(_) | Kind::SmartMagnify
        | Kind::ButtonDown(_) | Kind::ButtonUp(_) | Kind::KeyUp(_) | Kind::PhysicalKey(..) => {
            script_input(core, app, kind, (x, y))
        }
        _ => false,
    }
}

#[derive(Clone, Debug)]
pub(crate) enum FileStep {
    Hover(Vec<PathBuf>),
    Drop(Vec<PathBuf>),
    Leave,
}

/// A scripted wheel delta: vertical-only ones take the plain vertical path, unless an
/// `on_wheel` handler may take them.
pub(crate) fn wheel(rt: &mut RuntimeCore, (x, y): (f32, f32), dx: f32, dy: f32) {
    if dx == 0.0 && !rt.hears_wheel() { rt.wheel(x, y, dy) } else { rt.wheel_xy(x, y, dx, dy) }
}

fn script_phase(e: &Value) -> crate::GesturePhase {
    match e["phase"].as_str().unwrap_or("moved") {
        "began" => crate::GesturePhase::Began,
        "moved" => crate::GesturePhase::Moved,
        "ended" => crate::GesturePhase::Ended,
        other => die(&format!("unknown gesture phase {other}; use began, moved or ended")),
    }
}

/// A scripted release velocity: vertical-only ones take the plain vertical path.
pub(crate) fn fling(rt: &mut RuntimeCore, (x, y): (f32, f32), vx: f32, vy: f32) {
    if vx == 0.0 { rt.fling(x, y, vy) } else { rt.fling_xy(x, y, vx, vy) }
}

#[derive(Clone, Debug)]
pub(crate) struct Ev {
    pub t: f64,
    pub kind: Kind,
    pub pos: Pos,
}

impl Ev {
    /// The event as apps read it through `headless_run`.
    pub(crate) fn public(&self) -> TimedEvent {
        let at = || match &self.pos {
            Pos::Xy(x, y) => ScriptPoint::At(*x, *y),
            Pos::Key(key) => ScriptPoint::Element(key.clone()),
            Pos::Rel(dx, dy) => ScriptPoint::FromDown(*dx, *dy),
            Pos::Toward(key, _) => ScriptPoint::Toward(key.clone()),
        };
        let pointer = |action| ScriptEvent::Pointer { action, at: at() };
        let event = match &self.kind {
            Kind::Mark(name) => ScriptEvent::Mark(name.clone()),
            Kind::SelectWindow(key) => ScriptEvent::Window(key.clone()),
            Kind::AwaitKey { key, wait_s } => ScriptEvent::AwaitKey { key: key.clone(), wait_s: *wait_s },
            Kind::Focus(focused) => ScriptEvent::Focus(*focused),
            Kind::FocusKey { key, ring } => ScriptEvent::FocusKey { key: key.clone(), ring: *ring },
            Kind::Reopen => ScriptEvent::Reopen,
            Kind::Power(event) => ScriptEvent::Power(*event),
            Kind::CloseRequest => ScriptEvent::CloseRequest,
            Kind::QuitRequest(None) => ScriptEvent::QuitRequest,
            Kind::QuitRequest(Some(reason)) => ScriptEvent::QuitRequestWithReason(*reason),
            Kind::OpenUrl(url) => ScriptEvent::OpenUrl(url.clone()),
            Kind::OpenFiles(paths) => ScriptEvent::OpenFiles(paths.clone()),
            Kind::Menu(item) => ScriptEvent::Menu(item.clone()),
            Kind::PopupMenu(picked) => ScriptEvent::PopupMenu(picked.clone()),
            Kind::FileDialog(path) => ScriptEvent::FileDialog(path.clone()),
            Kind::FileDialogFiles(paths) => ScriptEvent::FileDialogFiles(paths.clone()),
            Kind::Physical(input) => ScriptEvent::Physical(input.clone()),
            Kind::Shortcut(chord) => ScriptEvent::Shortcut(chord.clone()),
            Kind::Move => pointer(PointerAction::Move),
            Kind::PointerMotion(dx, dy) => ScriptEvent::PointerMotion { dx: *dx, dy: *dy },
            Kind::Down => pointer(PointerAction::Down),
            Kind::Up => pointer(PointerAction::Up),
            Kind::SecondaryDown => pointer(PointerAction::SecondaryDown),
            Kind::SecondaryUp => pointer(PointerAction::SecondaryUp),
            Kind::Key(key, repeat) => ScriptEvent::Key { key: key.clone(), repeat: *repeat },
            Kind::PhysicalKey(event, key, _) => ScriptEvent::Key {
                key: key.clone(), repeat: matches!(event, crate::PhysicalInput::Key { repeat: true, .. }),
            },
            Kind::Paste(content) if content.is_rich() => ScriptEvent::PasteContent(content.clone()),
            Kind::Paste(content) => ScriptEvent::Paste(content.text().to_owned()),
            Kind::Ime(ime) => ScriptEvent::Ime(ime.clone()),
            Kind::Wheel(0.0, dy) => pointer(PointerAction::Scroll(*dy)),
            Kind::Wheel(dx, dy) => pointer(PointerAction::ScrollXy(*dx, *dy)),
            Kind::Fling(0.0, v) => pointer(PointerAction::Fling(*v)),
            Kind::Fling(vx, vy) => pointer(PointerAction::FlingXy(*vx, *vy)),
            Kind::Files(FileStep::Hover(paths)) => ScriptEvent::DragFiles { paths: paths.clone(), at: at() },
            Kind::Files(FileStep::Drop(paths)) => ScriptEvent::DropFiles { paths: paths.clone(), at: at() },
            Kind::Files(FileStep::Leave) => ScriptEvent::DragFilesLeave,
            Kind::WheelEvent(ev) => pointer(PointerAction::Wheel(*ev)),
            Kind::Magnify(ev) => pointer(PointerAction::Magnify(*ev)),
            Kind::Rotate(ev) => pointer(PointerAction::Rotate(*ev)),
            Kind::SmartMagnify => pointer(PointerAction::SmartMagnify),
            Kind::ButtonDown(b) => pointer(PointerAction::ButtonDown(*b)),
            Kind::ButtonUp(b) => pointer(PointerAction::ButtonUp(*b)),
            Kind::KeyUp(key) => ScriptEvent::KeyUp(key.clone()),
            Kind::Resize(dw, dh) => ScriptEvent::Resize { dw: *dw, dh: *dh },
        };
        TimedEvent { t: self.t, event }
    }
}

pub(crate) fn read_script(args: &Args) -> Option<Value> {
    args.script.as_ref().map(|path| {
        let text = std::fs::read_to_string(path).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
        serde_json::from_str(&text).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())))
    })
}

pub(crate) fn load_script(script: &Value) -> Vec<Ev> {
    let list = match script { Value::Object(o) => o.get("events").cloned().unwrap_or_else(|| json!([])), v => v.clone() };
    parse_script(list)
}

/// The script's displays and pointer, which headless `place()` resolves against. Without
/// scripted displays, a `--desktop` run has one display the size of its output: `--size`, else
/// the backdrop's pixels at `--scale`.
pub(crate) fn desktop(args: &Args, script: Option<&Value>) -> crate::desktop::displays::VirtualDesktop {
    let scale = f64::from(args.scale.unwrap_or(2.0));
    let size = args.desktop.as_ref().map(|path| match args.size {
        Some((w, h)) => (f64::from(w), f64::from(h)),
        None => {
            #[cfg(any(not(target_arch = "wasm32"), feature = "png"))]
            {
                let (w, h) = ::image::image_dimensions(path).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
                (f64::from(w) / scale, f64::from(h) / scale)
            }
            #[cfg(all(target_arch = "wasm32", not(feature = "png")))]
            {
                let _ = (path, scale);
                die("desktop backdrop images require native or the `png` feature")
            }
        }
    });
    crate::desktop::displays::VirtualDesktop::from_script_sized(script, scale, size).unwrap_or_else(|e| die(&e))
}

/// Feeds a script's file drag step to `rt`, at `at` in window points.
pub(crate) fn file_input(core: &mut crate::runtime::RuntimeCore, step: &FileStep, at: (f32, f32)) {
    match step {
        FileStep::Hover(paths) => core.drag_files(paths.clone(), Some(at)),
        FileStep::Drop(paths) => core.drop_files(paths.clone(), Some(at)),
        FileStep::Leave => core.drag_files_leave(),
    }
}

#[cfg(test)]
include!("tooling/parser_tests.rs");

pub(crate) mod headless_run;
pub(crate) mod interaction;
pub(crate) mod perf_warn;
pub(crate) mod record;
// Only headless runs use it; a release build without `tooling` keeps the module but not its callers.
#[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code, unused_imports))]
pub(crate) mod virtual_desktop;
#[cfg(test)]
pub(crate) mod test_alloc;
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
