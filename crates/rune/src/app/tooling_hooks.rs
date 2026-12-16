//! Lazy `OnceLock` hook table decoupling `crate::app` from `crate::tooling`.
//!
//! `app` modules (argument slots, `is_headless`, `run*` entry points, and `App::try_into_parts`)
//! call through [`ToolingHooks`] instead of reaching directly into `tooling`'s CLI flag parser,
//! help text, headless runner, or launch-timing helpers. While `app` and `tooling` live in the
//! same crate, the first call lazily invokes `crate::tooling::ensure_registered()`; once
//! `rune-devtools` splits out, the host crate calls [`register`] directly (or leaves the table
//! unregistered for lean builds).

use std::sync::OnceLock;

use super::Args;
#[cfg(all(
    any(not(target_arch = "wasm32"), feature = "tooling"),
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test),
))]
use super::HeadlessRun;

use super::start::StartError;
#[cfg(all(
    any(not(target_arch = "wasm32"), feature = "tooling"),
    any(feature = "tooling", all(debug_assertions, feature = "devtools"), test),
))]
use super::start::{RunScope, WITHOUT_TOOLING, WindowFactory};

/// Reuses one callback argument across a patched call and its startup fallback if the patched
/// body panics:
/// - `&mut T` reborrows for the patched attempt and hands the same mutable reference to the fallback;
/// - any `T: Clone` (`Copy` values, shared references, or owned `Clone` types such as
///   [`crate::FieldMenuRequest`]) clones for the patched attempt and moves the original into the
///   fallback on panic.
///
/// Inherent methods on `HotArg<&mut T>` take precedence over [`HotCloneArg`] via method
/// resolution, without `unsafe` or specialization.
#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
pub(crate) struct HotArg<T>(pub(crate) T);

#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
impl<'a, T: ?Sized> HotArg<&'a mut T> {
    #[inline(always)]
    pub(crate) fn attempt(&mut self) -> &mut T {
        self.0
    }

    #[inline(always)]
    pub(crate) fn fallback(self) -> &'a mut T {
        self.0
    }
}

#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
pub(crate) trait HotCloneArg {
    type Output;
    fn attempt(&mut self) -> Self::Output;
    fn fallback(self) -> Self::Output;
}

#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
impl<T: Clone> HotCloneArg for HotArg<T> {
    type Output = T;

    #[inline(always)]
    fn attempt(&mut self) -> T {
        self.0.clone()
    }

    #[inline(always)]
    fn fallback(self) -> T {
        self.0
    }
}

/// Binds arguments against `f`'s parameter types so `&mut` places (such as `self.state`)
/// reborrow automatically before wrapping each argument in [`HotArg`].
#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
#[inline(always)]
pub(crate) fn wrap_args_1<A0, R>(_: fn(A0) -> R, a0: A0) -> (HotArg<A0>,) {
    (HotArg(a0),)
}

#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
#[inline(always)]
pub(crate) fn wrap_args_2<A0, A1, R>(
    _: fn(A0, A1) -> R,
    a0: A0,
    a1: A1,
) -> (HotArg<A0>, HotArg<A1>) {
    (HotArg(a0), HotArg(a1))
}

#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
#[inline(always)]
pub(crate) fn wrap_args_3<A0, A1, A2, R>(
    _: fn(A0, A1, A2) -> R,
    a0: A0,
    a1: A1,
    a2: A2,
) -> (HotArg<A0>, HotArg<A1>, HotArg<A2>) {
    (HotArg(a0), HotArg(a1), HotArg(a2))
}

/// Calls `f` through the patch table; if the patched code panics, calls the startup `f` once
/// instead, as a panicking view renders the original. Side effects of the panicked call stay.
///
/// Each argument expression is evaluated once into a [`HotArg`] so owned non-`Copy` `Clone`
/// arguments (such as [`crate::FieldMenuRequest`]) work alongside `&mut T` and `Copy` arguments.
#[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
macro_rules! patched_or_original {
    ($what:literal, $f:expr, $a0:expr $(,)?) => {
        $crate::app::tooling_hooks::patched_or_original!(@invoke $what, $f, wrap_args_1, (a0), ($a0))
    };
    ($what:literal, $f:expr, $a0:expr, $a1:expr $(,)?) => {
        $crate::app::tooling_hooks::patched_or_original!(@invoke $what, $f, wrap_args_2, (a0, a1), ($a0, $a1))
    };
    ($what:literal, $f:expr, $a0:expr, $a1:expr, $a2:expr $(,)?) => {
        $crate::app::tooling_hooks::patched_or_original!(@invoke $what, $f, wrap_args_3, (a0, a1, a2), ($a0, $a1, $a2))
    };
    (@invoke $what:literal, $f:expr, $wrap:ident, ($($id:ident),+), ($($arg:expr),+)) => {{
        use $crate::app::tooling_hooks::HotCloneArg as _;
        $crate::app::tooling_hooks::HotArg(()).attempt();
        let f = $f;
        let ($(mut $id,)+) = $crate::app::tooling_hooks::$wrap(f, $($arg),+);
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            subsecond::HotFn::current(f).call(($($id.attempt(),)+))
        })) {
            Ok(value) => value,
            Err(_) => {
                eprintln!(concat!("rune-hot: patched ", $what, " panicked; calling the original"));
                f($($id.fallback()),+)
            }
        }
    }};
}

/// Direct call when hot-patching is disabled.
#[cfg(not(all(feature = "hot", not(target_arch = "wasm32"))))]
#[allow(unused_macros)]
macro_rules! patched_or_original {
    ($what:literal, $f:expr, $($arg:expr),+ $(,)?) => {
        ($f)($($arg),+)
    };
}

#[allow(unused_imports)]
pub(crate) use patched_or_original;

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

    #[cfg(all(
        not(target_arch = "wasm32"),
        any(feature = "tooling", feature = "devtools", test),
    ))]
    pub(crate) flush_interaction: fn(),

    #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
    pub(crate) hot_enabled: fn() -> bool,

    #[cfg(all(feature = "hot", not(target_arch = "wasm32")))]
    pub(crate) connect_hot_session: fn(&mut crate::runtime::RuntimeCore, crate::runtime::Waker),

    #[cfg(any(feature = "devtools", test))]
    pub(crate) playground_offered_by_env: fn() -> bool,
}

static HOOKS: OnceLock<ToolingHooks> = OnceLock::new();

/// Registers the tooling callback table. The first registration wins.
pub(crate) fn register(hooks: ToolingHooks) {
    HOOKS.get_or_init(|| hooks);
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

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn flush_interaction() {
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    if let Some(hooks) = get() {
        (hooks.flush_interaction)();
    }
}

#[cfg(feature = "hot")]
#[inline]
pub(crate) fn hot_enabled() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(hooks) = get() {
        return (hooks.hot_enabled)();
    }
    false
}

#[cfg(feature = "hot")]
#[inline]
pub(crate) fn connect_hot_session(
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

#[cfg(any(feature = "devtools", test))]
#[inline]
pub(crate) fn playground_offered_by_env() -> bool {
    get().is_some_and(|hooks| (hooks.playground_offered_by_env)())
}
