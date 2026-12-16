//! Lazy `OnceLock` hook table decoupling `crate::app` from `crate::tooling`.
//!
//! `app` modules (argument slots, `is_headless`, `run*` entry points, and `App::try_into_parts`)
//! call through [`ToolingHooks`] instead of reaching directly into `tooling`'s CLI flag parser,
//! help text, headless runner, or launch-timing helpers. While `app` and `tooling` live in the
//! same crate, the first call lazily invokes `crate::tooling::ensure_registered()`; once
//! `rune-devtools` splits out, the host crate calls [`register`] directly (or leaves the table
//! unregistered for lean builds).

use std::sync::OnceLock;

use crate::tooling::Args;
#[cfg(all(
    any(not(target_arch = "wasm32"), feature = "tooling"),
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test),
))]
use crate::tooling::HeadlessRun;

use super::start::StartError;
#[cfg(all(
    any(not(target_arch = "wasm32"), feature = "tooling"),
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test),
))]
use super::start::{RunScope, WITHOUT_TOOLING, WindowFactory};

/// Non-generic callbacks supplied by `crate::tooling` (or a future `rune-devtools` crate).
pub(crate) struct ToolingHooks {
    #[cfg(all(
        not(target_arch = "wasm32"),
        any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "devtools"),
            test
        )
    ))]
    pub(crate) parse_process_extra_args: fn(),

    #[cfg(all(
        not(target_arch = "wasm32"),
        any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "devtools"),
            test
        )
    ))]
    pub(crate) is_process_headless: fn() -> bool,

    #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
    pub(crate) help_text: fn() -> &'static str,

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) parse_from: fn(Vec<String>) -> Args,

    pub(crate) try_parse_from: fn(Vec<String>) -> Result<(Args, Vec<String>), StartError>,
    pub(crate) try_parse_process_split: fn() -> Result<(Args, Vec<String>), StartError>,

    #[cfg(all(
        not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")),
        any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)
    ))]
    pub(crate) run_headless_app: fn(
        crate::AnyWindowSpec,
        Vec<crate::AnyWindowSpec>,
        bool,
        bool,
        Args,
        RunScope,
    ) -> Result<Option<&'static HeadlessRun>, StartError>,

    #[cfg(all(
        any(not(target_arch = "wasm32"), feature = "tooling"),
        any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)
    ))]
    pub(crate) run_headless_window_factory: fn(
        crate::RunOptions,
        crate::CpuFirst,
        Args,
        RunScope,
        WindowFactory,
    )
        -> Result<Option<&'static HeadlessRun>, StartError>,

    #[cfg(debug_assertions)]
    pub(crate) time_init: fn(&mut dyn FnMut()),
}

static HOOKS: OnceLock<ToolingHooks> = OnceLock::new();

/// Registers the tooling callback table. The first registration wins.
pub(crate) fn register(hooks: ToolingHooks) {
    HOOKS.set(hooks).ok();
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
    crate::tooling::ensure_registered();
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
pub(crate) fn parse_process_extra_args() {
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
            test
        ))]
        if let Some(hooks) = get() {
            (hooks.parse_process_extra_args)();
            return;
        }
        super::app_args::set_extra_args(process_argv());
    }
}

#[inline]
pub(crate) fn is_process_headless() -> bool {
    #[cfg(all(
        not(target_arch = "wasm32"),
        any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "devtools"),
            test
        )
    ))]
    if let Some(hooks) = get() {
        return (hooks.is_process_headless)();
    }
    false
}

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
#[inline]
pub(crate) fn help_text() -> &'static str {
    get().map_or("", |hooks| (hooks.help_text)())
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn parse_from(argv: Vec<String>) -> Args {
    if let Some(hooks) = get() {
        return (hooks.parse_from)(argv);
    }
    super::app_args::set_extra_args(argv);
    Args::defaults()
}

#[inline]
pub(crate) fn try_parse_from(argv: Vec<String>) -> Result<(Args, Vec<String>), StartError> {
    if let Some(hooks) = get() {
        return (hooks.try_parse_from)(argv);
    }
    Ok((Args::defaults(), argv))
}

#[inline]
pub(crate) fn try_parse_process_split() -> Result<(Args, Vec<String>), StartError> {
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
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test)
))]
#[inline]
pub(crate) fn run_headless_app(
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
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test),
))]
#[inline]
pub(crate) fn run_headless_window_factory(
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
pub(crate) fn time_init<T>(f: impl FnOnce() -> T) -> T {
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
