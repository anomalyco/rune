//! Agent tooling: headless deterministic rendering, synthetic input scripts, element-tree dumps,
//! motion-lint traces and frame strips. Same renderer as the window, fixed virtual clock.

#[cfg(any(
    not(all(target_arch = "wasm32", not(feature = "tooling"))),
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test, feature = "test-hooks",
))]
#[allow(unused_imports)] use std::path::PathBuf;

#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[allow(unused_imports)] use rune_json::Value;

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::edit::KeyEvent;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::el::El;
#[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", not(feature = "tooling")))))]
#[allow(unused_imports)] use crate::el::Tx;
#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::runtime::Env;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::runtime::{Cx, Runtime};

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
#[doc(hidden)] pub use crate::app::{
    ExtraArgsGuard, RunScope, StartError, app_id, apply_scene, die, finish_start,
    finish_try_start_report, resolve_scene, runtime_for_configured, set_process_extra_args,
    started, try_apply_scene, with_scene,
};
#[cfg(not(any(feature = "tooling", all(debug_assertions, feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks")))]
#[allow(unused_imports)]
#[doc(hidden)] pub use crate::app::WITHOUT_TOOLING;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)]
#[doc(hidden)] pub use crate::app::{finish_try_start, runtime_for, with_process_exit_allowed};

#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub type TreeHook = std::sync::Arc<dyn Fn(&mut Value) + Send + Sync>;

#[cfg(all(not(any(test, feature = "test-hooks")), any(feature = "json", target_arch = "wasm32")))]
#[doc(hidden)] pub static TREE_HOOK: std::sync::RwLock<Option<TreeHook>> = std::sync::RwLock::new(None);
#[cfg(any(test, feature = "test-hooks"))]
rune_core::tls::thread_local! { #[doc(hidden)] pub static TREE_HOOK: std::cell::RefCell<Option<TreeHook>> = const { std::cell::RefCell::new(None) }; }

/// Scopes headless runtime, audio, `headless_run()`, timing gate, and virtual display state to
/// the current thread, restoring every slot on drop (including during unwind).
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"))), allow(dead_code))]
#[must_use = "hold the guard for the duration of the scoped headless run"]
#[doc(hidden)] pub struct HeadlessScopeGuard {
    #[doc(hidden)] pub _runtime: rune_host::app::headless_run::HeadlessRuntimeGuard,
    #[doc(hidden)] pub run: headless_run::ScopedRunGuard,
    #[doc(hidden)] pub _gate: interaction::gate::HeadlessGateGuard,
    #[doc(hidden)] pub _displays: crate::window::displays::DisplaysGuard,
}

#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"))), allow(dead_code))]
impl HeadlessScopeGuard {
    #[doc(hidden)] pub fn enter() -> Self {
        Self {
            _runtime: rune_host::app::headless_run::HeadlessRuntimeGuard::enter(),
            run: headless_run::ScopedRunGuard::enter(),
            _gate: interaction::gate::HeadlessGateGuard::enter(),
            _displays: crate::window::displays::DisplaysGuard::enter(),
        }
    }

    #[doc(hidden)] pub fn report(&self) -> Option<&'static HeadlessRun> {
        self.run.report()
    }
}

#[cfg(all(not(target_arch = "wasm32"), debug_assertions, feature = "json", not(any(feature = "tooling", feature = "hot", feature = "devtools", test, feature = "test-hooks"))))]
#[allow(dead_code)]
#[doc(hidden)] pub struct HeadlessScopeGuard;
#[cfg(all(not(target_arch = "wasm32"), debug_assertions, feature = "json", not(any(feature = "tooling", feature = "hot", feature = "devtools", test, feature = "test-hooks"))))]
#[allow(dead_code)]
impl HeadlessScopeGuard { #[doc(hidden)] pub fn report(&self) -> Option<&'static HeadlessRun> { None } }

/// Registers a hook that runs on each element tree JSON (`--tree`, `--tree-at`, `--desktop --tree`)
/// right before it is written, so a host can attach its own state (such as app-managed focus) to
/// the dump. Calling this again replaces the previous hook.
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
pub fn set_tree_hook(f: impl Fn(&mut Value) + Send + Sync + 'static) { set_tree_hook_inner(std::sync::Arc::new(f)); }
#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
#[inline(never)]
#[doc(hidden)] pub fn set_tree_hook_inner(hook: TreeHook) {
    #[cfg(any(test, feature = "test-hooks"))] { TREE_HOOK.with(|slot| *slot.borrow_mut() = Some(hook)); }
    #[cfg(not(any(test, feature = "test-hooks")))] { *TREE_HOOK.write().unwrap_or_else(|e| e.into_inner()) = Some(hook); }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn clear_tree_hook() { TREE_HOOK.with(|slot| *slot.borrow_mut() = None); }

#[cfg(any(feature = "tooling", feature = "hot", all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"))), test, feature = "test-hooks"))]
#[allow(dead_code)]
#[doc(hidden)] pub fn apply_tree_hook(tree: &mut Value) {
    #[cfg(any(test, feature = "test-hooks"))] let hook = TREE_HOOK.with(|slot| slot.borrow().clone());
    #[cfg(not(any(test, feature = "test-hooks")))] let hook = TREE_HOOK.read().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(hook) = hook { hook(tree); }
}

/// Replaces non-finite `Value::Float` entries with `Value::Null` iteratively so
/// `rune_json::to_string_pretty` / `rune_json::to_vec_pretty` cannot fail on `NaN` or infinity
/// (for example values injected by a `set_tree_hook` callback), matching `Display`'s `null` encoding.
#[cfg(any(feature = "tooling", feature = "hot", all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"))), test, feature = "test-hooks"))]
#[allow(dead_code)]
#[doc(hidden)] pub fn sanitize_non_finite(root: &mut Value) {
    let mut stack = vec![root];
    while let Some(value) = stack.pop() {
        match value {
            Value::Float(f) => {
                if !f.is_finite() {
                    *value = Value::Null;
                }
            }
            Value::Array(items) => stack.extend(items.iter_mut()),
            Value::Object(entries) => stack.extend(entries.iter_mut().map(|(_, v)| v)),
            _ => {}
        }
    }
}

/// Output path for `--tree-at` entry `index`: `<stem>.<index>.json` when `base` ends with
/// `.json`, otherwise `<base>.<index>.json`.
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[doc(hidden)] pub fn tree_at_path(base: &std::path::Path, index: usize) -> PathBuf {
    if base.extension().is_some_and(|ext| ext == "json") {
        base.with_extension(format!("{index}.json"))
    } else {
        let mut s = base.as_os_str().to_os_string();
        s.push(format!(".{index}.json"));
        PathBuf::from(s)
    }
}

#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn try_write_tree_file(path: &std::path::Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() && !parent.as_os_str().is_empty() {
        std::fs::create_dir_all(parent).ok();
    }
    std::fs::write(path, text).map_err(|e| path_error(path, &e))
}

/// `"{path}: {err}"` for a failed file operation, outlined so callers' success paths stay small.
#[cfg(any(feature = "tooling", feature = "hot", all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"))), test, feature = "test-hooks"))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
#[cold] #[inline(never)]
#[doc(hidden)] pub fn path_error(path: &std::path::Path, err: &dyn std::fmt::Display) -> String {
    format!("{}: {err}", path.display())
}

#[cfg(any(feature = "tooling", feature = "hot", all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"))), test, feature = "test-hooks"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks")), allow(unused_imports))]
use {crate::edit::{Key, Mods}, crate::render::write_png, crate::runtime::RuntimeCore, rune_json::json};

#[path = "tooling/args.rs"] #[doc(hidden)] pub mod args;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))] #[path = "tooling/crop.rs"] #[doc(hidden)] pub mod crop;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))] #[doc(hidden)] pub mod discovery;
#[cfg(any(feature = "tooling", feature = "hot", all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"))), test, feature = "test-hooks"))] #[path = "tooling/eased_input.rs"] #[doc(hidden)] pub mod eased_input;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))] #[doc(hidden)] pub use eased_input::step_resize;
#[cfg(any(feature = "tooling", feature = "hot", all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"))), test, feature = "test-hooks"))] #[path = "tooling/events.rs"] #[doc(hidden)] pub mod events;
use crate::app::flags;
#[path = "tooling/headless.rs"] #[doc(hidden)] pub mod headless;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))] #[path = "tooling/loop_check.rs"] #[doc(hidden)] pub mod loop_check;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))] #[path = "tooling/html.rs"] #[doc(hidden)] pub mod html;
#[cfg(any(feature = "tooling", feature = "hot", all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"))), test, feature = "test-hooks"))] #[path = "tooling/key_names.rs"] #[doc(hidden)] pub mod key_names;
#[cfg(any(feature = "tooling", feature = "hot", all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"))), test, feature = "test-hooks"))] #[path = "tooling/script.rs"] #[doc(hidden)] pub mod script;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))] #[path = "tooling/strip.rs"] #[doc(hidden)] pub mod strip;
#[cfg(any(feature = "tooling", feature = "hot", all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"))), test, feature = "test-hooks"))] #[path = "tooling/trace.rs"] #[doc(hidden)] pub mod trace;

pub use crate::app::Args;
pub use flags::{FlagSpec, FlagValue, flags};
#[cfg(any(
    not(all(target_arch = "wasm32", not(feature = "tooling"))),
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test, feature = "test-hooks",
))]
#[doc(hidden)] pub use args::*;
#[cfg(any(feature = "tooling", feature = "hot", all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"))), test, feature = "test-hooks"))] #[doc(hidden)] pub use events::*;
pub use headless::{
    DEFAULT_SHUTTER_ANGLE, HeadlessPixelFormat, HeadlessStepper, HeadlessStepperConfig,
    LinearRgbaFrame, MAX_SHUTTER_SAMPLES, PassTimings, RenderPassTiming, RgbaFrame, Shutter,
    headless,
};
pub use perf_warn::launch::process_age;
#[doc(hidden)] pub use headless::*;
#[cfg(any(feature = "tooling", feature = "hot", all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"))), test, feature = "test-hooks"))] #[doc(hidden)] pub use key_names::{key_named, script_key_base, script_mods};
#[cfg(any(test, feature = "test-hooks"))] #[allow(unused_imports)] use script::parse_script;
#[cfg(any(feature = "tooling", feature = "hot", all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"))), test, feature = "test-hooks"))] #[doc(hidden)] pub use script::{try_parse_script, try_parse_script_bounded};
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))] #[doc(hidden)] pub use strip::*;
#[cfg(any(test, feature = "test-hooks"))] #[doc(hidden)] pub use trace::tree_json;
#[cfg(any(feature = "tooling", feature = "hot", all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"))), test, feature = "test-hooks"))] #[doc(hidden)] pub use trace::{FrameTiming, Trace, tree_json_core};

#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))] #[allow(unused_imports)] use trace::r2;

#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"),
))]
#[doc(hidden)] pub fn parse_process_extra_args() {
    let _ = Args::parse();
}

#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"),
))]
#[doc(hidden)] pub fn is_process_headless() -> bool {
    args::parse_process().headless()
}

#[cfg(debug_assertions)]
#[doc(hidden)] pub fn time_init(f: &mut dyn FnMut()) {
    perf_warn::launch::init(f);
}

#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
#[doc(hidden)] pub fn connect_hot_session(core: &mut crate::runtime::RuntimeCore, wake: crate::runtime::Waker) {
    core.frame.set_hot(crate::hot::Session::connect(wake));
}

#[cfg(all(
    not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
    any(
        feature = "tooling",
        feature = "devtools",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks",
    ),
))]
impl crate::overlay::headless::HeadlessDesktop for virtual_desktop::displays::VirtualDesktop {
    fn display_count(&self) -> usize {
        self.displays.len()
    }

    fn display_at(&self, idx: usize) -> crate::overlay::headless::HeadlessDisplay {
        let d = &self.displays[idx];
        crate::overlay::headless::HeadlessDisplay { id: d.id, frame: d.frame, primary: d.primary }
    }

    fn primary_display_id(&self) -> u32 {
        self.primary().id
    }

    fn pointer(&self) -> Option<(f64, f64)> {
        self.pointer
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", any(feature = "tooling", feature = "devtools"), not(any(test, feature = "test-hooks"))))]
struct NoopHdrEncoder;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", any(feature = "tooling", feature = "devtools"), not(any(test, feature = "test-hooks"))))]
impl crate::app::headless_stepper::HdrEncoder for NoopHdrEncoder {
    fn encode(&self, _: &rune_gpu::Device, _: &mut rune_gpu::CommandEncoder, _: &rune_gpu::TextureView, _: &rune_gpu::TextureView) {}
}

/// Lazily populates [`crate::app::tooling_hooks`] on first use by `crate::app`.
#[doc(hidden)] pub fn ensure_registered() {
    crate::app::tooling_hooks::register(crate::app::tooling_hooks::ToolingHooks {
        #[cfg(all(
            not(target_arch = "wasm32"),
            any(
                feature = "tooling",
                feature = "hot",
                all(debug_assertions, feature = "devtools"),
                test, feature = "test-hooks"
            ),
        ))]
        parse_process_extra_args,
        #[cfg(all(
            not(target_arch = "wasm32"),
            any(
                feature = "tooling",
                feature = "hot",
                all(debug_assertions, feature = "devtools"),
                test, feature = "test-hooks"
            ),
        ))]
        is_process_headless,
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
        #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
        help_text: || args::HELP.as_str(),
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "tooling", not(any(test, feature = "test-hooks"))))]
        help_text: || "",
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
        parse_from: args::parse_from,
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))))]
        parse_from: |argv| { set_extra_args(argv); Args::defaults() },
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
        try_parse_from: args::try_parse_from,
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))))]
        try_parse_from: |argv| Ok((Args::defaults(), argv)),
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
        try_parse_process_split: args::try_parse_process_split,
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))))]
        try_parse_process_split: || Ok((Args::defaults(), Vec::new())),
        #[cfg(all(
            not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")),
            any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"),
        ))]
        run_headless_app: headless::run_headless_app,
        #[cfg(all(
            not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))),
            any(not(target_arch = "wasm32"), feature = "tooling"),
            any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"),
        ))]
        run_headless_window_factory,
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "tooling", not(any(test, feature = "test-hooks"))))]
        run_headless_window_factory: |_, _, _, _, _| Err(StartError::Window(crate::app::WITHOUT_TOOLING.into())),
        #[cfg(debug_assertions)]
        time_init,
        #[cfg(all(
            not(target_arch = "wasm32"),
            any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"),
        ))]
        flush_interaction: interaction::flush,
        #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
        hot_enabled: crate::hot::enabled,
        #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
        connect_hot_session,
        #[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
        playground_offered_by_env: crate::playground::offered_by_env,
        #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))), any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")))]
        make_hdr_encoder: headless::make_hdr_encoder,
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", any(feature = "tooling", feature = "devtools"), not(any(test, feature = "test-hooks"))))]
        make_hdr_encoder: |_, _, _, _| Box::new(NoopHdrEncoder),
        #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))), any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks")))]
        decode_readback_to_srgb_rgba8: record::decode_readback_to_srgb_rgba8,
        #[cfg(any(all(target_arch = "wasm32", target_os = "unknown", any(feature = "tooling", feature = "devtools"), not(any(test, feature = "test-hooks"))), all(target_arch = "wasm32", feature = "devtools", not(any(feature = "tooling", feature = "hot", test, feature = "test-hooks")))))]
        decode_readback_to_srgb_rgba8: |raw, _, _| raw,
        #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))), any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks")))]
        encode_linear_rgb_to_u16: record::encode_linear_rgb_to_u16,
        #[cfg(any(all(target_arch = "wasm32", target_os = "unknown", any(feature = "tooling", feature = "devtools"), not(any(test, feature = "test-hooks"))), all(target_arch = "wasm32", feature = "devtools", not(any(feature = "tooling", feature = "hot", test, feature = "test-hooks")))))]
        encode_linear_rgb_to_u16: |_, _| [0; 3],
    });
}

#[cfg(all(
    not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
    any(debug_assertions, feature = "tooling", feature = "hot", feature = "devtools", test, feature = "test-hooks"),
))]
#[doc(hidden)] pub mod window_hooks;
#[cfg(all(
    not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
    any(debug_assertions, feature = "tooling", feature = "hot", feature = "devtools", test, feature = "test-hooks"),
))]
#[doc(hidden)] pub use window_hooks::ensure_window_hooks;

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn window_args(args: Option<Vec<String>>, process: impl FnOnce() -> Args) -> Args {
    args.map_or_else(process, Args::parse_from)
}

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))),
    any(not(target_arch = "wasm32"), feature = "tooling"),
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"),
))]
#[doc(hidden)] pub fn run_headless_window_factory(
    options: crate::RunOptions,
    cpu_first: crate::CpuFirst,
    args: Args,
    scope: RunScope,
    factory: crate::app::WindowFactory,
) -> Result<Option<&'static HeadlessRun>, StartError> {
    let _discard_prewarm = headless::DiscardPrewarmOnExit;
    let headless = enter_headless_scope(scope);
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
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), all(test, not(all(target_arch = "wasm32", target_os = "unknown"))), feature = "test-hooks"))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn headless_window(windows: Vec<crate::AnyWindowSpec>, displays: &[crate::Display], args: Args, options: crate::RunOptions, cpu_first: crate::CpuFirst) -> Result<(), StartError> {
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
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn try_desktop(args: &Args, script: Option<&Value>) -> Result<crate::desktop::displays::VirtualDesktop, String> {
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
#[cfg(all(feature = "png", any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks")))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn probe_image_dimensions(path: &std::path::Path) -> Result<(u32, u32), String> {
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


#[doc(hidden)] pub mod headless_run {
    #[allow(unused_imports)]
    #[doc(hidden)] pub use crate::app::headless_run::*;
}
#[cfg(any(feature = "tooling", feature = "hot", all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"))), test, feature = "test-hooks"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub mod inspect_socket;
#[cfg(all(target_arch = "wasm32", feature = "devtools", not(any(feature = "tooling", feature = "hot", test, feature = "test-hooks"))))]
#[doc(hidden)] pub use crate::devtools::inspect_socket;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub mod interaction;
#[doc(hidden)] pub mod perf_warn;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
#[cfg(any(
    not(target_arch = "wasm32"),
    debug_assertions,
    feature = "tooling",
    feature = "devtools",
    test, feature = "test-hooks",
))]
#[doc(hidden)] pub mod runtime_hooks;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
#[cfg(any(
    not(target_arch = "wasm32"),
    debug_assertions,
    feature = "tooling",
    feature = "devtools",
    test, feature = "test-hooks",
))]
#[doc(hidden)] pub use runtime_hooks::ensure_runtime_hooks;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "devtools"), test, feature = "test-hooks"))]
mod lean_runtime_hooks {
    use crate::runtime::tooling_hooks;

    #[cfg(debug_assertions)]
    struct NoopIdleMeter;
    #[cfg(debug_assertions)]
    impl tooling_hooks::IdleMeterBackend for NoopIdleMeter {
        fn polled(&mut self, changed: bool) -> bool { changed }
        fn begins(&mut self, _: bool, _: bool, _: bool) {}
        fn ends(&mut self, _: f64, _: bool, _: tooling_hooks::Drawn<'_>, _: &dyn Fn() -> Option<String>) {}
    }

    #[cfg(debug_assertions)]
    struct NoopCommitMeter;
    #[cfg(debug_assertions)]
    impl tooling_hooks::CommitMeterBackend for NoopCommitMeter {
        fn poll(&mut self) {}
        fn handler(&mut self, _: &'static str, _: Option<&str>, _: Option<&'static std::panic::Location<'static>>) {}
        fn read(&mut self, _: &str, _: Option<&'static std::panic::Location<'static>>) {}
        fn wants_noop_check(&self) -> bool { false }
        fn rebuild_done(&mut self, _: bool) {}
        fn frame_ends(&mut self, _: bool, _: bool, _: Option<&str>) {}
    }

    struct NoopInteractionTracker;
    impl tooling_hooks::InteractionTrackerBackend for NoopInteractionTracker {
        fn note(&mut self, action: &'static str, rank: u8, _: Option<&str>, _: Option<&str>, _: Option<&str>) -> tooling_hooks::InteractionNote {
            let empty = std::sync::Arc::<str>::from("");
            tooling_hooks::InteractionNote {
                route: tooling_hooks::InteractionName { hash: 0, text: std::sync::Arc::clone(&empty) },
                control: tooling_hooks::InteractionName { hash: 0, text: empty },
                action,
                rank,
            }
        }
        fn frame_begins(&mut self, _: bool, _: usize, _: tooling_hooks::RebuiltSubtreesFn<'_>) {}
        fn ran(&mut self, _: tooling_hooks::InteractionNote, _: Option<crate::time::Instant>, _: crate::time::Instant, _: std::time::Duration) {}
        fn set_reused(&mut self, _: &mut dyn Iterator<Item = (usize, usize)>) {}
        fn committed(&mut self, _: u16) {}
        fn built_and_send(&mut self, _: u32, _: usize) {}
        fn finish_and_send(&mut self, _: crate::time::Instant, _: Option<crate::time::Instant>, _: usize, _: tooling_hooks::RebuiltSubtreesFn<'_>) {}
        fn flush_and_send(&mut self, _: usize, _: tooling_hooks::RebuiltSubtreesFn<'_>) {}
        fn as_any_mut(&mut self) -> &mut dyn std::any::Any { self }
    }

    #[cfg(debug_assertions)]
    fn default_stall_end(_: tooling_hooks::StallStamp, _: &mut dyn FnMut() -> (String, String)) {}
    #[cfg(debug_assertions)]
    fn default_idle_meter() -> Box<dyn tooling_hooks::IdleMeterBackend> { Box::new(NoopIdleMeter) }
    #[cfg(debug_assertions)]
    fn default_commit_meter() -> Box<dyn tooling_hooks::CommitMeterBackend> { Box::new(NoopCommitMeter) }
    fn default_interaction_tracker() -> Box<dyn tooling_hooks::InteractionTrackerBackend> { Box::new(NoopInteractionTracker) }
    #[cfg(feature = "hot")]
    fn default_hot_original_only(f: &mut dyn FnMut()) { f() }

    /// No-op baseline for [`tooling_hooks::RuntimeToolingHooks`] so browser `wasm32` overrides
    /// only `is_playground_stage` without rooting `runtime_hooks` desktop backends.
    #[doc(hidden)]
    pub const DEFAULT_RUNTIME_TOOLING_HOOKS: tooling_hooks::RuntimeToolingHooks = tooling_hooks::RuntimeToolingHooks {
        #[cfg(not(target_arch = "wasm32"))] budget_on: || false,
        #[cfg(not(target_arch = "wasm32"))] budget_add: |_, _| {},
        #[cfg(not(target_arch = "wasm32"))] budget_commit_start: || None,
        #[cfg(not(target_arch = "wasm32"))] budget_commit_end: |_, _, _| {},
        #[cfg(not(target_arch = "wasm32"))] process_age: || None,
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] dev_tooling_enabled: || false,
        #[cfg(debug_assertions)] perf_warn_warm: || {},
        #[cfg(debug_assertions)] perf_warn_enabled: || false,
        #[cfg(all(debug_assertions, not(target_arch = "wasm32")))] record_first_view: |_| {},
        #[cfg(debug_assertions)] live_text_ignored: |_, _| {},
        #[cfg(debug_assertions)] overbuilt: |_, _, _, _| {},
        #[cfg(debug_assertions)] virtual_remount_fallback: |_, _| {},
        #[cfg(debug_assertions)] scroll_spill: |_, _, _, _, _, _| {},
        #[cfg(debug_assertions)] virtual_list_feature_disabled: |_, _, _| {},
        #[cfg(debug_assertions)] retained_paint_caret_blink_fallback: || {},
        #[cfg(debug_assertions)] poll_round_cap: |_| {},
        #[cfg(debug_assertions)] handler_site: |name, path| format!("{name} {path}"),
        #[cfg(debug_assertions)] stall_start: || None,
        #[cfg(debug_assertions)] stall_end: default_stall_end,
        #[cfg(debug_assertions)] stall_end_named: |_, _| {},
        #[cfg(debug_assertions)] new_idle_meter: default_idle_meter,
        #[cfg(debug_assertions)] new_commit_meter: default_commit_meter,
        interaction_on: || false,
        interaction_active: || false,
        interaction_add: |_, _| {},
        new_interaction_tracker: default_interaction_tracker,
        is_playground_stage: |_| false,
        #[cfg(feature = "hot")] hot_original_only: default_hot_original_only,
        #[cfg(all(feature = "hot", not(target_arch = "wasm32")))] hot_originals_only: || false,
    };

    /// Minimal [`tooling_hooks::RuntimeToolingHooks`] for browser `wasm32`: preserves
    /// `is_playground_stage` for Playground focus, scripted keys, and stage paging while omitting
    /// `runtime_hooks` (`perf_warn`, `interaction`, and `hot` desktop backends).
    #[doc(hidden)]
    pub fn lean_browser_runtime_hooks() -> tooling_hooks::RuntimeToolingHooks {
        tooling_hooks::RuntimeToolingHooks {
            is_playground_stage: crate::playground::is_stage,
            ..DEFAULT_RUNTIME_TOOLING_HOOKS
        }
    }
}
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "devtools"), test, feature = "test-hooks"))]
#[allow(unused_imports)]
#[doc(hidden)] pub use lean_runtime_hooks::{DEFAULT_RUNTIME_TOOLING_HOOKS, lean_browser_runtime_hooks};
// Browser `wasm32` entry point: installs `lean_browser_runtime_hooks` when `devtools` is enabled;
// empty stub otherwise so `rune --tests` on `wasm32` (without `test-hooks`) resolves the symbol.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "devtools", not(any(test, feature = "test-hooks"))))]
#[inline]
#[doc(hidden)] pub fn ensure_runtime_hooks() {
    crate::runtime::tooling_hooks::register(lean_browser_runtime_hooks());
}
#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(any(feature = "devtools", test, feature = "test-hooks"))))]
#[inline]
#[doc(hidden)] pub fn ensure_runtime_hooks() {}
#[cfg(all(
    any(target_os = "android", target_os = "ios"),
    any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks",
    ),
))]
#[doc(hidden)] pub use runtime_hooks::ensure_mobile_inspect_hooks;
#[cfg(all(feature = "devtools", any(not(target_arch = "wasm32"), feature = "tooling", feature = "hot", test, feature = "test-hooks")))] pub mod preview;
#[cfg(any(feature = "tooling", feature = "hot", all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"))), test, feature = "test-hooks"))]
#[cfg_attr(not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")), allow(dead_code, unused_imports))]
#[doc(hidden)] pub mod record;
#[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code, unused_imports))]
#[doc(hidden)] pub mod virtual_desktop;
#[cfg(not(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks")))] #[path = "tooling/lean_stubs.rs"] #[doc(hidden)] pub mod lean_stubs;
#[cfg(all(
    not(target_arch = "wasm32"),
    not(any(feature = "tooling", feature = "hot", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks")),
))]
#[doc(hidden)] pub use lean_stubs::record;
#[cfg(not(any(feature = "tooling", feature = "hot", all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"))), test, feature = "test-hooks")))] #[doc(hidden)] pub use lean_stubs::virtual_desktop;
#[cfg(all(not(target_arch = "wasm32"), debug_assertions, feature = "json", not(any(feature = "tooling", feature = "hot", feature = "devtools", test, feature = "test-hooks"))))]
#[allow(dead_code)]
#[doc(hidden)] pub mod virtual_desktop {
    #[doc(hidden)] pub use super::lean_stubs::virtual_desktop::{Member, displays};
    #[doc(hidden)] pub struct Window;
    impl Member for Window {}
    impl Window {
        #[doc(hidden)] pub fn try_new<S: 'static>(_: crate::WindowSpec<S>, _: Option<crate::WindowHandle>, _: &super::Args, _: bool, _: bool, _: f32) -> Result<Self, super::StartError> { Err(super::StartError::Window(super::WITHOUT_TOOLING.into())) }
        #[doc(hidden)] pub fn new_shared<S: 'static>(_: crate::SharedWindowSpec<S>, _: std::rc::Rc<crate::runtime::SharedState<S>>, _: crate::WindowHandle, _: &super::Args, _: bool, _: f32) -> Self { Self }
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub struct DesktopOverlay;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] impl Member for DesktopOverlay {}
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] impl DesktopOverlay {
        #[doc(hidden)] pub fn try_new(_: crate::overlay::OverlayHost, _: &super::Args, _: bool, _: f32) -> Result<Self, super::StartError> { Err(super::StartError::Window(super::WITHOUT_TOOLING.into())) }
    }
}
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
