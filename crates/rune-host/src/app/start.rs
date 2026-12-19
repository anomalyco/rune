//! Process startup entry points (`run*`, `try_run_windows*`), [`StartError`], [`RunScope`], and
//! process-exit helpers.

use crate::compose::Compositor;

use super::app_args::{ExtraArgsGuard, set_process_extra_args};
use super::tooling_hooks;
use super::{App, AppSpec, Args, HeadlessRun};

/// Whether a run latches process-wide CLI/headless state (`App::run`, `run_windows*`) or scopes
/// it to the calling thread via RAII guards (`App::try_run`, `try_run_windows*`).
#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub enum RunScope {
    Process,
    Scoped,
}

/// Opens the app's window and quits when it closes (`App` for other lifetimes), or renders
/// headless for the tooling arguments.
pub fn run<S: 'static>(spec: AppSpec<S>) {
    App::new(spec).run();
}

/// `run` with a compositor drawing every frame (see `compose`); `App::compositor` for other lifetimes.
pub fn run_with<S: 'static>(spec: AppSpec<S>, compositor: impl Compositor<S>) {
    App::new(spec).compositor(compositor).run();
}

/// Create independent windows from a display-aware factory. Headless tools invoke the same
/// factory with one virtual display and select one retained tree using `--window KEY`.
/// Windows may have different state types: return `AnyWindowSpec`s (`WindowSpec::boxed`).
pub fn run_windows<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(
    factory: impl FnOnce(&[crate::Display]) -> I + 'static,
) {
    run_windows_with(crate::RunOptions::default(), factory);
}

/// Run a window factory with process-level options, such as macOS accessory activation.
pub fn run_windows_with<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(
    options: crate::RunOptions,
    factory: impl FnOnce(&[crate::Display]) -> I + 'static,
) {
    run_windows_with_cpu_first(options, crate::CpuFirst::Auto, factory);
}

/// Like [`run_windows_with`], with an explicit [`CpuFirst`](crate::CpuFirst) macOS prewarm hint
/// applied before the window factory runs.
///
/// Setting `CpuFirst::Only` skips spawning background Metal `prewarm_gpu()` when every window
/// opens on the CPU renderer. Ignored on non-macOS targets; `RUNE_CPU_FIRST` still takes
/// precedence over `cpu_first`. Callers must also set [`App::cpu_first`](crate::App::cpu_first) or
/// [`WindowSpec::cpu_first`](crate::WindowSpec::cpu_first) on the returned windows.
pub fn run_windows_with_cpu_first<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(
    options: crate::RunOptions,
    cpu_first: crate::CpuFirst,
    factory: impl FnOnce(&[crate::Display]) -> I + 'static,
) {
    finish_start(
        run_window_factory_args(options, cpu_first, None, RunScope::Process, erase(factory))
            .map(|_| ()),
    );
}

/// `run_windows_with`, returning an error instead of exiting when CLI/tooling parsing fails, the
/// event loop can't start (no display over ssh or in CI, no Wayland or X11 server), fails, or no
/// initial window can be created. `--help` prints help and returns `Ok(())`.
pub fn try_run_windows_with<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(
    options: crate::RunOptions,
    factory: impl FnOnce(&[crate::Display]) -> I + 'static,
) -> Result<(), String> {
    try_run_windows_with_report(options, factory).map(|_| ())
}

/// Like [`try_run_windows_with`], with an explicit [`CpuFirst`](crate::CpuFirst) macOS prewarm
/// hint applied before the window factory runs.
///
/// Setting `CpuFirst::Only` skips spawning background Metal `prewarm_gpu()` when every window
/// opens on the CPU renderer. Ignored on non-macOS targets; `RUNE_CPU_FIRST` still takes
/// precedence over `cpu_first`. Callers must also set [`App::cpu_first`](crate::App::cpu_first) or
/// [`WindowSpec::cpu_first`](crate::WindowSpec::cpu_first) on the returned windows.
pub fn try_run_windows_with_cpu_first<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(
    options: crate::RunOptions,
    cpu_first: crate::CpuFirst,
    factory: impl FnOnce(&[crate::Display]) -> I + 'static,
) -> Result<(), String> {
    finish_try_start_report(run_window_factory_args(
        options,
        cpu_first,
        None,
        RunScope::Scoped,
        erase(factory),
    ))
    .map(|_| ())
}

/// [`try_run_windows_with`], also returning the completed [`HeadlessRun`] report when this call
/// ran headlessly and published one (`None` for windowed runs, `--help`, `--html`, or `--list-*`).
/// Keeps [`headless_run`](fn@super::headless_run) scoped to the call and restores the
/// previous slot on return or unwind.
pub fn try_run_windows_with_report<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(
    options: crate::RunOptions,
    factory: impl FnOnce(&[crate::Display]) -> I + 'static,
) -> Result<Option<&'static HeadlessRun>, String> {
    finish_try_start_report(run_window_factory_args(
        options,
        crate::CpuFirst::Auto,
        None,
        RunScope::Scoped,
        erase(factory),
    ))
}

/// Run a window factory with explicit Rune arguments, without reading the host CLI.
/// Pass `[]` to isolate an embedding application's flags before display discovery.
pub fn run_windows_with_args<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(
    options: crate::RunOptions,
    args: impl IntoIterator<Item = String>,
    factory: impl FnOnce(&[crate::Display]) -> I + 'static,
) {
    finish_start(
        run_window_factory_args(
            options,
            crate::CpuFirst::Auto,
            Some(args.into_iter().collect()),
            RunScope::Process,
            erase(factory),
        )
        .map(|_| ()),
    );
}

/// `run_windows_with_args`, returning an error instead of exiting when CLI/tooling parsing fails,
/// the event loop can't start, fails, or no initial window can be created. `--help` prints help
/// and returns `Ok(())`.
pub fn try_run_windows_with_args<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(
    options: crate::RunOptions,
    args: impl IntoIterator<Item = String>,
    factory: impl FnOnce(&[crate::Display]) -> I + 'static,
) -> Result<(), String> {
    try_run_windows_with_args_report(options, args, factory).map(|_| ())
}

/// [`try_run_windows_with_args`], also returning the completed [`HeadlessRun`] report when this
/// call ran headlessly and published one (`None` for windowed runs, `--help`, `--html`, or
/// `--list-*`). Keeps [`headless_run`](fn@super::headless_run) scoped to the call and
/// restores the previous slot on return or unwind.
pub fn try_run_windows_with_args_report<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(
    options: crate::RunOptions,
    args: impl IntoIterator<Item = String>,
    factory: impl FnOnce(&[crate::Display]) -> I + 'static,
) -> Result<Option<&'static HeadlessRun>, String> {
    finish_try_start_report(run_window_factory_args(
        options,
        crate::CpuFirst::Auto,
        Some(args.into_iter().collect()),
        RunScope::Scoped,
        erase(factory),
    ))
}

/// What `run` says to a build without agent tooling asked for a headless run.
#[doc(hidden)] pub const WITHOUT_TOOLING: &str = "this build has no agent tooling (--snap, --tree, --script, --trace, --strip, --video, ...): \
    enable Rune's `tooling` feature (rune = { ..., features = [\"tooling\"] }); debug builds include it when the default `devtools` feature is enabled";

/// Distinguishes window startup errors (CLI exit 1), CLI/scene/headless tooling errors (CLI exit
/// 2), failed post-run checks (CLI exit 3), and `--help` (CLI exit 0) so fallible `try_run*` paths
/// return `Result<(), String>` without terminating a test process while CLI `run*` entry points
/// keep their exact exit codes and output.
#[derive(Debug)]
#[doc(hidden)] pub enum StartError {
    Window(String),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Headless(String),
    #[cfg_attr(
        any(
            target_arch = "wasm32",
            not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"))
        ),
        allow(dead_code)
    )]
    CheckFailed(String),
    #[cfg_attr(
        all(target_arch = "wasm32", not(feature = "tooling")),
        allow(dead_code)
    )]
    Help,
}

impl StartError {
    #[doc(hidden)] pub fn message(self) -> String {
        match self {
            Self::Window(error) | Self::Headless(error) | Self::CheckFailed(error) => error,
            Self::Help => String::new(),
        }
    }
}

/// Reports a failed startup and exits the process on native targets. wasm32 has no process
/// exit, so there it panics.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn started(result: Result<(), String>) {
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub fn started(result: Result<(), String>) {
    if let Err(error) = result {
        panic!("{error}");
    }
}

/// Like `started`, preserving exit codes 0 (`--help`), 2 (CLI/tooling), and 3 (check summary).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn finish_start(result: Result<(), StartError>) {
    match result {
        Ok(()) => {}
        Err(StartError::Help) => {
            eprintln!("{}", tooling_hooks::help_text());
            std::process::exit(0);
        }
        Err(StartError::Window(error)) => started(Err(error)),
        Err(StartError::Headless(error)) => die(&error),
        Err(StartError::CheckFailed(_)) => std::process::exit(3),
    }
}

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub fn finish_start(result: Result<(), StartError>) {
    match result {
        Ok(()) => {}
        #[cfg(feature = "tooling")]
        Err(StartError::Help) => eprintln!("{}", tooling_hooks::help_text()),
        #[cfg(not(feature = "tooling"))]
        Err(StartError::Help) => {}
        Err(error) => started(Err(error.message())),
    }
}

/// Resolves a fallible `try_run*` outcome without exiting the process.
#[cfg(any(test, feature = "test-hooks"))]
#[cfg_attr(
    any(target_arch = "wasm32", target_os = "android", target_os = "ios"),
    allow(dead_code)
)]
#[doc(hidden)] pub fn finish_try_start(result: Result<(), StartError>) -> Result<(), String> {
    finish_try_start_report(result.map(|()| None)).map(|_| ())
}

/// Resolves a fallible `try_run*_report` outcome without exiting the process, returning `Ok(None)`
/// for `--help`.
#[doc(hidden)] pub fn finish_try_start_report(
    result: Result<Option<&'static HeadlessRun>, StartError>,
) -> Result<Option<&'static HeadlessRun>, String> {
    match result {
        Ok(report) => Ok(report),
        Err(StartError::Help) => {
            #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
            eprintln!("{}", tooling_hooks::help_text());
            Ok(None)
        }
        Err(error) => Err(error.message()),
    }
}

#[doc(hidden)] pub fn die(msg: &str) -> ! {
    eprintln!("{msg}");
    exit_process(2, msg)
}

#[cfg(any(test, feature = "test-hooks"))]
rune_core::tls::thread_local! {
    static ALLOW_PROCESS_EXIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Temporarily lets [`exit_process`] call `std::process::exit` on the current test thread.
///
/// Only explicit child-process exit-code test entry points enter this guard so an inherited
/// environment variable can never cause unrelated in-process unit tests to terminate the runner.
#[cfg(any(test, feature = "test-hooks"))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn with_process_exit_allowed<R>(f: impl FnOnce() -> R) -> R {
    struct Guard(bool);
    impl Drop for Guard {
        fn drop(&mut self) {
            ALLOW_PROCESS_EXIT.with(|flag| flag.set(self.0));
        }
    }
    let prev = ALLOW_PROCESS_EXIT.with(|flag| flag.replace(true));
    let _guard = Guard(prev);
    f()
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn exit_process(code: i32, msg: &str) -> ! {
    if ALLOW_PROCESS_EXIT.with(std::cell::Cell::get) {
        std::process::exit(code);
    }
    panic!("tooling args exit({code}): {msg}")
}

#[cfg(not(any(test, feature = "test-hooks")))]
#[doc(hidden)] pub fn exit_process(code: i32, _msg: &str) -> ! {
    std::process::exit(code)
}

#[doc(hidden)] pub type WindowFactory = Box<dyn FnOnce(&[crate::Display]) -> Vec<crate::AnyWindowSpec>>;

fn erase<I: IntoIterator<Item: Into<crate::AnyWindowSpec>>>(
    factory: impl FnOnce(&[crate::Display]) -> I + 'static,
) -> WindowFactory {
    Box::new(move |displays| factory(displays).into_iter().map(Into::into).collect())
}

fn run_window_factory_args(
    options: crate::RunOptions,
    cpu_first: crate::CpuFirst,
    argv: Option<Vec<String>>,
    scope: RunScope,
    factory: WindowFactory,
) -> Result<Option<&'static HeadlessRun>, StartError> {
    rune_runtime::runtime::host_hooks::ensure_el_hooks();
    let (args, extra) = match argv {
        Some(argv) => tooling_hooks::try_parse_from(argv)?,
        None => tooling_hooks::try_parse_process_split()?,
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

fn run_window_factory(
    options: crate::RunOptions,
    cpu_first: crate::CpuFirst,
    args: Args,
    scope: RunScope,
    factory: WindowFactory,
) -> Result<Option<&'static HeadlessRun>, StartError> {
    if args.headless() {
        #[cfg(all(
            any(not(target_arch = "wasm32"), feature = "tooling"),
            any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")
        ))]
        {
            tooling_hooks::run_headless_window_factory(options, cpu_first, args, scope, factory)
        }
        #[cfg(not(all(
            any(not(target_arch = "wasm32"), feature = "tooling"),
            any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")
        )))]
        {
            let _ = scope;
            Err(StartError::Window(WITHOUT_TOOLING.into()))
        }
    } else {
        crate::window::run_windows(factory, args, options, cpu_first)
            .map_err(StartError::Window)?;
        Ok(None)
    }
}
