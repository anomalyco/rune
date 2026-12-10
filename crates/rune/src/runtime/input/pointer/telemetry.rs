//! Scoped W3C Pointer Events Level 3 telemetry tracking and unified pen/pointer routing.

use crate::el::{PointerKind, PointerMetrics, PointerTelemetry};
use crate::TouchPhase;

use super::*;

/// Active and last-observed pointer telemetry stored on `PointerState`.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::runtime) struct TelemetryState {
    pub active: Option<PointerTelemetry>,
    pub last_metrics: Option<PointerMetrics>,
}

impl capture::PointerState {
    /// Telemetry snapshot for the pointer event currently being dispatched.
    ///
    /// Returns the host-scoped [`PointerTelemetry`] when present; otherwise falls back to the
    /// active touch callback's or tracked finger's touch ID (with `PointerKind::Touch`,
    /// `metrics: None`) while processing touch input, or default [`PointerKind::Mouse`] telemetry.
    #[inline]
    pub(in crate::runtime) fn current_telemetry(&self) -> PointerTelemetry {
        if let Some(telemetry) = self.telemetry.active {
            return telemetry;
        }
        if self.is_touch_input() {
            let id = self.touch.event_id.or_else(|| self.touch.state().single().map(|f| f.id)).unwrap_or(0);
            return PointerTelemetry::touch(id, None);
        }
        PointerTelemetry::mouse()
    }

    /// Telemetry snapshot aligned with an explicit `touch` gesture flag: sets
    /// [`PointerKind::Touch`] when `touch` is `true`, and preserves [`PointerKind::Pen`] when
    /// `touch` is `false`.
    #[inline]
    pub(in crate::runtime) fn current_telemetry_with_touch(&self, touch: bool) -> PointerTelemetry {
        let mut telemetry = self.current_telemetry();
        if touch {
            telemetry.kind = PointerKind::Touch;
        } else if telemetry.kind == PointerKind::Touch {
            telemetry = PointerTelemetry::mouse();
        }
        telemetry
    }

    /// Resolves telemetry for a subsequent `Phase::Move`, `Phase::Up`, or cancelled `Phase::Up`
    /// of a drag whose previous sample was `prev`.
    ///
    /// Adopts the live `active_telemetry` when it comes from the same pointer kind and ID (so
    /// drawing apps see per-sample pressure/tilt/twist/contact curves), and falls back to `prev`
    /// on synthetic cancels or interrupting presses from a different pointer.
    #[inline]
    pub(in crate::runtime) fn drag_telemetry(&self, prev: PointerTelemetry) -> PointerTelemetry {
        match self.telemetry.active {
            Some(active)
                if active.kind == prev.kind
                    && (prev.id == 0 || active.id == 0 || active.id == prev.id) =>
            {
                active
            }
            _ => prev,
        }
    }

    /// Whether the currently scoped pointer event carries metrics different from the previous
    /// pointer move, so stationary stylus pressure/tilt ramps are not coalesced away.
    #[inline]
    pub(in crate::runtime) fn metrics_changed(&self) -> bool {
        matches!(
            self.telemetry.active.and_then(|t| t.metrics),
            Some(m) if Some(m) != self.telemetry.last_metrics
        )
    }
}

impl RuntimeCore {
    /// Runs `f` with `telemetry` (sanitized) scoped as the active pointer telemetry on this
    /// runtime, restoring any outer scope afterwards.
    #[inline]
    pub(crate) fn with_pointer_telemetry<R>(
        &mut self,
        telemetry: PointerTelemetry,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let prev = self.pointer.telemetry.active.replace(telemetry.sanitized());
        let out = f(self);
        self.pointer.telemetry.active = prev;
        out
    }

    /// Returns the currently scoped telemetry, if any.
    #[inline]
    pub(crate) fn scoped_pointer_telemetry(&self) -> Option<PointerTelemetry> {
        self.pointer.telemetry.active
    }

    /// Replaces the scoped telemetry slot directly, returning the prior value.
    #[inline]
    #[cfg_attr(not(any(test, target_os = "windows", target_arch = "wasm32")), allow(dead_code))]
    pub(crate) fn replace_pointer_telemetry(
        &mut self,
        next: Option<PointerTelemetry>,
    ) -> Option<PointerTelemetry> {
        std::mem::replace(&mut self.pointer.telemetry.active, next.map(PointerTelemetry::sanitized))
    }

    /// Routes a phased non-touch pointer event (`PointerKind::Pen` or `PointerKind::Mouse`)
    /// through Rune's unified hover/pointer pipeline (`touch() == false`,
    /// `PrimaryPointer::Hover`).
    pub(crate) fn dispatch_phased_pointer(
        &mut self,
        app: &mut dyn AppDriver,
        phase: TouchPhase,
        x: f32,
        y: f32,
        telemetry: PointerTelemetry,
    ) {
        self.with_pointer_telemetry(telemetry, |rt| match phase {
            TouchPhase::Started => {
                rt.sync_primary_pointer(cx::PrimaryPointer::Hover);
                rt.pointer_down(app, x, y);
            }
            TouchPhase::Moved => {
                rt.sync_primary_pointer(cx::PrimaryPointer::Hover);
                rt.pointer_move(app, x, y);
            }
            TouchPhase::Ended => {
                rt.sync_primary_pointer(cx::PrimaryPointer::Hover);
                rt.pointer_up(app, x, y);
            }
            TouchPhase::Cancelled => {
                rt.cancel_pointer();
            }
        });
    }

    /// Routes a pointer-mapped phased non-touch event (`Pen` / `Mouse`), handling off-plane
    /// (`mapped == None`) cleanly without sticking captures or firing spurious clicks.
    pub(crate) fn dispatch_mapped_phased_pointer(
        &mut self,
        app: &mut dyn AppDriver,
        phase: TouchPhase,
        mapped: Option<(f32, f32)>,
        telemetry: PointerTelemetry,
    ) -> bool {
        match mapped {
            Some((vx, vy)) => {
                self.dispatch_phased_pointer(app, phase, vx, vy, telemetry);
                true
            }
            None => self.with_pointer_telemetry(telemetry, |rt| match phase {
                TouchPhase::Started | TouchPhase::Moved => rt.observe_pointer_leave(),
                TouchPhase::Ended => rt.release_off_plane(app, crate::PointerButton::Primary),
                TouchPhase::Cancelled => {
                    let active = rt.pointer_captured()
                        || rt.pointer.any_button_down()
                        || rt.pointer.hovered.is_some();
                    if active {
                        rt.cancel_pointer();
                    }
                    active
                }
            }),
        }
    }

    /// Routes a platform touch/stylus sample: finger touches (`PointerKind::Touch`) go through
    /// the touch pipeline (`touch() == true`, scroll panning, touch long-press), while stylus and
    /// indirect pointer events (`Pen` / `Mouse`) unify on hover/pointer routing (`touch() == false`).
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(any(test, target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn dispatch_platform_pointer(
        &mut self,
        app: &mut dyn AppDriver,
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time: f64,
        telemetry: PointerTelemetry,
    ) {
        if telemetry.kind == PointerKind::Touch {
            self.with_pointer_telemetry(telemetry, |rt| rt.touch(app, id, phase, x, y, time));
        } else {
            self.dispatch_phased_pointer(app, phase, x, y, telemetry);
        }
    }

    /// Routes a platform hover move (e.g. Android `onHoverEvent` for stylus or mouse) through
    /// hover observation while preserving pointer kind, ID, and metrics.
    #[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
    pub(crate) fn dispatch_platform_hover(
        &mut self,
        app: &dyn ViewDriver,
        x: f32,
        y: f32,
        telemetry: PointerTelemetry,
    ) -> bool {
        self.with_pointer_telemetry(telemetry, |rt| rt.observe_pointer(app, x, y))
    }
}

impl<S: 'static> Runtime<S> {
    /// Moves the pointer to `(x, y)` in logical view points with explicit W3C Pointer Events
    /// Level 3 device kind, pointer ID, and optional telemetry.
    ///
    /// `PointerKind::Pen` routes through Rune's unified hover/pointer pipeline (`touch() == false`),
    /// driving `on_hover`, `on_pointer_move_local`, and held `on_drag` moves without touch scroll
    /// panning. Non-finite metrics are sanitized before delivery.
    #[inline]
    pub fn pointer_move_with(
        &mut self,
        x: f32,
        y: f32,
        kind: PointerKind,
        pointer_id: u64,
        metrics: Option<PointerMetrics>,
    ) {
        let telemetry = PointerTelemetry { kind, id: pointer_id, metrics };
        self.with_scoped_driver(|core, app| {
            core.with_pointer_telemetry(telemetry, |rt| rt.pointer_move(app, x, y));
        });
    }

    /// Presses the primary pointer button at `(x, y)` in logical view points with explicit device
    /// kind, pointer ID, and optional telemetry (`touch() == false` for `Mouse` and `Pen`).
    #[inline]
    pub fn pointer_down_with(
        &mut self,
        x: f32,
        y: f32,
        kind: PointerKind,
        pointer_id: u64,
        metrics: Option<PointerMetrics>,
    ) {
        let telemetry = PointerTelemetry { kind, id: pointer_id, metrics };
        self.with_scoped_driver(|core, app| {
            core.with_pointer_telemetry(telemetry, |rt| rt.pointer_down(app, x, y));
        });
    }

    /// Releases the primary pointer button at `(x, y)` in logical view points with explicit device
    /// kind, pointer ID, and optional telemetry.
    #[inline]
    pub fn pointer_up_with(
        &mut self,
        x: f32,
        y: f32,
        kind: PointerKind,
        pointer_id: u64,
        metrics: Option<PointerMetrics>,
    ) {
        let telemetry = PointerTelemetry { kind, id: pointer_id, metrics };
        self.with_scoped_driver(|core, app| {
            core.with_pointer_telemetry(telemetry, |rt| rt.pointer_up(app, x, y));
        });
    }

    /// Feeds one direct finger touch event at `(x, y)` in logical view points with optional
    /// [`PointerMetrics`] (pressure, contact size, etc.), keeping `touch() == true` and touch
    /// scroll-panning semantics.
    #[inline]
    pub fn touch_with_metrics(
        &mut self,
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time: f64,
        metrics: Option<PointerMetrics>,
    ) {
        let telemetry = PointerTelemetry::touch(id, metrics);
        self.with_scoped_driver(|core, app| {
            core.with_pointer_telemetry(telemetry, |rt| rt.touch(app, id, phase, x, y, time));
        });
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(any(test, target_os = "ios", target_os = "android")), allow(dead_code))]
    #[inline]
    pub(crate) fn dispatch_platform_pointer(
        &mut self,
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time: f64,
        telemetry: PointerTelemetry,
    ) {
        self.with_scoped_driver(|core, app| {
            core.dispatch_platform_pointer(app, id, phase, x, y, time, telemetry);
        });
    }
}