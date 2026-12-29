//! X11 XInput2 focus filtering, scroll valuators, fixed-point decoding, and button mapping.

use rune_core::FxHashMap;
use rune_x11::xinput::{self, NotifyDetail, NotifyMode};
use rune_x11::{NONE, ReplyCookie, xproto};

use crate::event::{MouseButton, MouseScrollSource};

use super::connection::XConnection;

/// XI2 `XITouchClass` identifier (`XI2.h`).
const XI_TOUCH_CLASS: u16 = 8;
/// XI2 `XISlavePointer` device type (`XI2.h`).
const XI_SLAVE_POINTER: u16 = 3;
/// XI2 `XIFloatingSlave` device type (`XI2.h`).
const XI_FLOATING_SLAVE: u16 = 5;

const TOUCHPAD_PROP_NAMES: [&[u8]; 9] = [
    b"libinput Tapping Enabled",
    b"libinput Tapping Enabled Default",
    b"libinput Click Method Enabled",
    b"libinput Disable While Typing Enabled",
    b"libinput Tap-and-Drag Enabled",
    b"Synaptics Off",
    b"Synaptics Two-Finger Scrolling",
    b"Synaptics Edge Scrolling",
    b"Synaptics Tap Action",
];

const WHEEL_PROP_NAMES: [&[u8]; 3] = [
    b"libinput High Resolution Wheel Scroll Enabled",
    b"libinput Button Scrolling Button",
    b"libinput Button Scrolling Button Default",
];

/// X11 device-property atoms used to distinguish touchpads from mouse wheels.
///
/// Interned with `only_if_exists = true` (mapping `NONE` to `None`) so absent atoms never match
/// `0` and never pollute the X server atom table.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScrollPropertyAtoms {
    pub(crate) touchpad: [Option<u32>; TOUCHPAD_PROP_NAMES.len()],
    pub(crate) wheel: [Option<u32>; WHEEL_PROP_NAMES.len()],
}

fn resolve_existing_atom(cookie: Option<ReplyCookie<'_, xproto::InternAtomReply>>) -> Option<u32> {
    let atom = cookie?.reply().ok()?.atom;
    (atom != NONE).then_some(atom)
}

/// Classifies an X11 XI2 scrolling device's physical source from `XITouchClass` presence and its
/// `XIListProperties` atoms. Touchpad indicators are checked before mouse-wheel indicators so
/// touchpads stay direct 1:1.
pub(crate) fn classify_scroll_source(
    has_touch_class: bool,
    props: &[u32],
    atoms: &ScrollPropertyAtoms,
) -> MouseScrollSource {
    if has_touch_class || atoms.touchpad.iter().flatten().any(|atom| props.contains(atom)) {
        MouseScrollSource::Touchpad
    } else if atoms.wheel.iter().flatten().any(|atom| props.contains(atom)) {
        MouseScrollSource::Wheel
    } else {
        MouseScrollSource::Unknown
    }
}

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

/// Per-device XI2 scroll valuator map keyed by `(source_device_id, valuator_number)` and
/// classified physical scroll-device source per slave device ID.
#[derive(Debug, Default)]
pub(crate) struct DeviceValuators {
    pub(crate) scroll: FxHashMap<(u16, u16), ValuatorInfo>,
    pub(crate) sources: FxHashMap<u16, MouseScrollSource>,
}

fn find_valuator_value(classes: &[xinput::DeviceClass], number: u16) -> Option<f64> {
    classes.iter().find_map(|c| {
        let val = c.data.as_valuator()?;
        if val.number == number {
            let v = fp3232_to_f64(val.value);
            v.is_finite().then_some(v)
        } else {
            None
        }
    })
}

impl DeviceValuators {
    /// Replaces scroll valuator entries for `device_id` from `classes`, seeding each scroll
    /// valuator's `last_value` from its matching `ValuatorClass` position. Returns
    /// `(has_scroll, has_touch_class)`.
    pub(crate) fn update_device_classes(
        &mut self,
        device_id: u16,
        classes: &[xinput::DeviceClass],
    ) -> (bool, bool) {
        self.scroll.retain(|&(dev, _), _| dev != device_id);
        let mut has_scroll = false;
        let mut has_touch_class = false;
        for class in classes {
            if class.type_ == XI_TOUCH_CLASS {
                has_touch_class = true;
            }
            if let Some(scroll) = class.data.as_scroll() {
                let axis = match scroll.scroll_type {
                    xinput::ScrollType::HORIZONTAL => ScrollAxis::Horizontal,
                    xinput::ScrollType::VERTICAL => ScrollAxis::Vertical,
                    _ => continue,
                };
                let inc = fp3232_to_f64(scroll.increment);
                if inc.is_finite() && inc != 0.0 {
                    has_scroll = true;
                    let last_value = find_valuator_value(classes, scroll.number);
                    self.scroll.insert(
                        (device_id, scroll.number),
                        ValuatorInfo { axis, increment: inc, last_value },
                    );
                }
            }
        }
        (has_scroll, has_touch_class)
    }

    /// Rebuilds the scroll valuator map from an `XIQueryDevice` reply, seeding each scroll
    /// valuator's `last_value` from its matching `ValuatorClass` position, and returns
    /// `(device_id, has_touch_class)` candidates for source classification.
    pub(crate) fn apply_query_device_infos(
        &mut self,
        infos: &[xinput::XIDeviceInfo],
    ) -> Vec<(u16, bool)> {
        self.scroll.clear();
        self.sources.clear();
        let mut candidates = Vec::new();
        for info in infos {
            let (has_scroll, has_touch_class) =
                self.update_device_classes(info.deviceid, &info.classes);
            if has_scroll && matches!(info.type_, XI_SLAVE_POINTER | XI_FLOATING_SLAVE) {
                candidates.push((info.deviceid, has_touch_class));
            }
        }
        candidates
    }

    /// Applies an inline `XI_DeviceChanged` event to its target device (`sourceid`, falling back
    /// to `deviceid` when `sourceid == 0`) without disturbing unrelated devices. Returns
    /// `Some((device_id, has_touch_class))` when the device needs `XIListProperties` source
    /// classification (newly scrolling device or `XIDeviceChange`).
    pub(crate) fn apply_device_changed_event(
        &mut self,
        ev: &xinput::DeviceChangedEvent,
    ) -> Option<(u16, bool)> {
        let target_id = if ev.sourceid != 0 { ev.sourceid } else { ev.deviceid };
        let was_known = self.scroll.keys().any(|&(dev, _)| dev == target_id);
        let (has_scroll, has_touch_class) = self.update_device_classes(target_id, &ev.classes);
        if !has_scroll {
            self.sources.remove(&target_id);
            None
        } else if !was_known || ev.reason == xinput::ChangeReason::DEVICE_CHANGE {
            Some((target_id, has_touch_class))
        } else {
            None
        }
    }

    /// Updates `last_value` for every tracked scroll valuator from a fresh `XIQueryDevice` reply,
    /// falling back to `None` for any valuator missing from the reply so stale positions cannot
    /// produce a jump delta.
    pub(crate) fn sync_positions_from_infos(&mut self, infos: &[xinput::XIDeviceInfo]) {
        for (&(dev, num), val) in &mut self.scroll {
            val.last_value = infos
                .iter()
                .find(|info| info.deviceid == dev)
                .and_then(|info| find_valuator_value(&info.classes, num));
        }
    }

    fn classify_device_sources(&mut self, xconn: &XConnection, candidates: &[(u16, bool)]) {
        if candidates.is_empty() {
            return;
        }
        let xcb = xconn.xcb();
        // Pipeline atom lookups and `XIListProperties` calls into a single X11 round trip.
        let touchpad_cookies = TOUCHPAD_PROP_NAMES.map(|name| xcb.intern_atom(true, name).ok());
        let wheel_cookies = WHEEL_PROP_NAMES.map(|name| xcb.intern_atom(true, name).ok());
        let prop_cookies: Vec<_> = candidates
            .iter()
            .map(|&(id, has_touch)| (id, has_touch, xcb.xinput_xi_list_properties(id).ok()))
            .collect();
        let atoms = ScrollPropertyAtoms {
            touchpad: touchpad_cookies.map(resolve_existing_atom),
            wheel: wheel_cookies.map(resolve_existing_atom),
        };
        for (id, has_touch, cookie) in prop_cookies {
            let reply = cookie.and_then(|c| c.reply().ok());
            let props = reply.as_ref().map_or(&[][..], |r| r.properties.as_slice());
            let source = classify_scroll_source(has_touch, props, &atoms);
            if source != MouseScrollSource::Unknown {
                self.sources.insert(id, source);
            } else {
                self.sources.remove(&id);
            }
        }
    }

    /// Queries XI2 device classes to discover horizontal/vertical scroll valuators, seed their
    /// current positions, and classify each scrolling slave pointer as a wheel, touchpad, or
    /// unknown source.
    pub(crate) fn refresh(&mut self, xconn: &XConnection) {
        self.scroll.clear();
        self.sources.clear();
        if xconn.xi2_opcode().is_none() {
            return;
        }
        let Ok(cookie) = xconn.xcb().xinput_xi_query_device(0u16 /* XIAllDevices */) else {
            return;
        };
        let Ok(reply) = cookie.reply() else {
            return;
        };
        let candidates = self.apply_query_device_infos(&reply.infos);
        self.classify_device_sources(xconn, &candidates);
    }

    /// Handles `XI_DeviceChanged` using its inline class list (avoiding a synchronous
    /// `XIQueryDevice` round-trip that would race with an immediately following `XI_Motion`).
    pub(crate) fn on_device_changed(
        &mut self,
        ev: &xinput::DeviceChangedEvent,
        xconn: &XConnection,
    ) {
        if let Some(candidate) = self.apply_device_changed_event(ev) {
            self.classify_device_sources(xconn, &[candidate]);
        }
    }

    /// Re-syncs tracked scroll valuator positions from the X server when the pointer enters a
    /// window so the first scroll step after entry is preserved without jumping across scrolls
    /// performed outside the window. Falls back to clearing saved positions if `XIQueryDevice`
    /// fails.
    pub(crate) fn sync_on_enter(&mut self, xconn: &XConnection) {
        if self.scroll.is_empty() {
            return;
        }
        if xconn.xi2_opcode().is_some()
            && let Ok(cookie) = xconn.xcb().xinput_xi_query_device(0u16 /* XIAllDevices */)
            && let Ok(reply) = cookie.reply()
        {
            self.sync_positions_from_infos(&reply.infos);
            return;
        }
        for val in self.scroll.values_mut() {
            val.last_value = None;
        }
    }

    #[inline]
    pub(crate) fn source_of(&self, sourceid: u16) -> MouseScrollSource {
        self.sources.get(&sourceid).copied().unwrap_or(MouseScrollSource::Unknown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_scroll_source_distinguishes_touchpad_wheel_and_unknown() {
        let mut atoms = ScrollPropertyAtoms::default();
        atoms.touchpad[0] = Some(10); // libinput Tapping Enabled
        atoms.touchpad[6] = Some(16); // Synaptics Two-Finger Scrolling
        atoms.wheel[0] = Some(20); // libinput High Resolution Wheel Scroll Enabled
        atoms.wheel[1] = Some(21); // libinput Button Scrolling Button

        assert_eq!(classify_scroll_source(false, &[10], &atoms), MouseScrollSource::Touchpad);
        assert_eq!(classify_scroll_source(false, &[10, 21], &atoms), MouseScrollSource::Touchpad);
        assert_eq!(classify_scroll_source(true, &[], &atoms), MouseScrollSource::Touchpad);
        assert_eq!(classify_scroll_source(true, &[20], &atoms), MouseScrollSource::Touchpad);
        assert_eq!(classify_scroll_source(false, &[16], &atoms), MouseScrollSource::Touchpad);
        assert_eq!(classify_scroll_source(false, &[21], &atoms), MouseScrollSource::Wheel);
        assert_eq!(classify_scroll_source(false, &[20], &atoms), MouseScrollSource::Wheel);
        assert_eq!(classify_scroll_source(false, &[999], &atoms), MouseScrollSource::Unknown);
        assert_eq!(classify_scroll_source(false, &[NONE], &atoms), MouseScrollSource::Unknown);
        assert_eq!(
            classify_scroll_source(false, &[10, 20], &ScrollPropertyAtoms::default()),
            MouseScrollSource::Unknown,
        );
        assert_eq!(
            classify_scroll_source(true, &[], &ScrollPropertyAtoms::default()),
            MouseScrollSource::Touchpad,
        );
        assert_eq!(DeviceValuators::default().source_of(7), MouseScrollSource::Unknown);
    }
}