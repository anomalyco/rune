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

/// Filters spurious core X11 `FocusIn`/`FocusOut` notifications caused by grabs or pointer
/// crossings while preserving `Normal` and `WhileGrabbed` transitions.
pub(crate) const fn ignores_core_focus(
    mode: xproto::NotifyMode,
    detail: xproto::NotifyDetail,
) -> bool {
    matches!(mode, xproto::NotifyMode::GRAB | xproto::NotifyMode::UNGRAB)
        || matches!(detail, xproto::NotifyDetail::POINTER)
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

/// Returns `true` when an XI2 `DeviceChanged` event reports an actual capability change rather than
/// a master pointer/keyboard switching between existing slave devices (`XISlaveSwitch`).
///
/// Scroll valuators are keyed by slave `sourceid`, and `XI_Hierarchy` refreshes the map when slaves
/// are added, removed, enabled, or disabled. Refreshing on `XISlaveSwitch` would drop or race the
/// incoming slave's scroll baseline against the `XI_Motion` event queued right behind it (for
/// example on XWayland when moving the pointer and then turning the mouse wheel).
#[inline]
pub(crate) const fn should_refresh_on_device_changed(ev: &xinput::DeviceChangedEvent) -> bool {
    ev.reason.0 != xinput::ChangeReason::SLAVE_SWITCH.0
}

/// Per-device XI2 scroll valuator map keyed by `(source_device_id, valuator_number)` and
/// classified physical scroll-device source per slave device ID.
#[derive(Debug, Default)]
pub(crate) struct DeviceValuators {
    pub(crate) scroll: FxHashMap<(u16, u16), ValuatorInfo>,
    pub(crate) sources: FxHashMap<u16, MouseScrollSource>,
}

impl DeviceValuators {
    /// Queries XI2 device classes to discover horizontal/vertical scroll valuators (seeded with
    /// each axis's current `XIValuatorClass` position) and classify each scrolling slave pointer as
    /// a wheel, touchpad, or unknown source.
    pub(crate) fn refresh(&mut self, xconn: &XConnection) {
        self.scroll.clear();
        self.sources.clear();
        if xconn.xi2_opcode().is_none() {
            return;
        }
        let xcb = xconn.xcb();
        let Ok(cookie) = xcb.xinput_xi_query_device(0u16 /* XIAllDevices */) else {
            return;
        };
        let Ok(reply) = cookie.reply() else {
            return;
        };
        let candidates = self.apply_device_infos(&reply.infos);
        if candidates.is_empty() {
            return;
        }
        // Pipeline atom lookups and `XIListProperties` calls into a single X11 round trip.
        let touchpad_cookies = TOUCHPAD_PROP_NAMES.map(|name| xcb.intern_atom(true, name).ok());
        let wheel_cookies = WHEEL_PROP_NAMES.map(|name| xcb.intern_atom(true, name).ok());
        let prop_cookies: Vec<_> = candidates
            .into_iter()
            .map(|(id, has_touch)| (id, has_touch, xcb.xinput_xi_list_properties(id).ok()))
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
            }
        }
    }

    #[inline]
    pub(crate) fn source_of(&self, sourceid: u16) -> MouseScrollSource {
        self.sources.get(&sourceid).copied().unwrap_or(MouseScrollSource::Unknown)
    }

    /// Replaces tracked scroll valuators from `XIQueryDevice` infos, seeding each axis's
    /// `last_value` from its matching `XIValuatorClass` regardless of class order, and returns
    /// `(deviceid, has_touch_class)` for scrolling slave/floating pointers that need source
    /// classification.
    pub(crate) fn apply_device_infos(&mut self, infos: &[xinput::XIDeviceInfo]) -> Vec<(u16, bool)> {
        self.scroll.clear();
        let mut candidates = Vec::new();
        for info in infos {
            let mut has_scroll = false;
            let mut has_touch_class = false;
            for class in &info.classes {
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
                        self.scroll.insert(
                            (info.deviceid, scroll.number),
                            ValuatorInfo { axis, increment: inc, last_value: None },
                        );
                    }
                }
            }
            if has_scroll {
                for class in &info.classes {
                    if let Some(val) = class.data.as_valuator()
                        && let Some(entry) = self.scroll.get_mut(&(info.deviceid, val.number))
                    {
                        entry.last_value = Some(fp3232_to_f64(val.value));
                    }
                }
                if matches!(info.type_, XI_SLAVE_POINTER | XI_FLOATING_SLAVE) {
                    candidates.push((info.deviceid, has_touch_class));
                }
            }
        }
        candidates
    }

    /// Re-seeds `last_value` for all tracked scroll valuators from the server's current
    /// `XIValuatorClass` positions (for example on `XI_Enter`).
    ///
    /// Syncs every tracked slave rather than only `XI_Enter.sourceid` because servers such as
    /// XWayland can deliver pointer motion and wheel scrolling from separate slave devices. Any
    /// valuator missing from the reply (or all of them when the query fails) is cleared to `None`
    /// so scrolling outside the window never causes a spurious jump.
    pub(crate) fn sync_baselines(&mut self, xconn: &XConnection) {
        if self.scroll.is_empty() {
            return;
        }
        let reply = xconn
            .xi2_opcode()
            .and_then(|_| xconn.xcb().xinput_xi_query_device(0u16 /* XIAllDevices */).ok())
            .and_then(|cookie| cookie.reply().ok());
        self.apply_baseline_sync(reply.as_ref().map(|r| r.infos.as_slice()));
    }

    /// Clears all tracked `last_value` baselines and re-populates them from `infos` when present.
    pub(crate) fn apply_baseline_sync(&mut self, infos: Option<&[xinput::XIDeviceInfo]>) {
        for val in self.scroll.values_mut() {
            val.last_value = None;
        }
        let Some(infos) = infos else {
            return;
        };
        for info in infos {
            for class in &info.classes {
                if let Some(val) = class.data.as_valuator()
                    && let Some(entry) = self.scroll.get_mut(&(info.deviceid, val.number))
                {
                    entry.last_value = Some(fp3232_to_f64(val.value));
                }
            }
        }
    }
}

/// Tracks root-window XInput2 raw-event subscription state alongside window focus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct RawEventSync {
    focused: bool,
    selected: bool,
}

/// Core X11 pointer event bits selected on a window only when XInput2 is unavailable.
pub(super) const CORE_POINTER_EVENT_MASK: xproto::EventMask = xproto::EventMask(
    xproto::EventMask::BUTTON_PRESS.bits()
        | xproto::EventMask::BUTTON_RELEASE.bits()
        | xproto::EventMask::POINTER_MOTION.bits()
        | xproto::EventMask::ENTER_WINDOW.bits()
        | xproto::EventMask::LEAVE_WINDOW.bits(),
);

/// Core X11 event mask selected when creating an application window.
///
/// Includes [`CORE_POINTER_EVENT_MASK`] only when `xi2_active` is `false` so servers without
/// XInput2 (such as XInput 1.3) still deliver mouse input without duplicating XI2 pointer events
/// on modern servers.
#[inline]
pub(super) fn window_core_event_mask(xi2_active: bool) -> xproto::EventMask {
    let base = xproto::EventMask::EXPOSURE
        | xproto::EventMask::STRUCTURE_NOTIFY
        | xproto::EventMask::VISIBILITY_CHANGE
        | xproto::EventMask::KEY_PRESS
        | xproto::EventMask::KEY_RELEASE
        | xproto::EventMask::PROPERTY_CHANGE
        | xproto::EventMask::FOCUS_CHANGE;
    if xi2_active { base } else { base | CORE_POINTER_EVENT_MASK }
}

/// XInput2 event mask selected on an application window for `XIAllMasterDevices`.
///
/// Touch events were added in XInput 2.2, so they are omitted on XI 2.0/2.1 servers to keep
/// `XISelectEvents` from failing with `BadValue`.
#[inline]
pub(super) fn window_xinput_event_mask(xi2_version: (u16, u16)) -> xinput::XIEventMask {
    let mut mask = xinput::XIEventMask::BUTTON_PRESS
        | xinput::XIEventMask::BUTTON_RELEASE
        | xinput::XIEventMask::MOTION
        | xinput::XIEventMask::ENTER
        | xinput::XIEventMask::LEAVE
        | xinput::XIEventMask::FOCUS_IN
        | xinput::XIEventMask::FOCUS_OUT;
    if xi2_version >= (2, 2) {
        mask |= xinput::XIEventMask::TOUCH_BEGIN
            | xinput::XIEventMask::TOUCH_UPDATE
            | xinput::XIEventMask::TOUCH_END;
    }
    mask
}

/// XInput2 mask always selected on the root window for `XIAllDevices` so scroll valuators stay
/// current across device hotplug and reconnects.
#[inline]
pub(super) fn root_xinput_event_mask() -> xinput::XIEventMask {
    xinput::XIEventMask::HIERARCHY | xinput::XIEventMask::DEVICE_CHANGED
}

/// XInput2 raw-input mask selected on the root window for `XIAllMasterDevices` so each physical
/// movement is delivered once instead of duplicating slave and master events.
#[inline]
pub(super) fn root_xinput_raw_event_mask(raw: bool) -> xinput::XIEventMask {
    if raw {
        xinput::XIEventMask::RAW_MOTION
            | xinput::XIEventMask::RAW_BUTTON_PRESS
            | xinput::XIEventMask::RAW_BUTTON_RELEASE
            | xinput::XIEventMask::RAW_KEY_PRESS
            | xinput::XIEventMask::RAW_KEY_RELEASE
    } else {
        xinput::XIEventMask::default()
    }
}

/// Returns whether the X11 root window should subscribe to raw XInput2 events for `policy`.
#[inline]
pub(super) const fn should_select_raw_device_events(
    policy: crate::event::DeviceEvents,
    focused: bool,
) -> bool {
    match policy {
        crate::event::DeviceEvents::Always => true,
        crate::event::DeviceEvents::WhenFocused => focused,
        crate::event::DeviceEvents::Never => false,
    }
}

/// Applies root-window `XIAllMasterDevices` raw-event selection only when the desired state flips.
pub(super) fn sync_root_raw_events(
    xconn: &XConnection,
    sync: &std::cell::Cell<RawEventSync>,
    policy: crate::event::DeviceEvents,
    focused: Option<bool>,
) {
    let mut st = sync.get();
    if let Some(f) = focused {
        st.focused = f;
    }
    let want = should_select_raw_device_events(policy, st.focused);
    if st.selected != want {
        st.selected = want;
        let root = xconn.default_root().root;
        xconn.select_xinput_events(
            root,
            xinput::Device::ALL_MASTER.into(),
            root_xinput_raw_event_mask(want),
        );
        xconn.xcb().flush().ok();
    }
    sync.set(st);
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