//! [`ScriptOptions`]: host configuration for running a PsychoScript plugin VM.

use std::any::Any;
use std::rc::{Rc, Weak};
use std::time::Duration;

use crate::bridge::{HostCtx, Val};
use rune::{El, Shadow, TextStyle, Tx};

use crate::error::{JsResult, ScriptError};
use crate::ui::host::HostNode;
use crate::ui::{Palette, default_palette};
use crate::vm::Host;
use crate::workers::CompletionLimits;

/// Severity of a log entry recorded by a [`Script`](crate::Script).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

/// One log entry recorded by a [`Script`](crate::Script).
#[derive(Clone, Debug)]
pub struct LogLine {
    pub level: LogLevel,
    pub message: String,
}

/// Execution and profiling counters for a [`Script`](crate::Script).
#[derive(Clone, Copy, Debug, Default)]
pub struct Metrics {
    pub vm_calls: u64,
    pub vm_time: Duration,
    pub renders: u64,
    pub rows: u64,
    pub reloads: u64,
    pub last_reload: Option<Reload>,
}

/// Timing breakdown of a hot reload.
#[derive(Clone, Copy, Debug, Default)]
pub struct Reload {
    pub compile: Duration,
    pub swap: Duration,
}

pub(crate) type LogFn = dyn Fn(LogLevel, &str);
pub(crate) type ReloadErrorFn = dyn Fn(&ScriptError);
pub(crate) type SetupFn = dyn Fn(&mut Host<'_>) -> JsResult<()>;
pub(crate) type StartFn = dyn Fn(&mut HostCtx<'_>, Val, u64) -> JsResult<()>;
pub(crate) type AroundFn = dyn Fn(&mut dyn Any, Option<&mut Tx>, &mut dyn FnMut(Option<&mut Tx>));
pub(crate) type AroundReadFn = dyn Fn(&dyn Any, &mut dyn FnMut());

/// Maps an elevation name (`raised`, `floating`, `overlay`) to its shadows for light or dark mode.
pub type Shadows = Rc<dyn Fn(&str, bool) -> Option<Vec<Shadow>>>;

/// Wraps a scrollable viewport `El` built by `@rune/ui` (`scrollX`, `scrollY`, or
/// `ui.virtualList` with its own viewport), for example to attach a host-styled scrollbar.
///
/// Receives `(viewport, (scroll_x, scroll_y), dark)` after scroll axes, `onScroll`, `key`, and
/// children (or `virtual_rows`) are attached to `viewport`, and returns the wrapped `El`.
/// Unkeyed built-in scroll containers receive a per-render fallback key before the hook runs so
/// sibling viewports wrapped from a single call site do not collide.
pub type ScrollWrap = Rc<dyn Fn(El, (bool, bool), bool) -> El>;

/// An owned, deferrable UI callback invocation passed to an [`EventRouter`].
///
/// A synchronous router invokes [`RoutedEvent::run`] immediately with the provided `tx`; a
/// cross-window host can store or queue the `RoutedEvent` and run it later on the owning window's
/// context.
pub struct RoutedEvent {
    pub(crate) script: Weak<crate::script::Inner>,
    pub(crate) cb: Rc<crate::ui::Callback>,
    pub(crate) event: crate::ui::Event,
    pub(crate) tag: u64,
}

impl RoutedEvent {
    /// The render tag captured when this callback was created inside [`Script::with_event_tag`](crate::Script::with_event_tag).
    pub fn tag(&self) -> u64 {
        self.tag
    }

    /// Dispatches this callback into its VM using `tx`, returning `true` if the script and
    /// originating VM were still live.
    pub fn run(self, tx: Option<&mut Tx>) -> bool {
        let script = self.script.upgrade();
        script.is_some_and(|script| script.dispatch_callback(&self.cb, &self.event, tx))
    }
}

/// Routes UI event callbacks created inside [`Script::with_event_tag`](crate::Script::with_event_tag).
///
/// Receives the render tag, an owned [`RoutedEvent`], and the originating `Option<&mut Tx>`.
/// Return `true` if the event was handled or queued, or `false` to drop it.
pub type EventRouter = Rc<dyn Fn(u64, RoutedEvent, Option<&mut Tx>) -> bool>;

/// Default maximum number of active callbacks (completions, due timers, and deferred tasks
/// combined) executed in a single [`Script::poll`](crate::Script::poll).
const DEFAULT_POLL_MAX_CALLBACKS: usize = 256;

/// Shared work budget across all ready queues (host async completions, due timers, and deferred
/// tasks) drained during a single [`Script::poll`](crate::Script::poll).
///
/// Once a poll has executed at least one active callback and hits either `max_callbacks` or
/// `max_duration` (measured with `rune::time::Instant`, `wasm32`-safe), remaining ready work stays
/// queued and rooted in order and an immediate follow-up wake is scheduled. `Some(0)` for
/// `max_callbacks` still executes one callback per poll when ready work exists so polls always
/// make forward progress. `max_duration` defaults to `None` so manual-step scenarios remain
/// deterministic without wall-clock dependence.
///
/// Entry-boundary drains (`Script::call`, `Script::fire`, `Script::query`, UI event handlers, and
/// module startup/reload) are unaffected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PollBudget {
    pub max_callbacks: Option<usize>,
    pub max_duration: Option<Duration>,
}

impl PollBudget {
    /// Default shared poll budget (`256` callbacks per poll, no wall-clock cutoff).
    pub const DEFAULT: Self = Self {
        max_callbacks: Some(DEFAULT_POLL_MAX_CALLBACKS),
        max_duration: None,
    };

    /// Disables both callback-count and duration limits for a single poll.
    pub const fn unlimited() -> Self {
        Self {
            max_callbacks: None,
            max_duration: None,
        }
    }

    /// Bounds a single poll to at most `max_callbacks` active callbacks (at least `1` when ready).
    pub const fn callbacks(max_callbacks: usize) -> Self {
        Self {
            max_callbacks: Some(max_callbacks),
            max_duration: None,
        }
    }

    /// Adds a wall-clock cutoff checked after each callback via `rune::time::Instant`.
    pub const fn with_duration(mut self, max_duration: Duration) -> Self {
        self.max_duration = Some(max_duration);
        self
    }
}

impl Default for PollBudget {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Host configuration for a [`Script`](crate::Script).
#[derive(Clone)]
pub struct ScriptOptions {
    pub(crate) palette: Palette,
    pub(crate) shadows: Option<Shadows>,
    pub(crate) scroll_wrap: Option<ScrollWrap>,
    pub(crate) setup: Option<Rc<SetupFn>>,
    pub(crate) start: Option<Rc<StartFn>>,
    pub(crate) around: Option<Rc<AroundFn>>,
    pub(crate) around_read: Option<Rc<AroundReadFn>>,
    pub(crate) event_router: Option<EventRouter>,
    pub(crate) nodes: Vec<HostNode>,
    pub(crate) time_limit: Duration,
    pub(crate) memory_limit: usize,
    pub(crate) completion_limits: CompletionLimits,
    pub(crate) poll_budget: PollBudget,
    pub(crate) on_log: Option<Rc<LogFn>>,
    pub(crate) on_reload_error: Option<Rc<ReloadErrorFn>>,
    pub(crate) dry_render_surfaces: Vec<Box<str>>,
    pub(crate) text: TextStyle,
    pub(crate) weights: [f32; 4],
    pub(crate) strict_props: bool,
    pub(crate) ui: bool,
}

impl Default for ScriptOptions {
    fn default() -> Self {
        ScriptOptions {
            palette: default_palette(),
            shadows: None,
            scroll_wrap: None,
            setup: None,
            start: None,
            around: None,
            around_read: None,
            event_router: None,
            nodes: Vec::new(),
            time_limit: Duration::from_millis(250),
            memory_limit: 64 << 20,
            completion_limits: CompletionLimits::DEFAULT,
            poll_budget: PollBudget::DEFAULT,
            on_log: None,
            on_reload_error: None,
            dry_render_surfaces: Vec::new(),
            text: TextStyle::new(13.0, 400.0),
            weights: [400.0, 500.0, 600.0, 700.0],
            strict_props: cfg!(debug_assertions),
            ui: true,
        }
    }
}

/// Builder setters that store `$value` (built from `$arg`) into `self.$field`.
macro_rules! setters {
    ($($(#[$doc:meta])* $name:ident($arg:ident: $ty:ty) => $field:ident = $value:expr;)*) => {$(
        $(#[$doc])* pub fn $name(mut self, $arg: $ty) -> Self { self.$field = $value; self }
    )*};
}

impl ScriptOptions {
    pub fn new() -> Self {
        ScriptOptions::default()
    }

    setters! {
        palette(palette: Palette) => palette = palette;
        shadows(shadows: Shadows) => shadows = Some(shadows);
        /// Wraps scrollable `@rune/ui` viewports (`scrollX`, `scrollY`, and `ui.virtualList`) with
        /// host chrome such as a scrollbar, receiving `(viewport, (scroll_x, scroll_y), dark)`.
        scroll_wrap(wrap: impl Fn(El, (bool, bool), bool) -> El + 'static)
            => scroll_wrap = Some(Rc::new(wrap));
        /// Binds host modules, globals, signals, and async Promise functions into each new VM.
        setup(setup: impl Fn(&mut Host<'_>) -> JsResult<()> + 'static) => setup = Some(Rc::new(setup));
        /// Runs once a new VM's entry module returns, receiving `(ctx, module_val, vm_id)`.
        start(start: impl Fn(&mut HostCtx<'_>, Val, u64) -> JsResult<()> + 'static)
            => start = Some(Rc::new(start));
        /// Wraps UI entries (`onPress`, `onHover`, `onVisibleRows`, error-card Reload).
        around(around: impl Fn(&mut dyn Any, Option<&mut Tx>, &mut dyn FnMut(Option<&mut Tx>)) + 'static)
            => around = Some(Rc::new(around));
        /// Wraps read-only UI entries (`virtualList` `renderRow` and `rowKey`).
        around_read(around: impl Fn(&dyn Any, &mut dyn FnMut()) + 'static) => around_read = Some(Rc::new(around));
        /// Routes tagged UI callbacks created inside [`Script::with_event_tag`](crate::Script::with_event_tag).
        event_router(router: impl Fn(u64, RoutedEvent, Option<&mut Tx>) -> bool + 'static)
            => event_router = Some(Rc::new(router));
        /// Per-entry CPU-time watchdog slice budget (default 250 ms).
        time_limit(limit: Duration) => time_limit = limit;
        /// Reachable heap memory limit in bytes (default 64 MiB).
        memory_limit(bytes: usize) => memory_limit = bytes;
        /// Admission limits for queued binary async completions (default 64 entries / 256 MiB).
        completion_limits(limits: CompletionLimits) => completion_limits = limits;
        /// Shared work budget across completions, due timers, and deferred tasks per UI poll.
        poll_budget(budget: PollBudget) => poll_budget = budget;
        /// Receives `console.{log,warn,error}` and script error lines as they occur.
        on_log(f: impl Fn(LogLevel, &str) + 'static) => on_log = Some(Rc::new(f));
        /// Receives compile, swap, and dry-render errors from manual and watched reloads.
        on_reload_error(f: impl Fn(&ScriptError) + 'static) => on_reload_error = Some(Rc::new(f));
        /// Whether unknown `ui.*` props—and standard handler props (`onPress`, `onHover`,
        /// `onMiddlePress`, `onDrag`, `onLink`, `onScroll`) left unread by a [`HostNode`] without
        /// a `.props(...)` list—throw a runtime error (`true`) or log a one-time warning (`false`).
        ///
        /// Defaults to `true` in debug builds and `false` in release builds.
        strict_props(strict: bool) => strict_props = strict;
        /// Whether to register `@rune/ui`, built-in and host UI nodes, `view`, and JSX helpers in
        /// each VM (default `true`).
        ///
        /// Pass `false` for headless/non-UI VMs (such as background app halves) to skip registering
        /// UI node functions and JSX runtime bindings at boot.
        with_ui(enabled: bool) => ui = enabled;
    }

    /// Registers a custom `ui.<name>` host node.
    pub fn node(mut self, node: HostNode) -> Self {
        self.nodes.push(node);
        self
    }

    /// Base text style and weights `[regular, medium, semibold, bold]`.
    pub fn text(mut self, base: TextStyle, weights: [f32; 4]) -> Self {
        self.text = base;
        self.weights = weights;
        self
    }

    /// Surfaces (for example `&["render"]`) to dry-render on a candidate VM during hot reload
    /// before aborting and disposing the previous live VM.
    ///
    /// Runs after entry load, [`ScriptOptions::start`], and `loadHotState` only when a previous
    /// VM is already running. If any listed surface is missing, throws, fails `strict_props`, or
    /// exceeds `time_limit`, the candidate VM is aborted and dropped and the previous VM stays
    /// live. Event handlers are bound with a discarded `()` state type, staged `scrollToIndex`
    /// operations are dropped, and the memo salt is isolated from the live VM; custom
    /// [`HostNode`]s invoked during dry render must not require an active `Runtime::view`
    /// context, and hosts using [`ScriptOptions::start`] should key registrations by `vm_id`.
    pub fn dry_render_surfaces(mut self, surfaces: &[&str]) -> Self {
        self.dry_render_surfaces = surfaces.iter().map(|&s| Box::<str>::from(s)).collect();
        self
    }
}
