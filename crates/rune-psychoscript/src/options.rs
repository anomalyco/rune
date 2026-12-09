//! [`ScriptOptions`]: host configuration for running a PsychoScript plugin VM.

use std::any::Any;
use std::rc::{Rc, Weak};
use std::time::Duration;

use crate::bridge::{HostCtx, Val};
use rune::{Shadow, TextStyle, Tx};

use crate::error::JsResult;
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
use crate::ui::host::HostNode;
use crate::ui::{Palette, default_palette};
use crate::vm::Host;

pub(crate) type LogFn = dyn Fn(LogLevel, &str);
pub(crate) type SetupFn = dyn Fn(&mut Host<'_>) -> JsResult<()>;
pub(crate) type StartFn = dyn Fn(&mut HostCtx<'_>, Val, u64) -> JsResult<()>;
pub(crate) type AroundFn = dyn Fn(&mut dyn Any, Option<&mut Tx>, &mut dyn FnMut(Option<&mut Tx>));
pub(crate) type AroundReadFn = dyn Fn(&dyn Any, &mut dyn FnMut());

/// Maps an elevation name (`raised`, `floating`, `overlay`) to its shadows for light or dark mode.
pub type Shadows = Rc<dyn Fn(&str, bool) -> Option<Vec<Shadow>>>;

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
        let Some(script) = self.script.upgrade() else {
            return false;
        };
        script.dispatch_callback(&self.cb, &self.event, tx)
    }
}

/// Routes UI event callbacks created inside [`Script::with_event_tag`](crate::Script::with_event_tag).
///
/// Receives the render tag, an owned [`RoutedEvent`], and the originating `Option<&mut Tx>`.
/// Return `true` if the event was handled or queued, or `false` to drop it.
pub type EventRouter = Rc<dyn Fn(u64, RoutedEvent, Option<&mut Tx>) -> bool>;

/// Host configuration for a [`Script`](crate::Script).
#[derive(Clone)]
pub struct ScriptOptions {
    pub(crate) palette: Palette,
    pub(crate) shadows: Option<Shadows>,
    pub(crate) setup: Option<Rc<SetupFn>>,
    pub(crate) start: Option<Rc<StartFn>>,
    pub(crate) around: Option<Rc<AroundFn>>,
    pub(crate) around_read: Option<Rc<AroundReadFn>>,
    pub(crate) event_router: Option<EventRouter>,
    pub(crate) nodes: Vec<HostNode>,
    pub(crate) time_limit: Duration,
    pub(crate) memory_limit: usize,
    pub(crate) completion_limits: CompletionLimits,
    pub(crate) on_log: Option<Rc<LogFn>>,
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
            setup: None,
            start: None,
            around: None,
            around_read: None,
            event_router: None,
            nodes: Vec::new(),
            time_limit: Duration::from_millis(250),
            memory_limit: 64 << 20,
            completion_limits: CompletionLimits::DEFAULT,
            on_log: None,
            text: TextStyle::new(13.0, 400.0),
            weights: [400.0, 500.0, 600.0, 700.0],
            strict_props: cfg!(debug_assertions),
            ui: true,
        }
    }
}

impl ScriptOptions {
    pub fn new() -> Self {
        ScriptOptions::default()
    }

    pub fn palette(mut self, palette: Palette) -> Self {
        self.palette = palette;
        self
    }

    pub fn shadows(mut self, shadows: Shadows) -> Self {
        self.shadows = Some(shadows);
        self
    }

    /// Binds host modules, globals, signals, and async Promise functions into each new VM.
    pub fn setup(mut self, setup: impl Fn(&mut Host<'_>) -> JsResult<()> + 'static) -> Self {
        self.setup = Some(Rc::new(setup));
        self
    }

    /// Runs once a new VM's entry module returns, receiving `(ctx, module_val, vm_id)`.
    pub fn start(
        mut self,
        start: impl Fn(&mut HostCtx<'_>, Val, u64) -> JsResult<()> + 'static,
    ) -> Self {
        self.start = Some(Rc::new(start));
        self
    }

    /// Wraps UI entries (`onPress`, `onHover`, `onVisibleRows`, error-card Reload).
    pub fn around(
        mut self,
        around: impl Fn(&mut dyn Any, Option<&mut Tx>, &mut dyn FnMut(Option<&mut Tx>)) + 'static,
    ) -> Self {
        self.around = Some(Rc::new(around));
        self
    }

    /// Wraps read-only UI entries (`virtualList` `renderRow` and `rowKey`).
    pub fn around_read(mut self, around: impl Fn(&dyn Any, &mut dyn FnMut()) + 'static) -> Self {
        self.around_read = Some(Rc::new(around));
        self
    }

    /// Routes tagged UI callbacks created inside [`Script::with_event_tag`](crate::Script::with_event_tag).
    pub fn event_router(
        mut self,
        router: impl Fn(u64, RoutedEvent, Option<&mut Tx>) -> bool + 'static,
    ) -> Self {
        self.event_router = Some(Rc::new(router));
        self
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

    /// Per-entry CPU-time watchdog slice budget (default 250 ms).
    pub fn time_limit(mut self, limit: Duration) -> Self {
        self.time_limit = limit;
        self
    }

    /// Reachable heap memory limit in bytes (default 64 MiB).
    pub fn memory_limit(mut self, bytes: usize) -> Self {
        self.memory_limit = bytes;
        self
    }

    /// Admission limits for queued binary async completions (default 64 entries / 256 MiB).
    pub fn completion_limits(mut self, limits: CompletionLimits) -> Self {
        self.completion_limits = limits;
        self
    }

    /// Receives `console.{log,warn,error}` and script error lines as they occur.
    pub fn on_log(mut self, f: impl Fn(LogLevel, &str) + 'static) -> Self {
        self.on_log = Some(Rc::new(f));
        self
    }

    /// Whether unknown `ui.*` props throw a runtime error (`true`) or log a one-time warning (`false`).
    ///
    /// Defaults to `true` in debug builds and `false` in release builds.
    pub fn strict_props(mut self, strict: bool) -> Self {
        self.strict_props = strict;
        self
    }

    /// Whether to register `@rune/ui`, built-in and host UI nodes, `view`, and JSX helpers in
    /// each VM (default `true`).
    ///
    /// Pass `false` for headless/non-UI VMs (such as background app halves) to skip registering
    /// UI node functions and JSX runtime bindings at boot.
    pub fn with_ui(mut self, enabled: bool) -> Self {
        self.ui = enabled;
        self
    }
}
