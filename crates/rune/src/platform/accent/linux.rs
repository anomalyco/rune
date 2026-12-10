use std::sync::Mutex;

use super::SystemAccent;
use crate::Color;

/// Validates and decodes an XDG Settings portal `org.freedesktop.appearance` `accent-color`
/// `(ddd)` sRGB triple into an opaque linear sRGB Rune [`Color`].
///
/// Per the XDG portal specification, every component must be finite and within `0.0..=1.0`; any
/// `NaN`, infinity, or out-of-range value returns `None` so callers ignore it and keep the
/// fallback accent.
pub(super) fn parse_xdg_accent_rgb(r: f64, g: f64, b: f64) -> Option<Color> {
    let decode = |v: f64| -> Option<f32> {
        if !(0.0..=1.0).contains(&v) {
            return None;
        }
        let clean = if v == 0.0 { 0.0 } else { v as f32 };
        Some(crate::color::srgb_decode(clean))
    };
    Some(Color {
        r: decode(r)?,
        g: decode(g)?,
        b: decode(b)?,
        a: 1.0,
    })
}

/// Unwraps an XDG `org.freedesktop.appearance` `accent-color` portal value (`(ddd)`), recursively
/// stripping nested `v` variants (`Read` wraps twice, `ReadOne` once).
#[cfg(all(target_os = "linux", feature = "dbus"))]
pub(crate) fn parse_portal_accent(value: &zbus::zvariant::Value<'_>) -> Option<Color> {
    use zbus::zvariant::Value;
    match value {
        Value::Structure(structure) => {
            let [Value::F64(r), Value::F64(g), Value::F64(b)] = structure.fields() else {
                return None;
            };
            parse_xdg_accent_rgb(*r, *g, *b)
        }
        Value::Value(inner) => parse_portal_accent(inner),
        _ => None,
    }
}

/// Thread-safe slot for the Linux XDG Settings portal's `accent-color`.
pub(crate) struct PortalAccent {
    current: Mutex<Option<SystemAccent>>,
}

impl PortalAccent {
    pub(crate) const fn new() -> Self {
        Self {
            current: Mutex::new(None),
        }
    }

    pub(crate) fn get(&self) -> Option<SystemAccent> {
        *self.current.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Stores a validated portal accent colour and returns `true` when the effective
    /// [`SystemAccent`] changed (including the first valid answer leaving `None`).
    pub(crate) fn record(&self, color: Color) -> bool {
        let next = SystemAccent::new(color, color);
        let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
        let prev = guard.replace(next);
        prev != Some(next)
    }

    #[cfg(test)]
    pub(super) fn record_rgb(&self, r: f64, g: f64, b: f64) -> bool {
        let Some(color) = parse_xdg_accent_rgb(r, g, b) else {
            return false;
        };
        self.record(color)
    }
}
