//! Win32 Raw Input registration and hardware mouse/keyboard event decoding (`WM_INPUT`).

use std::cell::Cell;
use std::ffi::c_void;
use std::mem::{self, size_of};
use std::ptr;

use rune_win32::Win32::Devices::HumanInterfaceDevice::{
    HID_USAGE_GENERIC_KEYBOARD, HID_USAGE_GENERIC_MOUSE, HID_USAGE_PAGE_GENERIC,
};
use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::UI::Input::KeyboardAndMouse::{
    MAPVK_VK_TO_VSC_EX, MapVirtualKeyW, VK_NUMLOCK, VK_SHIFT,
};
use rune_win32::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, MOUSE_ATTRIBUTES_CHANGED, MOUSE_MOVE_ABSOLUTE,
    MOUSE_VIRTUAL_DESKTOP, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RAWKEYBOARD, RID_INPUT,
    RIDEV_DEVNOTIFY, RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE,
    RegisterRawInputDevices,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, RI_KEY_E0, RI_KEY_E1, RI_MOUSE_BUTTON_1_DOWN, RI_MOUSE_BUTTON_1_UP,
    RI_MOUSE_BUTTON_2_DOWN, RI_MOUSE_BUTTON_2_UP, RI_MOUSE_BUTTON_3_DOWN, RI_MOUSE_BUTTON_3_UP,
    RI_MOUSE_BUTTON_4_DOWN, RI_MOUSE_BUTTON_4_UP, RI_MOUSE_BUTTON_5_DOWN, RI_MOUSE_BUTTON_5_UP,
    RI_MOUSE_HWHEEL, RI_MOUSE_WHEEL, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
    SM_CYVIRTUALSCREEN, WHEEL_DELTA, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::event::{DeviceEvent, DeviceId, ElementState, MouseScrollDelta, RawKeyEvent};
use crate::event_loop::DeviceEvents;
use crate::keyboard::scancode::from_win32_scancode;
use crate::keyboard::{KeyCode, PhysicalKey};

/// Maximum normalized coordinate reported by `RAWMOUSE` when `MOUSE_MOVE_ABSOLUTE` is set.
const RAW_MOUSE_ABSOLUTE_MAX: f64 = 65535.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct AbsMouseSample {
    device_id: DeviceId,
    virtual_desktop: bool,
    width: i32,
    height: i32,
    x: f64,
    y: f64,
}

/// Converts normalized `MOUSE_MOVE_ABSOLUTE` `RAWMOUSE` samples (such as Remote Desktop and
/// Hyper-V virtual mice) into relative pixel deltas without jumping on the first sample.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct AbsoluteMouseTracker {
    last: Option<AbsMouseSample>,
}

impl AbsoluteMouseTracker {
    pub(super) const fn new() -> Self {
        Self { last: None }
    }

    pub(super) fn reset(&mut self) {
        self.last = None;
    }

    pub(super) fn reset_device(&mut self, device_id: DeviceId) {
        if self.last.is_some_and(|s| s.device_id == device_id) {
            self.last = None;
        }
    }

    fn sample(
        &mut self,
        device_id: DeviceId,
        last_x: i32,
        last_y: i32,
        virtual_desktop: bool,
        screen_size: (i32, i32),
        button_flags: u32,
    ) -> Option<(f64, f64)> {
        // Button-only and wheel-only packets on some RDP/VM drivers carry `MOUSE_MOVE_ABSOLUTE`
        // with `(0, 0)` instead of the current pointer position; do not jump or overwrite `last`.
        if button_flags != 0 && last_x == 0 && last_y == 0 {
            return None;
        }
        let (width, height) = screen_size;
        if width <= 0 || height <= 0 {
            self.last = None;
            return None;
        }
        let x = (f64::from(last_x) / RAW_MOUSE_ABSOLUTE_MAX) * f64::from(width);
        let y = (f64::from(last_y) / RAW_MOUSE_ABSOLUTE_MAX) * f64::from(height);
        let prev = self.last.replace(AbsMouseSample { device_id, virtual_desktop, width, height, x, y })?;
        if prev.device_id != device_id
            || prev.virtual_desktop != virtual_desktop
            || prev.width != width
            || prev.height != height
        {
            return None;
        }
        let (dx, dy) = (x - prev.x, y - prev.y);
        (dx != 0.0 || dy != 0.0).then_some((dx, dy))
    }
}

thread_local! {
    static ABS_MOUSE: Cell<AbsoluteMouseTracker> = const { Cell::new(AbsoluteMouseTracker::new()) };
}

/// Clears the thread's cached `MOUSE_MOVE_ABSOLUTE` baseline so the next sample re-seeds cleanly.
pub(crate) fn reset_absolute_mouse() {
    ABS_MOUSE.with(|c| c.set(AbsoluteMouseTracker::new()));
}

/// Clears the cached `MOUSE_MOVE_ABSOLUTE` baseline when `device_id` is removed.
pub(crate) fn reset_absolute_mouse_device(device_id: DeviceId) {
    ABS_MOUSE.with(|c| {
        let mut tracker = c.get();
        tracker.reset_device(device_id);
        c.set(tracker);
    });
}

fn absolute_mouse_screen_size(virtual_desktop: bool) -> (i32, i32) {
    let (cx, cy) = if virtual_desktop {
        (SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN)
    } else {
        (SM_CXSCREEN, SM_CYSCREEN)
    };
    // SAFETY: `GetSystemMetrics` is a pure query for documented screen-dimension indices.
    unsafe { (GetSystemMetrics(cx), GetSystemMetrics(cy)) }
}

/// Decodes a `RAWMOUSE` motion sample into a non-zero `(dx, dy)` delta in device counts/pixels.
pub(super) fn decode_raw_mouse_motion(
    tracker: &mut AbsoluteMouseTracker,
    device_id: DeviceId,
    flags: u16,
    last_x: i32,
    last_y: i32,
    button_flags: u32,
    screen_size: impl FnOnce(bool) -> (i32, i32),
) -> Option<(f64, f64)> {
    if (flags & MOUSE_ATTRIBUTES_CHANGED) != 0 {
        tracker.reset();
    }
    if (flags & MOUSE_MOVE_ABSOLUTE) == 0 {
        let (x, y) = (f64::from(last_x), f64::from(last_y));
        return (x != 0.0 || y != 0.0).then_some((x, y));
    }
    let virtual_desktop = (flags & MOUSE_VIRTUAL_DESKTOP) != 0;
    tracker.sample(device_id, last_x, last_y, virtual_desktop, screen_size(virtual_desktop), button_flags)
}

/// Registers or unregisters raw mouse and keyboard hardware events for `target`.
pub(crate) fn register_all_mice_and_keyboards(target: HWND, filter: DeviceEvents) -> bool {
    reset_absolute_mouse();
    let (hwnd_target, flags) = match filter {
        DeviceEvents::Never => (ptr::null_mut(), RIDEV_REMOVE),
        DeviceEvents::WhenFocused => (target, RIDEV_DEVNOTIFY),
        DeviceEvents::Always => (target, RIDEV_DEVNOTIFY | RIDEV_INPUTSINK),
    };
    let devices = [
        RAWINPUTDEVICE {
            usUsagePage: HID_USAGE_PAGE_GENERIC,
            usUsage: HID_USAGE_GENERIC_MOUSE,
            dwFlags: flags,
            hwndTarget: hwnd_target,
        },
        RAWINPUTDEVICE {
            usUsagePage: HID_USAGE_PAGE_GENERIC,
            usUsage: HID_USAGE_GENERIC_KEYBOARD,
            dwFlags: flags,
            hwndTarget: hwnd_target,
        },
    ];
    // SAFETY: `devices` is a valid slice of initialized `RAWINPUTDEVICE` structs.
    unsafe { RegisterRawInputDevices(devices.as_ptr(), devices.len() as u32, size_of::<RAWINPUTDEVICE>() as u32) != 0 }
}

/// Reads the `RAWINPUT` payload for a `WM_INPUT` message handle.
pub(crate) fn get_raw_input_data(handle: HRAWINPUT) -> Option<RAWINPUT> {
    // SAFETY: `RAWINPUT` is a plain C POD union where all-zeroes is a valid initial state.
    let mut data: RAWINPUT = unsafe { mem::zeroed() };
    let mut data_size = size_of::<RAWINPUT>() as u32;
    let header_size = size_of::<RAWINPUTHEADER>() as u32;
    // SAFETY: `data` has capacity `size_of::<RAWINPUT>()` bytes.
    let status = unsafe {
        GetRawInputData(
            handle,
            RID_INPUT,
            (&raw mut data).cast::<c_void>(),
            &mut data_size,
            header_size,
        )
    };
    (status != u32::MAX && status != 0).then_some(data)
}

/// Decodes a `RAWINPUT` packet into zero or more [`DeviceEvent`]s and forwards them via `emit`.
pub(crate) fn dispatch_raw_input(data: RAWINPUT, mut emit: impl FnMut(DeviceId, DeviceEvent)) {
    let device_id = DeviceId(data.header.hDevice as usize as u64);
    if data.header.dwType == RIM_TYPEMOUSE {
        // SAFETY: `dwType == RIM_TYPEMOUSE` guarantees the `mouse` union field is active.
        let mouse = unsafe { data.data.mouse };
        // SAFETY: `Anonymous.Anonymous` holds `usButtonFlags` and `usButtonData`.
        let (button_flags, button_data) = unsafe {
            (u32::from(mouse.Anonymous.Anonymous.usButtonFlags), mouse.Anonymous.Anonymous.usButtonData)
        };
        let motion = ABS_MOUSE.with(|c| {
            let mut tracker = c.get();
            let delta = decode_raw_mouse_motion(
                &mut tracker,
                device_id,
                mouse.usFlags,
                mouse.lLastX,
                mouse.lLastY,
                button_flags,
                absolute_mouse_screen_size,
            );
            c.set(tracker);
            delta
        });
        if let Some((x, y)) = motion {
            if x != 0.0 {
                emit(device_id, DeviceEvent::Motion { axis: 0, value: x });
            }
            if y != 0.0 {
                emit(device_id, DeviceEvent::Motion { axis: 1, value: y });
            }
            emit(device_id, DeviceEvent::MouseMotion { delta: (x, y) });
        }
        if (button_flags & RI_MOUSE_WHEEL) != 0 {
            let delta = f32::from(button_data as i16) / (WHEEL_DELTA as f32);
            emit(device_id, DeviceEvent::MouseWheel { delta: MouseScrollDelta::LineDelta(0.0, delta) });
        }
        if (button_flags & RI_MOUSE_HWHEEL) != 0 {
            let delta = -f32::from(button_data as i16) / (WHEEL_DELTA as f32);
            emit(device_id, DeviceEvent::MouseWheel { delta: MouseScrollDelta::LineDelta(delta, 0.0) });
        }
        for (idx, state) in get_raw_mouse_button_state(button_flags).into_iter().enumerate() {
            if let Some(state) = state {
                emit(device_id, DeviceEvent::Button { button: idx as u32, state });
            }
        }
    } else if data.header.dwType == RIM_TYPEKEYBOARD {
        // SAFETY: `dwType == RIM_TYPEKEYBOARD` guarantees the `keyboard` union field is active.
        let keyboard = unsafe { data.data.keyboard };
        let state = match keyboard.Message {
            WM_KEYDOWN | WM_SYSKEYDOWN => ElementState::Pressed,
            WM_KEYUP | WM_SYSKEYUP => ElementState::Released,
            _ => return,
        };
        if let Some(physical_key) = get_keyboard_physical_key(keyboard) {
            emit(device_id, DeviceEvent::Key(RawKeyEvent { physical_key, state }));
        }
    }
}

fn button_state(flags: u32, down: u32, up: u32) -> Option<ElementState> {
    if (flags & down) != 0 {
        Some(ElementState::Pressed)
    } else if (flags & up) != 0 {
        Some(ElementState::Released)
    } else {
        None
    }
}

fn get_raw_mouse_button_state(flags: u32) -> [Option<ElementState>; 5] {
    [
        button_state(flags, RI_MOUSE_BUTTON_1_DOWN, RI_MOUSE_BUTTON_1_UP),
        button_state(flags, RI_MOUSE_BUTTON_2_DOWN, RI_MOUSE_BUTTON_2_UP),
        button_state(flags, RI_MOUSE_BUTTON_3_DOWN, RI_MOUSE_BUTTON_3_UP),
        button_state(flags, RI_MOUSE_BUTTON_4_DOWN, RI_MOUSE_BUTTON_4_UP),
        button_state(flags, RI_MOUSE_BUTTON_5_DOWN, RI_MOUSE_BUTTON_5_UP),
    ]
}

fn get_keyboard_physical_key(keyboard: RAWKEYBOARD) -> Option<PhysicalKey> {
    let flags = u32::from(keyboard.Flags);
    let extension = if (flags & RI_KEY_E0) != 0 {
        0xe000u16
    } else if (flags & RI_KEY_E1) != 0 {
        0xe100u16
    } else {
        0u16
    };
    let scancode = if keyboard.MakeCode == 0 {
        // SAFETY: maps virtual key to extended scancode.
        let mapped = unsafe { MapVirtualKeyW(u32::from(keyboard.VKey), MAPVK_VK_TO_VSC_EX) as u16 };
        if mapped != 0 { mapped } else { super::keyboard::fallback_modifier_scancode(keyboard.VKey) }
    } else {
        keyboard.MakeCode | extension
    };
    if scancode == 0xe11d || scancode == 0xe02a {
        return None;
    }
    let vkey = keyboard.VKey;
    let physical_key = if vkey == VK_NUMLOCK {
        PhysicalKey::Code(KeyCode::NumLock)
    } else {
        from_win32_scancode(u32::from(scancode))
    };
    if vkey == VK_SHIFT
        && matches!(
            physical_key,
            PhysicalKey::Code(
                KeyCode::NumpadDecimal
                    | KeyCode::Numpad0
                    | KeyCode::Numpad1
                    | KeyCode::Numpad2
                    | KeyCode::Numpad3
                    | KeyCode::Numpad4
                    | KeyCode::Numpad5
                    | KeyCode::Numpad6
                    | KeyCode::Numpad7
                    | KeyCode::Numpad8
                    | KeyCode::Numpad9
            )
        )
    {
        return None;
    }
    Some(physical_key)
}