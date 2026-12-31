//! Scoped stylus telemetry and pure `tablet-v2` axis normalization helpers.
//!
//! Compiled unconditionally so cross-platform unit tests can exercise axis decoding and scoping on
//! any host OS; backends that do not emit stylus events never touch the thread-local slot.

#![forbid(unsafe_code)]

use std::cell::Cell;

/// Maximum wire magnitude for `zwp_tablet_tool_v2.pressure` (`0..=65535`) and
/// `zwp_tablet_tool_v2.slider` (`-65535..=65535`).
const TABLET_AXIS_MAX: f32 = 65_535.0;

/// Tool class reported by a tablet backend (such as `zwp_tablet_tool_v2.type`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StylusToolKind {
    /// Standard stylus tip (pen, brush, pencil, airbrush, or unspecified tool).
    #[default]
    Pen,
    /// Inverted eraser end of a stylus.
    Eraser,
    /// Tablet puck / mouse / lens cursor (routes as an ordinary mouse pointer).
    Mouse,
}

/// Normalized W3C Pointer Events Level 3 stylus telemetry attached to a single dispatched
/// [`crate::event::WindowEvent`].
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct StylusTelemetry {
    /// Stable backend-assigned tool identifier (`0` when unspecified).
    pub pointer_id: u64,
    /// Tool class (`Pen`, `Eraser`, or `Mouse`).
    pub tool: StylusToolKind,
    /// Normalized tip pressure in `[0.0, 1.0]`, or `None` if unreported.
    pub pressure: Option<f32>,
    /// Tilt along X in degrees, clamped to `[-90.0, 90.0]` (positive tilts right, `+X`).
    pub tilt_x: f32,
    /// Tilt along Y in degrees, clamped to `[-90.0, 90.0]` (positive tilts down, `+Y`).
    pub tilt_y: f32,
    /// Clockwise barrel rotation in degrees, wrapped into `[0.0, 360.0)`.
    pub twist: f32,
    /// Normalized tangential pressure (airbrush slider) in `[-1.0, 1.0]`, or `None` if unreported.
    pub tangential_pressure: Option<f32>,
    /// Whether the primary stylus barrel button (`BTN_STYLUS`) is held.
    pub barrel: bool,
}

#[inline]
fn clean_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

/// Normalizes a `zwp_tablet_tool_v2.pressure` wire value (`0..=65535`) into `[0.0, 1.0]`.
#[inline]
pub fn normalize_tablet_pressure(raw: u32) -> f32 {
    clean_zero((raw.min(65_535) as f32) / TABLET_AXIS_MAX)
}

/// Normalizes a `zwp_tablet_tool_v2.slider` wire value (`-65535..=65535`) into `[-1.0, 1.0]`.
#[inline]
pub fn normalize_tablet_slider(raw: i32) -> f32 {
    clean_zero((raw.clamp(-65_535, 65_535) as f32) / TABLET_AXIS_MAX)
}

/// Clamps a finite `zwp_tablet_tool_v2.tilt` angle in degrees into `[-90.0, 90.0]`.
#[inline]
pub fn normalize_tablet_tilt(degrees: f64) -> f32 {
    if degrees.is_finite() { clean_zero(degrees.clamp(-90.0, 90.0) as f32) } else { 0.0 }
}

/// Wraps a finite `zwp_tablet_tool_v2.rotation` angle in degrees into `[0.0, 360.0)`.
#[inline]
pub fn normalize_tablet_rotation(degrees: f64) -> f32 {
    if !degrees.is_finite() {
        return 0.0;
    }
    let wrapped = degrees.rem_euclid(360.0) as f32;
    if !wrapped.is_finite() || wrapped >= 360.0 || wrapped == 0.0 { 0.0 } else { wrapped }
}

/// Unflushed axis updates accumulated within one `zwp_tablet_tool_v2` hardware frame.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct PendingStylusAxes {
    pressure: Option<u32>,
    tilt: Option<(f64, f64)>,
    rotation: Option<f64>,
    slider: Option<i32>,
}

impl PendingStylusAxes {
    /// Records a raw `pressure` event (`0..=65535`).
    #[inline]
    pub fn set_pressure(&mut self, pressure: u32) {
        self.pressure = Some(pressure);
    }

    /// Records a `tilt` event in degrees, ignoring non-finite samples.
    #[inline]
    pub fn set_tilt(&mut self, tilt_x: f64, tilt_y: f64) {
        if tilt_x.is_finite() && tilt_y.is_finite() {
            self.tilt = Some((tilt_x, tilt_y));
        }
    }

    /// Records a `rotation` event in degrees, ignoring non-finite samples.
    #[inline]
    pub fn set_rotation(&mut self, degrees: f64) {
        if degrees.is_finite() {
            self.rotation = Some(degrees);
        }
    }

    /// Records a raw `slider` event (`-65535..=65535`).
    #[inline]
    pub fn set_slider(&mut self, position: i32) {
        self.slider = Some(position);
    }
}

/// Persistent per-tool decoded stylus axis state across `zwp_tablet_tool_v2.frame` batches.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct TabletToolAxes {
    tool: StylusToolKind,
    pressure: Option<f32>,
    tilt_x: f32,
    tilt_y: f32,
    twist: f32,
    tangential_pressure: Option<f32>,
    barrel: bool,
}

impl TabletToolAxes {
    /// Sets the tool's static class (advertised once before `zwp_tablet_tool_v2.done`).
    #[inline]
    pub fn set_tool_kind(&mut self, tool: StylusToolKind) {
        self.tool = tool;
    }

    /// Applies one frame's pending axis updates, returning `true` if any decoded value changed.
    pub fn apply(&mut self, pending: PendingStylusAxes) -> bool {
        let mut changed = false;
        if let Some(raw) = pending.pressure {
            let next = Some(normalize_tablet_pressure(raw));
            if self.pressure != next {
                self.pressure = next;
                changed = true;
            }
        }
        if let Some((tx, ty)) = pending.tilt {
            let (nx, ny) = (normalize_tablet_tilt(tx), normalize_tablet_tilt(ty));
            if self.tilt_x != nx || self.tilt_y != ny {
                self.tilt_x = nx;
                self.tilt_y = ny;
                changed = true;
            }
        }
        if let Some(deg) = pending.rotation {
            let next = normalize_tablet_rotation(deg);
            if self.twist != next {
                self.twist = next;
                changed = true;
            }
        }
        if let Some(raw) = pending.slider {
            let next = Some(normalize_tablet_slider(raw));
            if self.tangential_pressure != next {
                self.tangential_pressure = next;
                changed = true;
            }
        }
        changed
    }

    /// Updates whether the primary barrel button (`BTN_STYLUS`) is held.
    #[inline]
    pub fn set_barrel(&mut self, pressed: bool) {
        self.barrel = pressed;
    }

    /// Clears residual contact pressure to `0.0` on tip lift when pressure was previously reported.
    #[inline]
    pub fn on_tip_up(&mut self) {
        if self.pressure.is_some() {
            self.pressure = Some(0.0);
        }
    }

    /// Clears transient per-proximity axes and barrel state while keeping the static tool kind.
    #[inline]
    pub fn reset_proximity(&mut self) {
        let tool = self.tool;
        *self = Self { tool, ..Self::default() };
    }

    /// Returns a [`StylusTelemetry`] snapshot tagged with `pointer_id`.
    #[inline]
    pub const fn snapshot(&self, pointer_id: u64) -> StylusTelemetry {
        StylusTelemetry {
            pointer_id,
            tool: self.tool,
            pressure: self.pressure,
            tilt_x: self.tilt_x,
            tilt_y: self.tilt_y,
            twist: self.twist,
            tangential_pressure: self.tangential_pressure,
            barrel: self.barrel,
        }
    }
}

rune_core::tls::thread_local! {
    static CURRENT_STYLUS: Cell<Option<StylusTelemetry>> = const { Cell::new(None) };
}

struct StylusScopeGuard(Option<StylusTelemetry>);

impl Drop for StylusScopeGuard {
    fn drop(&mut self) {
        CURRENT_STYLUS.with(|slot| slot.set(self.0));
    }
}

/// Returns the [`StylusTelemetry`] scoped to the [`crate::event::WindowEvent`] currently being
/// dispatched on this thread, or `None` for ordinary mouse, touch, and non-pointer events.
#[inline]
pub fn current_stylus_telemetry() -> Option<StylusTelemetry> {
    CURRENT_STYLUS.with(Cell::get)
}

/// Runs `f` with `telemetry` installed as [`current_stylus_telemetry`], restoring the prior value
/// when `f` returns or unwinds.
#[inline]
pub fn with_stylus_telemetry<R>(telemetry: Option<StylusTelemetry>, f: impl FnOnce() -> R) -> R {
    let prev = CURRENT_STYLUS.with(|slot| slot.replace(telemetry));
    let _guard = StylusScopeGuard(prev);
    f()
}

#[cfg(test)]
#[path = "stylus_tests.rs"]
mod tests;
