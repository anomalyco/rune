//! Scoped W3C Pointer Events Level 3 telemetry tracking and unified pen/pointer routing.

use crate::el::{PointerKind, PointerMetrics, PointerTelemetry};
use crate::TouchPhase;

use super::*;

/// Resolved cursor shape and hovered element geometry in logical window points (`to_window`),
/// used by native pointer-region hosts such as iPadOS `UIPointerInteraction`.
#[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct PointerTarget {
    pub cursor: crate::el::Cursor,
    /// Stable node or inline-link identity (`0` when over empty background or override).
    pub target_id: u64,
    /// Clipped element bounding box `[x, y, w, h]` in logical window points.
    pub rect: Option<[f32; 4]>,
    /// Element corner radius in logical window points (`>= 0.0`).
    pub corner_radius: f32,
    /// Preferred vertical I-beam length in logical window points when `cursor == Cursor::Text`.
    pub beam_length: Option<f32>,
}

/// Active and last-observed pointer telemetry stored on `PointerState`.
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)] pub struct TelemetryState {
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
    #[doc(hidden)] pub fn current_telemetry(&self) -> PointerTelemetry {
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
    #[doc(hidden)] pub fn current_telemetry_with_touch(&self, touch: bool) -> PointerTelemetry {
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
    #[doc(hidden)] pub fn drag_telemetry(&self, prev: PointerTelemetry) -> PointerTelemetry {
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
    #[doc(hidden)] pub fn metrics_changed(&self) -> bool {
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
    #[doc(hidden)] pub fn with_pointer_telemetry<R>(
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
    #[doc(hidden)] pub fn scoped_pointer_telemetry(&self) -> Option<PointerTelemetry> {
        self.pointer.telemetry.active
    }

    /// Replaces the scoped telemetry slot directly, returning the prior value.
    #[inline]
    #[cfg_attr(not(any(target_os = "windows", target_arch = "wasm32")), allow(dead_code))]
    #[doc(hidden)] pub fn replace_pointer_telemetry(
        &mut self,
        next: Option<PointerTelemetry>,
    ) -> Option<PointerTelemetry> {
        std::mem::replace(&mut self.pointer.telemetry.active, next.map(PointerTelemetry::sanitized))
    }

    /// Routes a phased non-touch pointer event (`PointerKind::Pen` or `PointerKind::Mouse`)
    /// through Rune's unified hover/pointer pipeline (`touch() == false`,
    /// `PrimaryPointer::Hover`).
    #[doc(hidden)] pub fn dispatch_phased_pointer(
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
    #[doc(hidden)] pub fn dispatch_mapped_phased_pointer(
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
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[doc(hidden)] pub fn dispatch_platform_pointer(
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

    /// Routes a platform hover move (e.g. Android `onHoverEvent` or iPadOS
    /// `UIHoverGestureRecognizer` for stylus or mouse) through hover observation while preserving
    /// pointer kind, ID, and metrics.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), target_os = "android", target_os = "ios")), allow(dead_code))]
    #[doc(hidden)] pub fn dispatch_platform_hover(
        &mut self,
        app: &dyn ViewDriver,
        x: f32,
        y: f32,
        telemetry: PointerTelemetry,
    ) -> bool {
        self.with_pointer_telemetry(telemetry, |rt| rt.observe_pointer(app, x, y))
    }

    /// Maps a logical window-point hover move `(x, y)` through the installed pointer map (or
    /// default [`Self::zoom`]), divides reported contact size by [`Self::zoom`], and routes it
    /// with explicit W3C pointer telemetry, leaving hover when mapped off-plane (`None`).
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), target_os = "android", target_os = "ios")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn dispatch_window_hover(
        &mut self,
        app: &dyn ViewDriver,
        x: f32,
        y: f32,
        telemetry: PointerTelemetry,
    ) -> bool {
        match self.map_window_point(app, x, y) {
            Some((vx, vy)) => {
                let scaled = PointerTelemetry {
                    metrics: telemetry.metrics.map(|m| m.div_contact_size(self.zoom())),
                    ..telemetry
                };
                self.dispatch_platform_hover(app, vx, vy, scaled)
            }
            None => self.observe_pointer_leave(),
        }
    }

    /// Maps a logical window-point touch or stylus event `(x, y)` through the installed pointer
    /// map (or default [`Self::zoom`]), divides reported contact size by [`Self::zoom`] for touch
    /// and stylus contacts, and routes finger contacts through the touch pipeline while routing
    /// stylus and indirect pointers through the unified hover/pointer pipeline.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), target_os = "android", target_os = "ios")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn dispatch_window_platform_pointer(
        &mut self,
        app: &mut dyn AppDriver,
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time: f64,
        telemetry: PointerTelemetry,
    ) -> bool {
        let mapped = self.map_window_point(app, x, y);
        let scaled = if matches!(telemetry.kind, PointerKind::Touch | PointerKind::Pen) {
            let zoom = self.zoom();
            PointerTelemetry {
                metrics: telemetry.metrics.map(|m| m.div_contact_size(zoom)),
                ..telemetry
            }
        } else {
            telemetry
        };
        if scaled.kind == PointerKind::Touch {
            self.with_pointer_telemetry(scaled, |rt| {
                rt.dispatch_mapped_touch(app, id, phase, mapped, time, cx::PrimaryPointer::Touch)
            })
        } else {
            self.dispatch_mapped_phased_pointer(app, phase, mapped, scaled)
        }
    }

    /// Resolves the hovered cursor and element geometry in logical window points (`to_window`)
    /// at view point `(x, y)`, for hosts with native pointer regions (such as iPadOS
    /// `UIPointerInteraction`).
    #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn pointer_target_at(&self, x: f32, y: f32) -> PointerTarget {
        if !self.in_viewport(x, y) {
            return PointerTarget::default();
        }
        if let Some(override_cursor) = self.pointer.cursor_override {
            return PointerTarget { cursor: override_cursor, ..PointerTarget::default() };
        }
        if let Some(pan) = self.autoscroll_cursor() {
            return PointerTarget { cursor: pan, ..PointerTarget::default() };
        }
        let (cursor, owner, link_idx) = self.resolve_cursor_at(x, y);
        let Some(i) = owner else {
            return PointerTarget { cursor, ..PointerTarget::default() };
        };
        let n = self.tree.node(i);
        let target_id = match link_idx {
            Some(k) => n.id.0 ^ ((k as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15)),
            None => n.id.0,
        };
        let zoom = self.zoom();
        let drawn_scale = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0);
        let node_edges = self.node_conservative_screen_rect(i).map(|(r, _)| r);
        let view_edges = if let Some(k) = link_idx {
            let boxes = self.link_boxes_for(i, k, self.drawn_edges(i));
            let hit_box = boxes
                .iter()
                .find(|&&(_, r)| contains(r, x, y))
                .or_else(|| boxes.first())
                .map(|&(_, r)| r);
            match (hit_box, node_edges) {
                (Some(lb), Some(ne)) => {
                    let clipped = crate::runtime::rect::intersect(lb, ne);
                    (clipped[0] < clipped[2] && clipped[1] < clipped[3]).then_some(clipped)
                }
                (Some(lb), None) => Some(lb),
                (None, ne) => ne,
            }
        } else {
            node_edges
        };
        let rect = view_edges.and_then(|e| {
            let w = self.to_window(e);
            let rw = w[2] - w[0];
            let rh = w[3] - w[1];
            (w.iter().all(|v| v.is_finite()) && rw > 0.0 && rh > 0.0)
                .then_some([w[0], w[1], rw, rh])
        });
        let corner_radius = if link_idx.is_some() {
            4.0 * zoom
        } else {
            let radii = self
                .scene
                .presented(n.id)
                .map_or_else(|| n.vis.radii(), |p| p.radius.0);
            let max_r = radii.into_iter().fold(0.0f32, f32::max);
            if max_r.is_finite() && max_r > 0.0 { max_r * drawn_scale * zoom } else { 0.0 }
        };
        let beam_length = (cursor == crate::el::Cursor::Text)
            .then(|| {
                n.text_spec()
                    .map(|spec| spec.style.line_px() * drawn_scale * zoom)
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .or_else(|| rect.map(|r| r[3]))
            })
            .flatten();
        PointerTarget { cursor, target_id, rect, corner_radius, beam_length }
    }

    /// Resolves the hovered [`PointerTarget`] at the current runtime pointer position.
    #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn current_pointer_target(&self) -> PointerTarget {
        match self.pointer.pos {
            Some((x, y)) => self.pointer_target_at(x, y),
            None => PointerTarget::default(),
        }
    }
}

impl<S: 'static> Runtime<S> {
    /// Moves the pointer to `(x, y)` in logical view points with explicit W3C Pointer Events
    /// Level 3 device kind, pointer ID, and optional telemetry.
    ///
    /// `PointerKind::Pen` routes through Rune's unified hover/pointer pipeline (`touch() == false`),
    /// driving `on_hover`, `on_pointer_move_local`, and held `on_drag` moves without touch scroll
    /// panning. Non-finite metrics are sanitized before delivery.
    pub fn pointer_move_with(
        &mut self,
        x: f32,
        y: f32,
        kind: PointerKind,
        pointer_id: u64,
        metrics: Option<PointerMetrics>,
    ) {
        let telemetry = PointerTelemetry {
            kind,
            id: pointer_id,
            metrics,
        };
        self.run_scoped_driver_dyn(&mut |core, app| {
            core.with_pointer_telemetry(telemetry, |rt| rt.pointer_move(app, x, y));
        });
    }

    /// Presses the primary pointer button at `(x, y)` in logical view points with explicit device
    /// kind, pointer ID, and optional telemetry (`touch() == false` for `Mouse` and `Pen`).
    pub fn pointer_down_with(
        &mut self,
        x: f32,
        y: f32,
        kind: PointerKind,
        pointer_id: u64,
        metrics: Option<PointerMetrics>,
    ) {
        let telemetry = PointerTelemetry {
            kind,
            id: pointer_id,
            metrics,
        };
        self.run_scoped_driver_dyn(&mut |core, app| {
            core.with_pointer_telemetry(telemetry, |rt| rt.pointer_down(app, x, y));
        });
    }

    /// Releases the primary pointer button at `(x, y)` in logical view points with explicit device
    /// kind, pointer ID, and optional telemetry.
    pub fn pointer_up_with(
        &mut self,
        x: f32,
        y: f32,
        kind: PointerKind,
        pointer_id: u64,
        metrics: Option<PointerMetrics>,
    ) {
        let telemetry = PointerTelemetry {
            kind,
            id: pointer_id,
            metrics,
        };
        self.run_scoped_driver_dyn(&mut |core, app| {
            core.with_pointer_telemetry(telemetry, |rt| rt.pointer_up(app, x, y));
        });
    }

    /// Feeds one direct finger touch event at `(x, y)` in logical view points with optional
    /// [`PointerMetrics`] (pressure, contact size, etc.), keeping `touch() == true` and touch
    /// scroll-panning semantics.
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
        self.run_scoped_driver_dyn(&mut |core, app| {
            core.with_pointer_telemetry(telemetry, |rt| rt.touch(app, id, phase, x, y, time));
        });
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[doc(hidden)]
    pub fn dispatch_platform_pointer(
        &mut self,
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time: f64,
        telemetry: PointerTelemetry,
    ) {
        self.run_scoped_driver_dyn(&mut |core, app| {
            core.dispatch_platform_pointer(app, id, phase, x, y, time, telemetry);
        });
    }

    /// Maps a logical window-point hover move `(x, y)` through the installed pointer map (or
    /// default [`Self::zoom`]) and routes it with explicit W3C pointer telemetry, leaving hover
    /// when mapped off-plane (`None`).
    #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
    #[doc(hidden)]
    pub fn dispatch_window_hover(
        &mut self,
        x: f32,
        y: f32,
        telemetry: PointerTelemetry,
    ) -> bool {
        let mut out = false;
        self.run_scoped_driver_dyn(&mut |core, app| {
            out = core.dispatch_window_hover(app, x, y, telemetry);
        });
        out
    }

    /// Maps a logical window-point touch or stylus event `(x, y)` through the installed pointer
    /// map (or default [`Self::zoom`]) and routes finger contacts through the touch pipeline
    /// while routing stylus and indirect pointers through the unified hover/pointer pipeline.
    #[allow(clippy::too_many_arguments)]
    #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
    #[doc(hidden)]
    pub fn dispatch_window_platform_pointer(
        &mut self,
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time: f64,
        telemetry: PointerTelemetry,
    ) -> bool {
        let mut out = false;
        self.run_scoped_driver_dyn(&mut |core, app| {
            out = core.dispatch_window_platform_pointer(app, id, phase, x, y, time, telemetry);
        });
        out
    }

    /// Resolves the hovered element's cursor and geometry in logical window points at window
    /// point `(x, y)` (mapped through the installed pointer map or default [`Self::zoom`]).
    #[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn pointer_target_at_window(&self, x: f32, y: f32) -> PointerTarget {
        let (core, app) = self.split();
        match core.map_window_point(&app, x, y) {
            Some((vx, vy)) => core.pointer_target_at(vx, vy),
            None => PointerTarget::default(),
        }
    }
}
