//! Lazy `OnceLock` hook table decoupling `crate::app` from `crate::tooling`.
//!
//! `app` modules (argument slots, `is_headless`, `run*` entry points, and `App::try_into_parts`)
//! call through [`ToolingHooks`] instead of reaching directly into `tooling`'s CLI flag parser,
//! help text, headless runner, or launch-timing helpers. While `app` and `tooling` live in the
//! same crate, the first call invokes the lazy initializer installed via [`register_bootstrap`]
//! (falling back to `crate::ensure_el_hooks()` on targets without a pre-main constructor); once
//! `rune-devtools` splits out, the facade crate installs that bootstrap or leaves the table
//! unregistered for lean builds.

use std::sync::OnceLock;

use crate::runtime::RuntimeCore;

use super::Args;
#[cfg(any(not(all(target_arch = "wasm32", not(feature = "tooling"))), feature = "devtools", test, feature = "test-hooks"))]
use super::args::Length;
use super::args::PreferPrefs;
#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
use super::{CaptureEncode, args::Shutter};
#[cfg(all(
    any(not(target_arch = "wasm32"), feature = "tooling"),
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"),
))]
use super::HeadlessRun;

use super::start::StartError;
#[cfg(all(
    any(not(target_arch = "wasm32"), feature = "tooling"),
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"),
))]
use super::start::{RunScope, WITHOUT_TOOLING, WindowFactory};

#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
#[allow(unused_imports)]
#[doc(hidden)] pub use crate::runtime::hot::{
    HotArg, HotCloneArg, patched_or_original, wrap_args_1, wrap_args_2, wrap_args_3,
};

/// Direct call when hot-patching is disabled.
#[cfg(not(all(feature = "hot", not(target_arch = "wasm32"))))]
#[macro_export]
#[doc(hidden)]
macro_rules! patched_or_original {
    ($what:literal, $f:expr, $($arg:expr),+ $(,)?) => {
        ($f)($($arg),+)
    };
}

#[cfg(not(all(feature = "hot", not(target_arch = "wasm32"))))]
#[allow(unused_imports)]
#[doc(hidden)] pub use crate::patched_or_original;

/// Non-generic callbacks supplied by `crate::tooling` (or a future `rune-devtools` crate).
#[doc(hidden)] pub struct ToolingHooks {
    #[cfg(all(
        not(target_arch = "wasm32"),
        any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "devtools"),
            test, feature = "test-hooks"
        )
    ))]
    #[doc(hidden)] pub parse_process_extra_args: fn(),

    #[cfg(all(
        not(target_arch = "wasm32"),
        any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "devtools"),
            test, feature = "test-hooks"
        )
    ))]
    #[doc(hidden)] pub is_process_headless: fn() -> bool,

    #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
    #[doc(hidden)] pub help_text: fn() -> &'static str,

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub parse_from: fn(Vec<String>) -> Args,

    #[doc(hidden)] pub try_parse_from: fn(Vec<String>) -> Result<(Args, Vec<String>), StartError>,
    #[doc(hidden)] pub try_parse_process_split: fn() -> Result<(Args, Vec<String>), StartError>,

    #[cfg(all(
        not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")),
        any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")
    ))]
    #[doc(hidden)] pub run_headless_app: fn(
        crate::AnyWindowSpec,
        Vec<crate::AnyWindowSpec>,
        bool,
        bool,
        Args,
        RunScope,
    ) -> Result<Option<&'static HeadlessRun>, StartError>,

    #[cfg(all(
        any(not(target_arch = "wasm32"), feature = "tooling"),
        any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")
    ))]
    #[doc(hidden)] pub run_headless_window_factory: fn(
        crate::RunOptions,
        crate::CpuFirst,
        Args,
        RunScope,
        WindowFactory,
    )
        -> Result<Option<&'static HeadlessRun>, StartError>,

    #[cfg(debug_assertions)]
    #[doc(hidden)] pub time_init: fn(&mut dyn FnMut()),

    #[cfg(all(
        not(target_arch = "wasm32"),
        any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"),
    ))]
    #[doc(hidden)] pub flush_interaction: fn(),

    #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
    #[doc(hidden)] pub hot_enabled: fn() -> bool,

    #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
    #[doc(hidden)] pub connect_hot_session: fn(&mut crate::runtime::RuntimeCore, crate::runtime::Waker),

    #[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
    #[doc(hidden)] pub playground_offered_by_env: fn() -> bool,

    #[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
    #[doc(hidden)] pub make_hdr_encoder: fn(&rune_gpu::Device, &rune_gpu::Queue, rune_gpu::TextureFormat, CaptureEncode) -> Box<dyn super::headless_stepper::HdrEncoder>,
    #[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
    #[doc(hidden)] pub decode_readback_to_srgb_rgba8: fn(Vec<u8>, rune_gpu::TextureFormat, bool) -> Vec<u8>,
    #[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
    #[doc(hidden)] pub encode_linear_rgb_to_u16: fn([f32; 3], CaptureEncode) -> [u16; 3],
}

static HOOKS: OnceLock<ToolingHooks> = OnceLock::new();
static BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

/// Registers the tooling callback table. The first registration wins.
#[doc(hidden)] pub fn register(hooks: ToolingHooks) {
    HOOKS.get_or_init(|| hooks);
}

/// Registers the lazy initializer invoked once on the first [`ToolingHooks`] lookup before
/// [`register`] has been called. The first registration wins.
#[doc(hidden)] pub fn register_bootstrap(boot: fn()) {
    BOOTSTRAP.set(boot).ok();
}

#[inline]
fn get() -> Option<&'static ToolingHooks> {
    if let Some(hooks) = HOOKS.get() {
        return Some(hooks);
    }
    register_default()
}

#[cold]
#[inline(never)]
fn register_default() -> Option<&'static ToolingHooks> {
    if BOOTSTRAP.get().is_none() {
        rune_runtime::runtime::host_hooks::ensure_el_hooks();
    }
    if let Some(boot) = BOOTSTRAP.get() {
        boot();
    }
    HOOKS.get()
}

#[cfg(not(target_arch = "wasm32"))]
fn process_argv() -> Vec<String> {
    std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

#[inline]
#[doc(hidden)] pub fn parse_process_extra_args() {
    #[cfg(target_arch = "wasm32")]
    {
        super::app_args::set_extra_args(Vec::new());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "devtools"),
            test, feature = "test-hooks"
        ))]
        if let Some(hooks) = get() {
            (hooks.parse_process_extra_args)();
            return;
        }
        super::app_args::set_extra_args(process_argv());
    }
}

#[inline]
#[doc(hidden)] pub fn is_process_headless() -> bool {
    #[cfg(all(
        not(target_arch = "wasm32"),
        any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "devtools"),
            test, feature = "test-hooks"
        )
    ))]
    if let Some(hooks) = get() {
        return (hooks.is_process_headless)();
    }
    false
}

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
#[inline]
#[doc(hidden)] pub fn help_text() -> &'static str {
    get().map_or("", |hooks| (hooks.help_text)())
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn parse_from(argv: Vec<String>) -> Args {
    if let Some(hooks) = get() {
        return (hooks.parse_from)(argv);
    }
    super::app_args::set_extra_args(argv);
    Args::defaults()
}

#[inline]
#[doc(hidden)] pub fn try_parse_from(argv: Vec<String>) -> Result<(Args, Vec<String>), StartError> {
    if let Some(hooks) = get() {
        return (hooks.try_parse_from)(argv);
    }
    Ok((Args::defaults(), argv))
}

#[inline]
#[doc(hidden)] pub fn try_parse_process_split() -> Result<(Args, Vec<String>), StartError> {
    if let Some(hooks) = get() {
        return (hooks.try_parse_process_split)();
    }
    #[cfg(target_arch = "wasm32")]
    {
        Ok((Args::defaults(), Vec::new()))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        Ok((Args::defaults(), process_argv()))
    }
}

#[cfg(all(
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")),
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")
))]
#[inline]
#[doc(hidden)] pub fn run_headless_app(
    main: crate::AnyWindowSpec,
    windows: Vec<crate::AnyWindowSpec>,
    accessory: bool,
    multi: bool,
    args: Args,
    scope: RunScope,
) -> Result<Option<&'static HeadlessRun>, StartError> {
    if let Some(hooks) = get() {
        return (hooks.run_headless_app)(main, windows, accessory, multi, args, scope);
    }
    Err(StartError::Window(WITHOUT_TOOLING.into()))
}

#[cfg(all(
    any(not(target_arch = "wasm32"), feature = "tooling"),
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"),
))]
#[inline]
#[doc(hidden)] pub fn run_headless_window_factory(
    options: crate::RunOptions,
    cpu_first: crate::CpuFirst,
    args: Args,
    scope: RunScope,
    factory: WindowFactory,
) -> Result<Option<&'static HeadlessRun>, StartError> {
    if let Some(hooks) = get() {
        return (hooks.run_headless_window_factory)(options, cpu_first, args, scope, factory);
    }
    Err(StartError::Window(WITHOUT_TOOLING.into()))
}

#[inline]
#[doc(hidden)] pub fn time_init<T>(f: impl FnOnce() -> T) -> T {
    #[cfg(debug_assertions)]
    {
        let mut f = Some(f);
        let mut out = None;
        if let Some(hooks) = get() {
            (hooks.time_init)(&mut || {
                out = Some(f.take().expect("time_init runs closure once")());
            });
            out.expect("time_init invoked closure")
        } else {
            f.take().expect("time_init runs closure once")()
        }
    }
    #[cfg(not(debug_assertions))]
    {
        f()
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)] pub fn flush_interaction() {
    #[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
    if let Some(hooks) = get() {
        (hooks.flush_interaction)();
    }
}

#[cfg(feature = "hot")]
#[inline]
#[doc(hidden)] pub fn hot_enabled() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(hooks) = get() {
        return (hooks.hot_enabled)();
    }
    false
}

#[cfg(feature = "hot")]
#[inline]
#[doc(hidden)] pub fn connect_hot_session(
    core: &mut crate::runtime::RuntimeCore,
    wake: crate::runtime::Waker,
) {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(hooks) = get() {
        (hooks.connect_hot_session)(core, wake);
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (core, wake);
}

#[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
#[inline]
#[doc(hidden)] pub fn playground_offered_by_env() -> bool {
    get().is_some_and(|hooks| (hooks.playground_offered_by_env)())
}

#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn make_hdr_encoder(device: &rune_gpu::Device, queue: &rune_gpu::Queue, format: rune_gpu::TextureFormat, encode: CaptureEncode) -> Option<Box<dyn super::headless_stepper::HdrEncoder>> {
    get().map(|h| (h.make_hdr_encoder)(device, queue, format, encode))
}

#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn decode_readback_to_srgb_rgba8(raw: Vec<u8>, format: rune_gpu::TextureFormat, premultiplied: bool) -> Vec<u8> {
    match get() {
        Some(h) => (h.decode_readback_to_srgb_rgba8)(raw, format, premultiplied),
        None => raw,
    }
}

#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn encode_linear_rgb_to_u16_fn() -> Option<fn([f32; 3], CaptureEncode) -> [u16; 3]> {
    get().map(|h| h.encode_linear_rgb_to_u16)
}

/// Type-erased callback used by `App::attach_playground` to attach a [`ErasedPlayground`] to a window.
#[doc(hidden)] pub type AttachPlayground<S> = fn(
    &mut crate::Runtime<S>,
    Option<ErasedPlayground<S>>,
    &crate::AppSpec<S>,
    Option<Option<String>>,
    Option<String>,
    bool,
) -> Result<(), String>;

/// Type-erased carrier for a window's storybook, given to
/// [`App::playground`](crate::App::playground).
///
/// Keeping this carrier here lets `crate::app` and `crate::window::spec` hold and attach a
/// playground without importing `crate::playground`; the concrete builder methods and live stage
/// runtime stay in `crate::playground`.
#[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
#[doc(hidden)]
pub struct ErasedPlayground<S: 'static> {
    inner: Box<dyn std::any::Any>,
    enabled: bool,
    shortcut: Option<rune_el::shortcuts::Shortcut>,
    attach: AttachPlayground<S>,
    attach_headless: fn(&mut crate::Runtime<S>, Self, &crate::AppSpec<S>),
    #[cfg_attr(
        not(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "devtools"),
            test, feature = "test-hooks"
        )),
        allow(dead_code)
    )]
    manifest: fn(Self, &crate::AppSpec<S>) -> rune_json::Value,
    _state: std::marker::PhantomData<fn(S) -> S>,
}

#[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
impl<S: 'static> ErasedPlayground<S> {
    #[inline]
    #[doc(hidden)] pub fn from_spec<T: 'static>(
        spec: T,
        enabled: bool,
        shortcut: Option<rune_el::shortcuts::Shortcut>,
        attach: AttachPlayground<S>,
        attach_headless: fn(&mut crate::Runtime<S>, Self, &crate::AppSpec<S>),
        manifest: fn(Self, &crate::AppSpec<S>) -> rune_json::Value,
    ) -> Self {
        Self {
            inner: Box::new(spec),
            enabled,
            shortcut,
            attach,
            attach_headless,
            manifest,
            _state: std::marker::PhantomData,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn raw_spec_mut<T: 'static>(&mut self) -> &mut T {
        let any: &mut dyn std::any::Any = &mut *self.inner;
        any.downcast_mut::<T>().expect("Playground spec type mismatch")
    }

    #[inline]
    #[doc(hidden)] pub fn into_parts<T: 'static>(self) -> (T, Option<rune_el::shortcuts::Shortcut>) {
        let spec = *self.inner.downcast::<T>().expect("Playground spec type mismatch");
        (spec, self.shortcut)
    }

    #[inline]
    #[doc(hidden)] pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    #[inline]
    #[doc(hidden)] pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
    }

    #[inline]
    #[doc(hidden)] pub fn shortcut_key(&self) -> Option<&rune_el::shortcuts::Shortcut> {
        self.shortcut.as_ref()
    }

    #[inline]
    #[doc(hidden)] pub fn set_shortcut(&mut self, shortcut: Option<rune_el::shortcuts::Shortcut>) {
        self.shortcut = shortcut;
    }

    #[inline]
    #[doc(hidden)] pub fn attach_fn(&self) -> AttachPlayground<S> {
        self.attach
    }

    #[inline]
    #[doc(hidden)] pub fn attach_headless(self, rt: &mut crate::Runtime<S>, spec: &crate::AppSpec<S>) {
        (self.attach_headless)(rt, self, spec);
    }

    #[cfg_attr(
        not(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "devtools"),
            test, feature = "test-hooks"
        )),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn into_manifest(self, spec: &crate::AppSpec<S>) -> rune_json::Value {
        (self.manifest)(self, spec)
    }
}

/// Uninhabited zero-sized placeholder for [`App`](crate::App)'s playground slot when `devtools` is
/// disabled.
#[cfg(not(any(feature = "devtools", test, feature = "test-hooks")))]
#[doc(hidden)]
pub struct ErasedPlayground<S: 'static>(std::convert::Infallible, std::marker::PhantomData<fn(S) -> S>);

#[cfg(not(any(feature = "devtools", test, feature = "test-hooks")))]
impl<S: 'static> ErasedPlayground<S> {
    #[cfg(all(debug_assertions, feature = "json"))]
    #[inline(always)]
    #[doc(hidden)] pub fn into_never<T>(self) -> T {
        match self.0 {}
    }

    #[allow(dead_code)]
    #[inline(always)]
    #[doc(hidden)] pub fn is_enabled(&self) -> bool {
        match self.0 {}
    }
}

#[cfg_attr(
    any(target_arch = "wasm32", target_os = "android", target_os = "ios"),
    allow(dead_code)
)]
fn apply_prefer(prefer: PreferPrefs, rt: &mut RuntimeCore) {
    if let Some(v) = prefer.reduce_motion {
        rt.set_system_reduced_motion(v);
    }
    if let Some(v) = prefer.reduce_transparency {
        rt.set_system_reduced_transparency(v);
    }
    if let Some(v) = prefer.increase_contrast {
        rt.set_system_increased_contrast(v);
    }
}

impl Args {
    /// Static metadata for every command-line flag Rune's tooling parser accepts in this build.
    ///
    /// Alias of [`crate::tooling::flags`].
    ///
    /// ```
    /// use rune::tooling::{Args, flags};
    ///
    /// assert_eq!(Args::flags(), flags());
    /// ```
    pub const fn flags() -> &'static [super::flags::FlagSpec] {
        super::flags::flags()
    }

    pub fn parse() -> Args {
        #[cfg(all(target_arch = "wasm32", not(feature = "tooling")))]
        {
            super::app_args::set_extra_args(Vec::new());
            Args::defaults()
        }
        #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
        {
            let (args, extra) = match self::try_parse_process_split() {
                Ok(value) => value,
                Err(StartError::Help) => {
                    eprintln!("{}", self::help_text());
                    super::exit_process(0, "--help")
                }
                Err(error) => super::die(&error.message()),
            };
            super::app_args::set_extra_args(extra);
            args
        }
    }

    /// Parses `argv` (without the program name); unrecognised arguments become `extra_args`.
    ///
    /// On `wasm32` builds without the `tooling` feature, no CLI flags are parsed: every argument
    /// is latched into `extra_args` unchanged and default `Args` are returned without linking the
    /// CLI flag table or help text.
    pub fn parse_from(argv: Vec<String>) -> Args {
        self::parse_from(argv)
    }

    /// Fallibly parses `argv` (without the program name), leaving `EXTRA` untouched.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn try_parse_from(argv: Vec<String>) -> Result<(Args, Vec<String>), StartError> {
        self::try_parse_from(argv)
    }

    #[cfg(any(not(all(target_arch = "wasm32", not(feature = "tooling"))), feature = "devtools", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn validate(&self) -> Result<(), &'static str> {
        if self.plan.as_ref().is_some_and(|p| p.as_os_str().is_empty()) {
            return Err("--plan needs a non-empty file path or - for stdin");
        }
        if self.plan.is_some() && (self.playground.is_some() || self.variant.is_some()) {
            return Err("--plan specifies story and variant per shot; drop --playground and --variant");
        }
        #[cfg(feature = "hot")]
        let plan_hot_conflict = self.snap_on_patch.is_some() || self.hot_control.is_some();
        #[cfg(not(feature = "hot"))]
        let plan_hot_conflict = false;
        if self.plan.is_some()
            && (self.snap.is_some() || self.video.is_some() || self.out.is_some() || self.strip.is_some()
                || self.tree.is_some() || self.trace.is_some() || self.html.is_some() || self.desktop.is_some()
                || self.script.is_some() || self.clip_out.is_some() || self.list_scenes || self.list_stories.is_some()
                || self.list_windows || self.first_pixels || self.frames.is_some() || self.duration.is_some()
                || self.until_idle.is_some() || self.max_duration.is_some() || self.at_mark.is_some() || self.start_mark.is_some()
                || self.native || self.realtime || self.inspect_socket.is_some() || self.shutter.is_some()
                || self.video_codec.is_some() || self.prores.is_some() || self.crf.is_some() || self.bitrate.is_some()
                || plan_hot_conflict)
        {
            return Err("--plan cannot be combined with single-run capture, script, or listing flags");
        }
        if self.plan.is_some() && self.theme.as_deref().is_some_and(|t| !matches!(t, "dark" | "light")) {
            return Err("--theme is dark or light");
        }
        if self.variant.is_some() && self.playground.is_none() { return Err("--variant needs --playground"); }
        if self.stage.is_some() && self.playground.is_none() && self.plan.is_none() { return Err("--stage needs --playground"); }
        if self.stage.is_some() && self.size.is_some() { return Err("--stage conflicts with --size"); }
        if self.stage.is_some_and(|(w, h)| !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0) {
            return Err("--stage must be finite and above zero");
        }
        if self.text_scale.is_some_and(|v| !v.is_finite() || v <= 0.0) {
            return Err("--text-scale must be finite and above zero");
        }
        let pixels = self.snap.is_some() || self.video.is_some() || self.out.is_some() || self.strip.is_some() || self.plan.is_some();
        let frame_range = self.frames.is_some() || self.duration.is_some() || self.until_idle.is_some() || self.max_duration.is_some();
        let crop_target = pixels || frame_range;
        if self.crop_key.is_some() && !crop_target { return Err("--crop KEY needs --snap, --video, --out, --strip or a frame range"); }
        if self.whole_window && !crop_target { return Err("--whole-window needs --snap, --video, --out, --strip or a frame range"); }
        if self.stage_only && (self.playground.is_none() || !crop_target) { return Err("--stage-only needs --playground and pixel output"); }
        if self.stage_only && self.whole_window { return Err("--stage-only conflicts with --whole-window"); }
        if !self.fps.is_finite() || !(1e-4..=100_000.0).contains(&self.fps) {
            return Err("--fps must be finite and in 1e-4..=100000");
        }
        if !self.start.is_finite() || self.start < 0.0 { return Err("--start must be finite and non-negative"); }
        if self.at.is_some_and(|t| !t.is_finite() || t < 0.0) { return Err("--at must be finite and non-negative"); }
        if let Some(Length::Seconds(d)) = self.duration && (!d.is_finite() || d <= 0.0) {
            return Err("--duration must be finite and above zero");
        }
        if self.shutter.is_some_and(|s| s.validate().is_err()) { return Err("--shutter expects N or N:ANGLE (samples in 1..=64, angle in (0, 360])"); }
        if self.video_fps.is_some_and(|v| !v.is_finite() || v <= 0.0) { return Err("--video-fps must be finite and above zero"); }
        if (self.seekable || self.video_fps.is_some()) && self.video.is_none() { return Err("--seekable and --video-fps need --video"); }
        if (self.video_codec.is_some() || self.prores.is_some() || self.crf.is_some() || self.bitrate.is_some()) && self.video.is_none() { return Err("--codec, --prores, --crf and --bitrate need --video"); }
        if self.crf.is_some() && self.bitrate.is_some() { return Err("--crf cannot be combined with --bitrate"); }
        if self.video_codec.is_some() && self.prores.is_some() { return Err("--codec cannot be combined with --prores"); }
        if self.until_idle.is_some_and(|v| !v.is_finite() || v < 0.0) { return Err("--until-idle must be finite and non-negative"); }
        if self.max_duration.is_some_and(|v| !v.is_finite() || v <= 0.0) { return Err("--max-duration must be finite and above zero"); }
        if self.native && (self.until_idle.is_some() || self.max_duration.is_some() || self.clip_out.is_some() || self.shutter.is_some()) { return Err("clip capture and shutter flags require a headless run"); }
        if self.desktop.is_some() && (self.crop_key.is_some() || self.stage_only || self.until_idle.is_some() || self.clip_out.is_some() || self.list_stories.is_some() || self.shutter.is_some()) { return Err("keyed crop, idle stop, clip metadata, shutter and story listing require a single-window capture; drop --desktop"); }
        let settle_target = pixels || self.tree.is_some() || self.frames.is_some();
        if self.settle && !settle_target { return Err("--settle needs --snap, --tree, --video, --out, --strip or --frames"); }
        if !self.tree_at.is_empty() && self.tree.is_none() { return Err("--tree-at needs --tree"); }
        if self.cpu_boot.is_some() && self.snap.is_none() { return Err("--cpu-boot needs --snap"); }
        if self.window_script.is_some() && self.headless() { return Err("--window-script replays in a real window: it does not combine with a headless run (--script, --snap, --tree, ...)"); }
        if self.inspect_background && self.inspect_socket.is_none() { return Err("--inspect-background requires --inspect-socket"); }
        if self.inspect_socket.as_ref().is_some_and(|p| p.as_os_str().is_empty()) { return Err("--inspect-socket needs a non-empty socket path"); }
        if self.inspect_socket.is_some() {
            #[cfg(feature = "hot")]
            let inspect_hot_conflict = self.snap_on_patch.is_some() || self.hot_control.is_some();
            #[cfg(not(feature = "hot"))]
            let inspect_hot_conflict = false;
            if self.realtime && self.native {
                return Err("--inspect-socket cannot combine --realtime with --native");
            }
            if self.duration == Some(Length::Auto) {
                return Err("--inspect-socket with --duration requires a numeric duration in seconds, not auto");
            }
            if self.desktop.is_some() {
                return Err("--inspect-socket cannot combine with --desktop backdrop capture (use --realtime --inspect-socket for multi-window headless inspect with cross-window input)");
            }
            if self.snap.is_some()
                || self.plan.is_some()
                || self.tree.is_some()
                || self.html.is_some()
                || (!self.native && (self.script.is_some() || self.trace.is_some() || self.frames.is_some() || self.out.is_some()))
                || self.video.is_some()
                || self.strip.is_some()
                || self.list_scenes
                || self.list_stories.is_some()
                || self.until_idle.is_some()
                || self.clip_out.is_some()
                || self.first_pixels
                || self.list_windows
                || self.shutter.is_some()
                || inspect_hot_conflict
            {
                return Err("--inspect-socket cannot combine with one-shot capture, script, export, or listing flags (use --realtime, --duration, or --max-duration for headless mode)");
            }
        }
        Ok(())
    }

    #[cfg_attr(
        any(target_arch = "wasm32", target_os = "android", target_os = "ios"),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn apply_accessibility_preferences(&self, rt: &mut RuntimeCore) {
        apply_prefer(self.prefer, rt);
        if let Some(scale) = self.text_scale {
            rt.set_system_text_scale(scale);
        }
    }

    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    #[cfg_attr(
        any(target_arch = "wasm32", not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn apply_accessibility_preferences_with(&self, fallback: &Args, rt: &mut RuntimeCore) {
        apply_prefer(self.prefer.merge(fallback.prefer), rt);
        if let Some(scale) = self.text_scale.or(fallback.text_scale) {
            rt.set_system_text_scale(scale);
        }
    }

    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    #[cfg_attr(
        any(target_arch = "wasm32", not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn video_rate(&self) -> f64 { self.video_fps.unwrap_or(self.fps) }

    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    #[cfg_attr(
        any(target_arch = "wasm32", not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn capture_crop_requested(&self) -> bool { self.crop_key.is_some() || self.stage_only }

    /// Whether `--inspect-socket` runs against an offscreen GPU headless host rather than a live
    /// OS window.
    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    #[cfg_attr(
        any(target_arch = "wasm32", not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn headless_inspect_socket(&self) -> bool {
        self.inspect_socket.is_some() && self.headless()
    }

    pub fn headless(&self) -> bool {
        #[cfg(feature = "hot")]
        if self.snap_on_patch.is_some() { return true; }
        self.snap.is_some()
            || self.plan.is_some()
            || self.tree.is_some()
            || self.html.is_some()
            || (!self.native
                && (self.script.is_some() || self.trace.is_some() || self.frames.is_some() || self.duration.is_some() || self.out.is_some()))
            || self.video.is_some()
            || self.strip.is_some()
            || self.list_scenes
            || self.list_stories.is_some()
            || self.until_idle.is_some()
            || self.max_duration.is_some()
            || self.clip_out.is_some()
            || self.first_pixels
            || self.list_windows
            || self.desktop.is_some()
            || (self.inspect_socket.is_some() && self.realtime && !self.native)
    }
}

#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
impl Shutter {
    /// Exact virtual timestamp (in seconds) for subframe `sample_index` (`0..self.samples`) of
    /// integer frame `frame_index` at `fps`, computed directly from integer indices for zero drift.
    #[cfg_attr(
        any(
            target_arch = "wasm32",
            not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"))
        ),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn sample_time(self, frame_index: u64, sample_index: u32, fps: f64) -> f64 {
        let offset =
            (f64::from(sample_index) + 0.5) / f64::from(self.samples) * self.exposure_fraction();
        (frame_index as f64 + offset) / fps
    }

    /// Exact virtual timestamp (in seconds) for subframe `sample_index` (`0..self.samples`)
    /// starting at nominal frame time `frame_start_s` at `fps`.
    #[cfg_attr(
        any(
            target_arch = "wasm32",
            not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"))
        ),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn sample_time_from(self, frame_start_s: f64, sample_index: u32, fps: f64) -> f64 {
        let offset =
            (f64::from(sample_index) + 0.5) / f64::from(self.samples) * self.exposure_fraction();
        frame_start_s + offset / fps
    }
}
