//! Pure-Rust panic payload formatting, location extraction, and re-entrancy gating for the web
//! (`wasm32`) panic hook. Kept in `platform/web_math` so unit tests run natively off `wasm32`.

use std::any::Any;
use std::cell::Cell;
use std::panic::{Location, PanicHookInfo};

/// Name of the bubbling, cancelable DOM `CustomEvent` dispatched on `canvas[data-rune-canvas]`
/// (or `window` before a canvas exists) when a Rune `wasm32` app panics.
pub(crate) const PANIC_EVENT_NAME: &str = "runepanic";

/// DOM attribute set on active Rune canvases (or `document.documentElement` when no canvas is
/// mounted yet) when a `wasm32` panic traps the instance.
pub(crate) const PANIC_DOM_ATTR: &str = "data-rune-panicked";

/// Value written to [`PANIC_DOM_ATTR`].
pub(crate) const PANIC_DOM_ATTR_VALUE: &str = "true";

/// Fallback message used when a panic carries a non-string payload, matching
/// [`crate::runtime::panic_recovery::panic_message`].
pub(crate) const NON_STRING_PANIC_MESSAGE: &str = "<non-string panic>";

/// Structured payload extracted from a panic hook invocation for `App::on_panic`, `console.error`,
/// and the bubbling `runepanic` DOM `CustomEvent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WebPanicInfo {
    pub(crate) message: String,
    pub(crate) location: Option<String>,
    pub(crate) phase: crate::PanicPhase,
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
        }
    }

    /// Builds a [`WebPanicInfo`] from [`std::panic::PanicHookInfo`] and the active [`crate::PanicPhase`].
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn from_hook_info(info: &PanicHookInfo<'_>, phase: crate::PanicPhase) -> Self {
        Self::from_parts(info.payload(), info.location(), phase)
    }

    /// Formats a concise one-line diagnostic message suitable for `console.error` and
    /// `SharedCore` error reporting.
    pub(crate) fn console_message(&self) -> String {
        match (self.location.as_deref(), self.message.is_empty()) {
            (Some(loc), false) => format!("rune panicked ({}) at {loc}: {}", self.phase, self.message),
            (Some(loc), true) => format!("rune panicked ({}) at {loc}", self.phase),
            (None, false) => format!("rune panicked ({}): {}", self.phase, self.message),
            (None, true) => format!("rune panicked ({})", self.phase),
        }
    }

    /// Converts this web panic snapshot into a [`crate::PanicReport`] suitable for `App::on_panic`.
    pub(crate) fn into_report(&self, clock: f64) -> crate::PanicReport {
        crate::PanicReport::with_meta(self.phase, self.message.clone(), 1, false, clock, self.location.clone(), None)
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

    /// Clears the active-hook flag on exit while preserving [`Self::is_panicked`].
    pub(crate) fn leave(&self) {
        self.in_hook.set(false);
    }

    /// RAII wrapper around [`Self::enter_status`] and [`Self::leave`]. Returns `None` on
    /// re-entrant calls.
    pub(crate) fn try_enter(&self) -> Option<PanicGateGuard<'_>> {
        match self.enter_status() {
            PanicEnterStatus::First => Some(PanicGateGuard { gate: self, first: true }),
            PanicEnterStatus::Subsequent => Some(PanicGateGuard { gate: self, first: false }),
            PanicEnterStatus::Reentrant => None,
        }
    }
}

/// RAII guard returned by [`PanicGate::try_enter`]; clears `in_hook` on drop.
pub(crate) struct PanicGateGuard<'a> {
    gate: &'a PanicGate,
    first: bool,
}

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
            effects.push(PanicTeardownEffect::MarkAndDispatch);
            effects.push(PanicTeardownEffect::RunCleanupHooks);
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
