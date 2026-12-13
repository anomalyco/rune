//! Pure-Rust panic payload formatting, location extraction, active-island attribution, cleanup
//! registration, and re-entrancy gating for the web (`wasm32`) panic hook. Kept in
//! `platform/web_math` so unit tests run natively off `wasm32`.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::panic::{Location, PanicHookInfo};

/// Name of the bubbling, cancelable DOM `CustomEvent` dispatched on the panicking island's
/// `<canvas>` (or `window` when no island owns the panicking frame) when a Rune `wasm32` app
/// panics.
pub(crate) const PANIC_EVENT_NAME: &str = "runepanic";

/// DOM attribute set on active Rune canvases (or `document.documentElement` when no canvas is
/// mounted yet) when a `wasm32` panic traps the instance.
pub(crate) const PANIC_DOM_ATTR: &str = "data-rune-panicked";

/// DOM attribute set on the specific `<canvas>` whose island code triggered a fatal `wasm32`
/// panic (omitted on unattributed panics such as `AppHandle::update`).
pub(crate) const PANIC_SOURCE_DOM_ATTR: &str = "data-rune-panic-source";

/// Value written to [`PANIC_DOM_ATTR`] and [`PANIC_SOURCE_DOM_ATTR`].
pub(crate) const PANIC_DOM_ATTR_VALUE: &str = "true";

/// Fallback message used when a panic carries a non-string payload, matching
/// [`crate::runtime::panic_recovery::panic_message`].
pub(crate) const NON_STRING_PANIC_MESSAGE: &str = "<non-string panic>";

/// Normalizes an optional island/canvas identifier, treating empty strings as `None`.
pub(crate) fn normalize_island_id(id: Option<String>) -> Option<String> {
    id.filter(|s| !s.is_empty())
}

/// Structured payload extracted from a panic hook invocation for `App::on_panic`, `console.error`,
/// and the bubbling `runepanic` DOM `CustomEvent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WebPanicInfo {
    pub(crate) message: String,
    pub(crate) location: Option<String>,
    pub(crate) phase: crate::PanicPhase,
    pub(crate) island: Option<String>,
}

impl WebPanicInfo {
    /// Extracts a readable message from a panic payload (`&str`, `String`, or
    /// [`NON_STRING_PANIC_MESSAGE`] for custom payloads).
    pub(crate) fn extract_payload(payload: &(dyn Any + Send)) -> String {
        if let Some(s) = payload.downcast_ref::<&str>() {
            (*s).to_owned()
        } else if let Some(s) = payload.downcast_ref::<String>() {
            s.clone()
        } else {
            NON_STRING_PANIC_MESSAGE.to_owned()
        }
    }

    /// Formats a `file:line:column` location string, returning `None` if `file` is empty.
    pub(crate) fn format_location(file: &str, line: u32, column: u32) -> Option<String> {
        if file.is_empty() {
            return None;
        }
        Some(format!("{file}:{line}:{column}"))
    }

    /// Extracts a formatted `file:line:column` string from an optional [`Location`].
    pub(crate) fn extract_location(location: Option<&Location<'_>>) -> Option<String> {
        let loc = location?;
        Self::format_location(loc.file(), loc.line(), loc.column())
    }

    /// Builds a [`WebPanicInfo`] directly from a payload, optional source location, and phase.
    pub(crate) fn from_parts(
        payload: &(dyn Any + Send),
        location: Option<&Location<'_>>,
        phase: crate::PanicPhase,
    ) -> Self {
        Self {
            message: Self::extract_payload(payload),
            location: Self::extract_location(location),
            phase,
            island: None,
        }
    }

    /// Attaches an optional island `<canvas id>` to this panic payload, normalizing empty strings
    /// to `None`.
    pub(crate) fn with_island(mut self, island: Option<String>) -> Self {
        self.island = normalize_island_id(island);
        self
    }

    /// Builds a [`WebPanicInfo`] from [`std::panic::PanicHookInfo`] and the active [`crate::PanicPhase`].
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn from_hook_info(
        info: &PanicHookInfo<'_>,
        phase: crate::PanicPhase,
        island: Option<String>,
    ) -> Self {
        Self::from_parts(info.payload(), info.location(), phase).with_island(island)
    }

    /// Formats a concise one-line diagnostic message suitable for `console.error` and
    /// `SharedCore` error reporting.
    pub(crate) fn console_message(&self) -> String {
        let scope = match self.island.as_deref().filter(|s| !s.is_empty()) {
            Some(id) => format!("{}, island={id}", self.phase),
            None => format!("{}", self.phase),
        };
        match (self.location.as_deref(), self.message.is_empty()) {
            (Some(loc), false) => format!("rune panicked ({scope}) at {loc}: {}", self.message),
            (Some(loc), true) => format!("rune panicked ({scope}) at {loc}"),
            (None, false) => format!("rune panicked ({scope}): {}", self.message),
            (None, true) => format!("rune panicked ({scope})"),
        }
    }

    /// Converts this web panic snapshot into a [`crate::PanicReport`] suitable for `App::on_panic`.
    pub(crate) fn into_report(&self, clock: f64) -> crate::PanicReport {
        let context = self
            .island
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|id| format!("island={id}"));
        crate::PanicReport::with_meta(
            self.phase,
            self.message.clone(),
            1,
            false,
            clock,
            self.location.clone(),
            context,
        )
    }
}

/// Identifies the web island currently executing on the browser main thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActiveIsland {
    pub(crate) target_id: u64,
    pub(crate) canvas_id: Option<String>,
}

impl ActiveIsland {
    pub(crate) fn new(target_id: u64, canvas_id: Option<String>) -> Self {
        Self {
            target_id,
            canvas_id: normalize_island_id(canvas_id),
        }
    }
}

/// Panic-safe RAII stack tracking which web island (if any) owns the innermost executing frame,
/// view construction, or input/event callback.
///
/// Pushing `None` explicitly clears attribution for non-island work (such as `AppHandle::update`)
/// even when nested inside an outer island scope, and dropping the guard restores the outer scope
/// even across unwinds.
#[derive(Default)]
pub(crate) struct ActiveIslandStack {
    stack: RefCell<Vec<Option<ActiveIsland>>>,
}

impl ActiveIslandStack {
    pub(crate) const fn new() -> Self {
        Self { stack: RefCell::new(Vec::new()) }
    }

    /// Pushes `island` (or `None` for non-island work) onto the stack.
    pub(crate) fn push(&self, island: Option<ActiveIsland>) {
        if let Ok(mut stack) = self.stack.try_borrow_mut() {
            stack.push(island);
        }
    }

    /// Pops the innermost scope from the stack.
    pub(crate) fn pop(&self) {
        if let Ok(mut stack) = self.stack.try_borrow_mut() {
            stack.pop();
        }
    }

    /// Enters an RAII scope for `island` (or `None` for non-island work) that pops on drop.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn enter(&self, island: Option<ActiveIsland>) -> ActiveIslandGuard<'_> {
        self.push(island);
        ActiveIslandGuard { stack: self }
    }

    /// Returns the currently active island, or `None` when outside any island scope or inside an
    /// explicit non-island scope (such as `AppHandle::update`).
    pub(crate) fn current(&self) -> Option<ActiveIsland> {
        self.stack
            .try_borrow()
            .ok()
            .and_then(|stack| stack.last().cloned().flatten())
    }

    /// Current nesting depth of the attribution stack.
    #[cfg(test)]
    pub(crate) fn depth(&self) -> usize {
        self.stack.try_borrow().map_or(0, |stack| stack.len())
    }
}

/// RAII guard returned by [`ActiveIslandStack::enter`]; pops on drop even during unwind.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct ActiveIslandGuard<'a> {
    stack: &'a ActiveIslandStack,
}

impl Drop for ActiveIslandGuard<'_> {
    fn drop(&mut self) {
        self.stack.pop();
    }
}

/// Pure metadata snapshot of one registered web panic target used to plan `runepanic` dispatch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PanicTargetMeta {
    pub(crate) id: u64,
    pub(crate) has_canvas: bool,
    pub(crate) canvas_id: Option<String>,
}

/// Deterministic `runepanic` dispatch plan computed from registered targets and the active island.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PanicDispatchPlan {
    /// Target ID whose `<canvas>` receives `runepanic` and `data-rune-panic-source`, or `None`
    /// when the panic belongs to no island (dispatches on `window`).
    pub(crate) target_id: Option<u64>,
    /// `detail.island` value (`Some(canvas_id)` or `None` -> JS `null`).
    pub(crate) island: Option<String>,
    /// Whether `document.documentElement` should be marked `data-rune-panicked="true"` (only when
    /// no mounted canvas exists yet).
    pub(crate) mark_document: bool,
}

/// Plans `runepanic` target selection and `detail.island` attribution from `targets` and the
/// innermost `active_island` scope.
///
/// - When an island scope is active, dispatches on that island's `<canvas>` (if mounted) and
///   reports its canvas `id` as `detail.island` (or `None` for an anonymous canvas without an `id`).
/// - When no island scope is active (for example an `AppHandle::update` panic), dispatches on
///   `window` (`target_id: None`) with `island: None` rather than falsely naming the primary island.
pub(crate) fn resolve_panic_dispatch(
    targets: &[PanicTargetMeta],
    active_island: Option<&ActiveIsland>,
) -> PanicDispatchPlan {
    let any_canvas = targets.iter().any(|t| t.has_canvas);
    let mark_document = !any_canvas;
    let Some(active) = active_island else {
        return PanicDispatchPlan {
            target_id: None,
            island: None,
            mark_document,
        };
    };
    let matched = targets.iter().find(|t| t.id == active.target_id);
    let target_id = matched.filter(|t| t.has_canvas).map(|t| t.id);
    let island = normalize_island_id(active.canvas_id.clone())
        .or_else(|| matched.and_then(|t| normalize_island_id(t.canvas_id.clone())));
    PanicDispatchPlan {
        target_id,
        island,
        mark_document,
    }
}

/// Whether the web panic hook should defer fatal module-wide teardown because the build supports
/// unwinding (`panic = "unwind"`) and an opt-in recovery (`catch_unwind`) scope is active on the
/// current call stack.
#[inline]
pub(crate) const fn should_defer_fatal_teardown(
    unwind_enabled: bool,
    in_recovery_scope: bool,
) -> bool {
    unwind_enabled && in_recovery_scope
}

/// Whether an island that just caught a panic inside a recovery scope should schedule a follow-up
/// redraw to display its fallback UI.
///
/// Suppresses redraw scheduling when the island was already panicked before the failing turn or
/// latched as a repeat panic so a persistently failing fallback or post-frame hook cannot spin in
/// an infinite recovery loop.
#[inline]
pub(crate) const fn should_redraw_after_recovered_panic(
    was_panicked_before: bool,
    is_repeat_after: bool,
) -> bool {
    !was_panicked_before && !is_repeat_after
}

struct CleanupEntry {
    id: u64,
    dispose: Box<dyn FnOnce()>,
}

/// Pure-Rust idempotent observer/callback disposal registry used by the web panic hook and
/// `rune::web::shutdown()`.
///
/// Clean unmounts call [`Self::unregister`] to remove their entry without running it; fatal panics
/// or explicit shutdown call [`Self::take_all`] (draining every registered disposer so repeated
/// calls are guaranteed no-ops and disposers execute outside any registry borrow).
#[derive(Default)]
pub(crate) struct CleanupRegistry {
    next_id: u64,
    entries: Vec<CleanupEntry>,
}

impl CleanupRegistry {
    pub(crate) fn register(&mut self, dispose: Box<dyn FnOnce()>) -> u64 {
        let id = self.next_id.wrapping_add(1).max(1);
        self.next_id = id;
        self.entries.push(CleanupEntry { id, dispose });
        id
    }

    pub(crate) fn unregister(&mut self, id: u64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.id != id);
        self.entries.len() != before
    }

    /// Removes and returns all registered disposers in reverse registration (LIFO) order so
    /// callers can invoke them outside any `RefCell` borrow.
    pub(crate) fn take_all(&mut self) -> Vec<Box<dyn FnOnce()>> {
        let mut drained = std::mem::take(&mut self.entries);
        drained.reverse();
        drained.into_iter().map(|entry| entry.dispose).collect()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Outcome of attempting to enter [`PanicGate`] inside a panic hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PanicEnterStatus {
    /// First panic observed; caller holds the active-hook lock until [`PanicGate::leave`].
    First,
    /// Subsequent non-reentrant panic after an earlier panic already ran; caller holds the
    /// active-hook lock until [`PanicGate::leave`] and should skip duplicate DOM / `on_panic`
    /// notifications.
    Subsequent,
    /// Re-entrant panic triggered while the panic hook is already running; caller does NOT hold
    /// the lock and must return immediately without calling [`PanicGate::leave`].
    Reentrant,
}

/// Single-threaded re-entrancy guard and monotonic death latch for the web panic hook.
///
/// - `in_hook`: prevents infinite recursion when `App::on_panic`, a `runepanic` DOM listener, or a
///   chained previous panic hook panics.
/// - `panicked`: latches permanently on the first panic so the web host stops scheduling frames
///   and dispatches `runepanic` at most once.
#[derive(Default)]
pub(crate) struct PanicGate {
    in_hook: Cell<bool>,
    panicked: Cell<bool>,
}

impl PanicGate {
    /// Creates a fresh healthy gate.
    pub(crate) const fn new() -> Self {
        Self { in_hook: Cell::new(false), panicked: Cell::new(false) }
    }

    /// Whether at least one panic has already been observed.
    pub(crate) fn is_panicked(&self) -> bool {
        self.panicked.get()
    }

    /// Whether the panic hook is currently executing on this stack.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn in_hook(&self) -> bool {
        self.in_hook.get()
    }

    /// Attempts to enter the panic hook. When this returns [`PanicEnterStatus::First`] or
    /// [`PanicEnterStatus::Subsequent`], the caller must pair it with [`Self::leave`] (typically
    /// via an RAII `Drop` guard).
    pub(crate) fn enter_status(&self) -> PanicEnterStatus {
        if self.in_hook.replace(true) {
            return PanicEnterStatus::Reentrant;
        }
        if self.panicked.replace(true) {
            PanicEnterStatus::Subsequent
        } else {
            PanicEnterStatus::First
        }
    }

    /// Latches the gate dead without entering the hook (used by explicit `rune::web::shutdown()`).
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn latch_shutdown(&self) {
        self.panicked.set(true);
    }

    /// Clears the active-hook flag on exit while preserving [`Self::is_panicked`].
    pub(crate) fn leave(&self) {
        self.in_hook.set(false);
    }

    /// RAII wrapper around [`Self::enter_status`] and [`Self::leave`]. Returns `None` on
    /// re-entrant calls.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn try_enter(&self) -> Option<PanicGateGuard<'_>> {
        match self.enter_status() {
            PanicEnterStatus::First => Some(PanicGateGuard { gate: self, first: true }),
            PanicEnterStatus::Subsequent => Some(PanicGateGuard { gate: self, first: false }),
            PanicEnterStatus::Reentrant => None,
        }
    }
}

/// RAII guard returned by [`PanicGate::try_enter`]; clears `in_hook` on drop.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct PanicGateGuard<'a> {
    gate: &'a PanicGate,
    first: bool,
}

#[cfg_attr(not(test), allow(dead_code))]
impl PanicGateGuard<'_> {
    /// `true` only for the first panic that latched the gate.
    pub(crate) fn is_first(&self) -> bool {
        self.first
    }
}

impl Drop for PanicGateGuard<'_> {
    fn drop(&mut self) {
        self.gate.leave();
    }
}

/// Explicit lifecycle state of fatal web panic teardown so listener disposal and notifications
/// run in a deterministic, non-reentrant sequence exactly once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PanicTeardownState {
    #[default]
    Live,
    TearingDown,
    TornDown,
}

/// Inputs driving [`step_panic_teardown`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PanicTeardownEvent {
    /// A panic entered the hook.
    Enter,
    /// First-panic teardown finished cleanly.
    Finished,
}

/// Ordered side effects executed during fatal web panic teardown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PanicTeardownEffect {
    /// Mark active canvases `data-rune-panicked="true"`, set `quitting`, and dispatch `runepanic`.
    MarkAndDispatch,
    /// Invoke registered JS disposal/cleanup hooks immediately so live DOM listeners cannot call
    /// back into poisoned Wasm even if a chained hook or `App::on_panic` traps.
    RunCleanupHooks,
    /// Invoke the previously chained panic hook.
    InvokeChainedHook,
    /// Invoke `App::on_panic` on non-borrowed targets and drop their `Running` guards.
    InvokeAppOnPanicAndDrop,
}

/// Advances [`PanicTeardownState`], returning the ordered teardown effects for the first panic,
/// only the chained hook on subsequent non-reentrant panics, and no effects while re-entering.
pub(crate) fn step_panic_teardown(
    state: &mut PanicTeardownState,
    event: PanicTeardownEvent,
) -> crate::machine::Effects<PanicTeardownEffect> {
    use crate::machine::Effects;
    match (*state, event) {
        (PanicTeardownState::Live, PanicTeardownEvent::Enter) => {
            *state = PanicTeardownState::TearingDown;
            let mut effects = Effects::none();
            effects.push(PanicTeardownEffect::RunCleanupHooks);
            effects.push(PanicTeardownEffect::MarkAndDispatch);
            effects.push(PanicTeardownEffect::InvokeChainedHook);
            effects.push(PanicTeardownEffect::InvokeAppOnPanicAndDrop);
            effects
        }
        (PanicTeardownState::TearingDown, PanicTeardownEvent::Enter) => Effects::none(),
        (PanicTeardownState::TornDown, PanicTeardownEvent::Enter) => {
            *state = PanicTeardownState::TearingDown;
            Effects::one(PanicTeardownEffect::InvokeChainedHook)
        }
        (PanicTeardownState::TearingDown, PanicTeardownEvent::Finished) => {
            *state = PanicTeardownState::TornDown;
            Effects::none()
        }
        (PanicTeardownState::Live | PanicTeardownState::TornDown, PanicTeardownEvent::Finished) => {
            Effects::none()
        }
    }
}

#[cfg(test)]
#[path = "panic_tests.rs"]
mod tests;
