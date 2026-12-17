//! X11 XInput2 focus filtering, scroll valuators, fixed-point decoding, and button mapping.

use std::collections::HashMap;

use rune_x11::xinput::{self, NotifyDetail, NotifyMode};

use crate::event::MouseButton;

use super::connection::XConnection;

/// Filters spurious XI2 `FocusIn`/`FocusOut` notifications caused by active or passive grabs or
/// pointer crossings while preserving `Normal` and `WhileGrabbed` transitions.
pub(crate) const fn ignores_xinput2_focus(mode: NotifyMode, detail: NotifyDetail) -> bool {
    matches!(
        mode,
        NotifyMode::GRAB
            | NotifyMode::UNGRAB
            | NotifyMode::PASSIVE_GRAB
            | NotifyMode::PASSIVE_UNGRAB
    ) || matches!(detail, NotifyDetail::POINTER)
}

/// Converts an XI2 `Fp1616` fixed-point value to `f64`.
#[inline]
pub(crate) fn fp1616_to_f64(v: i32) -> f64 {
    f64::from(v) / 65536.0
}

/// Converts an XI2 `Fp3232` fixed-point value to `f64`.
#[inline]
pub(crate) fn fp3232_to_f64(v: xinput::Fp3232) -> f64 {
    f64::from(v.integral) + f64::from(v.frac) / (u64::from(u32::MAX) as f64 + 1.0)
}

/// Maps an X11 button number (1..N) to [`MouseButton`], returning `None` for scroll wheel buttons
/// `4..=7`.
pub(crate) const fn x11_button_to_mouse(button: u32) -> Option<MouseButton> {
    match button {
        1 => Some(MouseButton::Left),
        2 => Some(MouseButton::Middle),
        3 => Some(MouseButton::Right),
        4..=7 => None,
        8 => Some(MouseButton::Back),
        9 => Some(MouseButton::Forward),
        other => Some(MouseButton::Other(other as u16)),
    }
}

/// Scroll axis orientation tracked from XI2 `ScrollClass`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScrollAxis {
    Horizontal,
    Vertical,
}

/// Valuator state for smooth XI2 scrolling on one device.
#[derive(Debug, Clone)]
pub(crate) struct ValuatorInfo {
    pub(crate) axis: ScrollAxis,
    pub(crate) increment: f64,
    pub(crate) last_value: Option<f64>,
}

/// Per-device XI2 scroll valuator map keyed by `(source_device_id, valuator_number)`.
#[derive(Debug, Default)]
pub(crate) struct DeviceValuators {
    pub(crate) scroll: HashMap<(u16, u16), ValuatorInfo>,
}

impl DeviceValuators {
    /// Queries XI2 device classes to discover horizontal/vertical scroll valuators.
    pub(crate) fn refresh(&mut self, xconn: &XConnection) {
        self.scroll.clear();
        if xconn.xi2_opcode().is_none() {
            return;
        }
        let Ok(cookie) = xconn.xcb().xinput_xi_query_device(0u16 /* XIAllDevices */) else {
            return;
        };
        let Ok(reply) = cookie.reply() else {
            return;
        };
        for info in reply.infos {
            for class in info.classes {
                if let Some(scroll) = class.data.as_scroll() {
                    let axis = match scroll.scroll_type {
                        xinput::ScrollType::HORIZONTAL => ScrollAxis::Horizontal,
                        xinput::ScrollType::VERTICAL => ScrollAxis::Vertical,
                        _ => continue,
                    };
                    let inc = fp3232_to_f64(scroll.increment);
                    if inc.is_finite() && inc != 0.0 {
                        self.scroll.insert(
                            (info.deviceid, scroll.number),
                            ValuatorInfo { axis, increment: inc, last_value: None },
                        );
                    }
                }
            }
        }
    }

    pub(crate) fn reset_device(&mut self, device_id: u16) {
        for ((dev, _), val) in &mut self.scroll {
            if *dev == device_id {
                val.last_value = None;
            }
        }
    }
}