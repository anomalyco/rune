//! Bidirectional hardware scancode tables for Win32, macOS, and Linux evdev/XKB.

use super::{KeyCode, NativeKeyCode, PhysicalKey};

/// Hardware scancode conversion for [`PhysicalKey`] and [`KeyCode`] on the active target OS.
pub trait PhysicalKeyExtScancode {
    /// Converts this physical key into the active platform's hardware scancode, if mapped.
    fn to_scancode(self) -> Option<u32>;

    /// Converts a platform hardware scancode into a [`PhysicalKey`].
    fn from_scancode(scancode: u32) -> PhysicalKey;
}

impl PhysicalKeyExtScancode for PhysicalKey {
    #[inline]
    fn to_scancode(self) -> Option<u32> {
        #[cfg(target_os = "windows")]
        {
            to_win32_scancode(self)
        }
        #[cfg(target_os = "macos")]
        {
            to_macos_scancode(self)
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            to_evdev_scancode(self)
        }
    }

    #[inline]
    fn from_scancode(scancode: u32) -> PhysicalKey {
        #[cfg(target_os = "windows")]
        {
            from_win32_scancode(scancode)
        }
        #[cfg(target_os = "macos")]
        {
            from_macos_scancode(scancode)
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            from_evdev_scancode(scancode)
        }
    }
}

impl PhysicalKeyExtScancode for KeyCode {
    #[inline]
    fn to_scancode(self) -> Option<u32> {
        PhysicalKey::Code(self).to_scancode()
    }

    #[inline]
    fn from_scancode(scancode: u32) -> PhysicalKey {
        PhysicalKey::from_scancode(scancode)
    }
}

/// Converts a Win32 extended scancode (`0x00xx` or `0xe0xx`) to a [`PhysicalKey`].
pub fn from_win32_scancode(scancode: u32) -> PhysicalKey {
    let mapped = if let Some(offset) = scancode.checked_sub(WIN32_EXT_START) {
        lookup_forward(&WIN32_EXT, offset)
    } else {
        lookup_forward(&WIN32_BASE, scancode)
    };
    match mapped {
        Some(key) => PhysicalKey::Code(key),
        None => PhysicalKey::Unidentified(NativeKeyCode::Windows(scancode as u16)),
    }
}

/// Converts a [`PhysicalKey`] to its primary Win32 extended scancode, if mapped.
///
/// Ambiguous IME keys (`KeyCode::Lang1` and `KeyCode::Lang2`) depend on whether a Korean layout
/// is active and return `None` here; use [`to_win32_scancode_with_layout`] when layout context is
/// known.
pub fn to_win32_scancode(key: PhysicalKey) -> Option<u32> {
    match key {
        PhysicalKey::Code(code) => lookup_reverse(&WIN32_REV, code),
        PhysicalKey::Unidentified(NativeKeyCode::Windows(sc)) => Some(u32::from(sc)),
        PhysicalKey::Unidentified(_) => None,
    }
}

/// Converts a [`PhysicalKey`] to its Win32 extended scancode, resolving Korean vs. Japanese
/// `Lang1`/`Lang2` IME scancodes when `is_korean` is known.
pub fn to_win32_scancode_with_layout(key: PhysicalKey, is_korean: bool) -> Option<u32> {
    match key {
        PhysicalKey::Code(KeyCode::Lang1) => Some(if is_korean { 0xe0f2 } else { 0x0072 }),
        PhysicalKey::Code(KeyCode::Lang2) => Some(if is_korean { 0xe0f1 } else { 0x0071 }),
        _ => to_win32_scancode(key),
    }
}

/// Converts a macOS virtual key code (Carbon/AppKit `keyCode`) to a [`PhysicalKey`].
pub fn from_macos_scancode(scancode: u32) -> PhysicalKey {
    match lookup_forward(&MACOS_LUT, scancode) {
        Some(key) => PhysicalKey::Code(key),
        None => PhysicalKey::Unidentified(NativeKeyCode::MacOS(scancode as u16)),
    }
}

/// Converts a [`PhysicalKey`] to its primary macOS virtual key code, if mapped.
pub fn to_macos_scancode(key: PhysicalKey) -> Option<u32> {
    match key {
        PhysicalKey::Code(code) => lookup_reverse(&MACOS_REV, code),
        PhysicalKey::Unidentified(NativeKeyCode::MacOS(sc)) => Some(u32::from(sc)),
        PhysicalKey::Unidentified(_) => None,
    }
}

/// Converts a Linux evdev scancode (XKB keycode minus 8) to a [`PhysicalKey`].
pub fn from_evdev_scancode(scancode: u32) -> PhysicalKey {
    if scancode == 0 {
        return PhysicalKey::Unidentified(NativeKeyCode::Xkb(0));
    }
    if scancode == 240 {
        return PhysicalKey::Unidentified(NativeKeyCode::Unidentified);
    }
    match lookup_forward(&EVDEV_LUT, scancode) {
        Some(key) => PhysicalKey::Code(key),
        None => PhysicalKey::Unidentified(NativeKeyCode::Xkb(scancode)),
    }
}

/// Converts a raw X11/Wayland XKB keycode (evdev scancode + 8) to a [`PhysicalKey`].
#[inline]
pub fn from_xkb_keycode(keycode: u32) -> PhysicalKey {
    from_evdev_scancode(keycode.saturating_sub(8))
}

/// Converts a [`PhysicalKey`] to its Linux evdev scancode, if mapped.
pub fn to_evdev_scancode(key: PhysicalKey) -> Option<u32> {
    match key {
        PhysicalKey::Code(code) => lookup_reverse(&EVDEV_REV, code),
        PhysicalKey::Unidentified(NativeKeyCode::Unidentified) => Some(240),
        PhysicalKey::Unidentified(NativeKeyCode::Xkb(raw)) => Some(raw),
        PhysicalKey::Unidentified(_) => None,
    }
}

#[inline]
fn lookup_forward(table: &[Option<KeyCode>], scancode: u32) -> Option<KeyCode> {
    *table.get(usize::try_from(scancode).ok()?)?
}

#[inline]
fn lookup_reverse(table: &[u16; KEY_CODE_COUNT], code: KeyCode) -> Option<u32> {
    // Bounds-checked via `.get` so future `#[non_exhaustive]` `KeyCode` variants stay panic-free.
    table.get(code as usize).copied().filter(|&sc| sc != UNMAPPED).map(u32::from)
}

const KEY_CODE_COUNT: usize = KeyCode::F35 as usize + 1;
const UNMAPPED: u16 = u16::MAX;
const WIN32_BASE_LEN: usize = 128;
const WIN32_EXT_START: u32 = 0xe000;
const WIN32_EXT_LEN: usize = 256;
const MACOS_LUT_LEN: usize = 128;
const EVDEV_LUT_LEN: usize = 196;

const fn build_win32_forward(
    raw: &[(u16, KeyCode)],
) -> ([Option<KeyCode>; WIN32_BASE_LEN], [Option<KeyCode>; WIN32_EXT_LEN]) {
    let mut base = [None; WIN32_BASE_LEN];
    let mut ext = [None; WIN32_EXT_LEN];
    let ext_start = WIN32_EXT_START as usize;
    let mut i = 0;
    while i < raw.len() {
        let (sc, key) = raw[i];
        let idx = sc as usize;
        if idx < WIN32_BASE_LEN {
            assert!(base[idx].is_none(), "duplicate Win32 base scancode");
            base[idx] = Some(key);
        } else {
            assert!(
                idx >= ext_start && idx - ext_start < WIN32_EXT_LEN,
                "Win32 scancode outside 0x0000..0x0080 and 0xe000..0xe100",
            );
            let slot = idx - ext_start;
            assert!(ext[slot].is_none(), "duplicate Win32 extended scancode");
            ext[slot] = Some(key);
        }
        i += 1;
    }
    (base, ext)
}

const fn build_dense<const N: usize>(
    raw: &[(u16, KeyCode)],
    forbid_zero: bool,
) -> [Option<KeyCode>; N] {
    let mut table = [None; N];
    let mut i = 0;
    while i < raw.len() {
        let (sc, key) = raw[i];
        let idx = sc as usize;
        assert!(!forbid_zero || idx != 0, "evdev scancode 0 is reserved");
        assert!(idx < N, "scancode exceeds dense LUT length");
        assert!(table[idx].is_none(), "duplicate forward scancode");
        table[idx] = Some(key);
        i += 1;
    }
    table
}

const fn build_reverse(raw: &[(u16, KeyCode)], skip_win32_ime: bool) -> [u16; KEY_CODE_COUNT] {
    let mut table = [UNMAPPED; KEY_CODE_COUNT];
    // Iterate in reverse so primary scancodes (listed first) overwrite trailing aliases.
    let mut i = raw.len();
    while i > 0 {
        i -= 1;
        let (sc, key) = raw[i];
        assert!(sc != UNMAPPED, "scancode collides with UNMAPPED sentinel");
        let idx = key as usize;
        assert!(idx < KEY_CODE_COUNT, "KeyCode discriminant exceeds KEY_CODE_COUNT");
        if skip_win32_ime && matches!(key, KeyCode::Lang1 | KeyCode::Lang2) {
            continue;
        }
        table[idx] = sc;
    }
    table
}

const WIN32_FWD: ([Option<KeyCode>; WIN32_BASE_LEN], [Option<KeyCode>; WIN32_EXT_LEN]) =
    build_win32_forward(&RAW_WIN32);
static WIN32_BASE: [Option<KeyCode>; WIN32_BASE_LEN] = WIN32_FWD.0;
static WIN32_EXT: [Option<KeyCode>; WIN32_EXT_LEN] = WIN32_FWD.1;
static MACOS_LUT: [Option<KeyCode>; MACOS_LUT_LEN] = build_dense(&RAW_MACOS, false);
static EVDEV_LUT: [Option<KeyCode>; EVDEV_LUT_LEN] = build_dense(&RAW_EVDEV, true);

static WIN32_REV: [u16; KEY_CODE_COUNT] = build_reverse(&RAW_WIN32, true);
static MACOS_REV: [u16; KEY_CODE_COUNT] = build_reverse(&RAW_MACOS, false);
static EVDEV_REV: [u16; KEY_CODE_COUNT] = build_reverse(&RAW_EVDEV, false);

/// Compile-time Win32 extended scancode table (`0x00xx` base, `0xe0xx` extended). Primary codes precede aliases.
const RAW_WIN32: [(u16, KeyCode); 149] = [
    (0x0029, KeyCode::Backquote), (0x002b, KeyCode::Backslash), (0x000e, KeyCode::Backspace),
    (0x001a, KeyCode::BracketLeft), (0x001b, KeyCode::BracketRight), (0x0033, KeyCode::Comma),
    (0x000b, KeyCode::Digit0), (0x0002, KeyCode::Digit1), (0x0003, KeyCode::Digit2),
    (0x0004, KeyCode::Digit3), (0x0005, KeyCode::Digit4), (0x0006, KeyCode::Digit5),
    (0x0007, KeyCode::Digit6), (0x0008, KeyCode::Digit7), (0x0009, KeyCode::Digit8),
    (0x000a, KeyCode::Digit9), (0x000d, KeyCode::Equal), (0x0056, KeyCode::IntlBackslash),
    (0x0073, KeyCode::IntlRo), (0x007d, KeyCode::IntlYen), (0x001e, KeyCode::KeyA),
    (0x0030, KeyCode::KeyB), (0x002e, KeyCode::KeyC), (0x0020, KeyCode::KeyD),
    (0x0012, KeyCode::KeyE), (0x0021, KeyCode::KeyF), (0x0022, KeyCode::KeyG),
    (0x0023, KeyCode::KeyH), (0x0017, KeyCode::KeyI), (0x0024, KeyCode::KeyJ),
    (0x0025, KeyCode::KeyK), (0x0026, KeyCode::KeyL), (0x0032, KeyCode::KeyM),
    (0x0031, KeyCode::KeyN), (0x0018, KeyCode::KeyO), (0x0019, KeyCode::KeyP),
    (0x0010, KeyCode::KeyQ), (0x0013, KeyCode::KeyR), (0x001f, KeyCode::KeyS),
    (0x0014, KeyCode::KeyT), (0x0016, KeyCode::KeyU), (0x002f, KeyCode::KeyV),
    (0x0011, KeyCode::KeyW), (0x002d, KeyCode::KeyX), (0x0015, KeyCode::KeyY),
    (0x002c, KeyCode::KeyZ), (0x000c, KeyCode::Minus), (0x0034, KeyCode::Period),
    (0x0028, KeyCode::Quote), (0x0027, KeyCode::Semicolon), (0x0035, KeyCode::Slash),
    (0x0038, KeyCode::AltLeft), (0xe038, KeyCode::AltRight), (0x003a, KeyCode::CapsLock),
    (0xe05d, KeyCode::ContextMenu), (0x001d, KeyCode::ControlLeft), (0xe01d, KeyCode::ControlRight),
    (0x001c, KeyCode::Enter), (0xe05b, KeyCode::SuperLeft), (0xe05c, KeyCode::SuperRight),
    (0x002a, KeyCode::ShiftLeft), (0x0036, KeyCode::ShiftRight), (0x0039, KeyCode::Space),
    (0x000f, KeyCode::Tab), (0x0079, KeyCode::Convert), (0x0072, KeyCode::Lang1),
    (0xe0f2, KeyCode::Lang1), (0x0071, KeyCode::Lang2), (0xe0f1, KeyCode::Lang2),
    (0x0070, KeyCode::KanaMode), (0x007b, KeyCode::NonConvert), (0xe053, KeyCode::Delete),
    (0xe04f, KeyCode::End), (0xe047, KeyCode::Home), (0xe052, KeyCode::Insert),
    (0xe051, KeyCode::PageDown), (0xe049, KeyCode::PageUp), (0xe050, KeyCode::ArrowDown),
    (0xe04b, KeyCode::ArrowLeft), (0xe04d, KeyCode::ArrowRight), (0xe048, KeyCode::ArrowUp),
    (0xe045, KeyCode::NumLock), (0x0052, KeyCode::Numpad0), (0x004f, KeyCode::Numpad1),
    (0x0050, KeyCode::Numpad2), (0x0051, KeyCode::Numpad3), (0x004b, KeyCode::Numpad4),
    (0x004c, KeyCode::Numpad5), (0x004d, KeyCode::Numpad6), (0x0047, KeyCode::Numpad7),
    (0x0048, KeyCode::Numpad8), (0x0049, KeyCode::Numpad9), (0x004e, KeyCode::NumpadAdd),
    (0x007e, KeyCode::NumpadComma), (0x0053, KeyCode::NumpadDecimal), (0xe035, KeyCode::NumpadDivide),
    (0xe01c, KeyCode::NumpadEnter), (0x0059, KeyCode::NumpadEqual), (0x0037, KeyCode::NumpadMultiply),
    (0x004a, KeyCode::NumpadSubtract), (0x0001, KeyCode::Escape), (0x003b, KeyCode::F1),
    (0x003c, KeyCode::F2), (0x003d, KeyCode::F3), (0x003e, KeyCode::F4),
    (0x003f, KeyCode::F5), (0x0040, KeyCode::F6), (0x0041, KeyCode::F7),
    (0x0042, KeyCode::F8), (0x0043, KeyCode::F9), (0x0044, KeyCode::F10),
    (0x0057, KeyCode::F11), (0x0058, KeyCode::F12), (0x0064, KeyCode::F13),
    (0x0065, KeyCode::F14), (0x0066, KeyCode::F15), (0x0067, KeyCode::F16),
    (0x0068, KeyCode::F17), (0x0069, KeyCode::F18), (0x006a, KeyCode::F19),
    (0x006b, KeyCode::F20), (0x006c, KeyCode::F21), (0x006d, KeyCode::F22),
    (0x006e, KeyCode::F23), (0x0076, KeyCode::F24), (0xe037, KeyCode::PrintScreen),
    (0x0046, KeyCode::ScrollLock), (0x0045, KeyCode::Pause), (0xe06a, KeyCode::BrowserBack),
    (0xe066, KeyCode::BrowserFavorites), (0xe069, KeyCode::BrowserForward), (0xe032, KeyCode::BrowserHome),
    (0xe067, KeyCode::BrowserRefresh), (0xe065, KeyCode::BrowserSearch), (0xe068, KeyCode::BrowserStop),
    (0xe06b, KeyCode::LaunchApp1), (0xe021, KeyCode::LaunchApp2), (0xe06c, KeyCode::LaunchMail),
    (0xe022, KeyCode::MediaPlayPause), (0xe06d, KeyCode::MediaSelect), (0xe024, KeyCode::MediaStop),
    (0xe019, KeyCode::MediaTrackNext), (0xe010, KeyCode::MediaTrackPrevious), (0xe05e, KeyCode::Power),
    (0xe02e, KeyCode::AudioVolumeDown), (0xe020, KeyCode::AudioVolumeMute), (0xe030, KeyCode::AudioVolumeUp),
    (0x0054, KeyCode::PrintScreen), (0xe046, KeyCode::Pause),
];

/// Compile-time macOS Carbon/AppKit virtual key code table. Primary ANSI codes precede ISO aliases.
const RAW_MACOS: [(u16, KeyCode); 114] = [
    (0x00, KeyCode::KeyA), (0x01, KeyCode::KeyS), (0x02, KeyCode::KeyD),
    (0x03, KeyCode::KeyF), (0x04, KeyCode::KeyH), (0x05, KeyCode::KeyG),
    (0x06, KeyCode::KeyZ), (0x07, KeyCode::KeyX), (0x08, KeyCode::KeyC),
    (0x09, KeyCode::KeyV), (0x0b, KeyCode::KeyB), (0x0c, KeyCode::KeyQ),
    (0x0d, KeyCode::KeyW), (0x0e, KeyCode::KeyE), (0x0f, KeyCode::KeyR),
    (0x10, KeyCode::KeyY), (0x11, KeyCode::KeyT), (0x12, KeyCode::Digit1),
    (0x13, KeyCode::Digit2), (0x14, KeyCode::Digit3), (0x15, KeyCode::Digit4),
    (0x16, KeyCode::Digit6), (0x17, KeyCode::Digit5), (0x18, KeyCode::Equal),
    (0x19, KeyCode::Digit9), (0x1a, KeyCode::Digit7), (0x1b, KeyCode::Minus),
    (0x1c, KeyCode::Digit8), (0x1d, KeyCode::Digit0), (0x1e, KeyCode::BracketRight),
    (0x1f, KeyCode::KeyO), (0x20, KeyCode::KeyU), (0x21, KeyCode::BracketLeft),
    (0x22, KeyCode::KeyI), (0x23, KeyCode::KeyP), (0x24, KeyCode::Enter),
    (0x25, KeyCode::KeyL), (0x26, KeyCode::KeyJ), (0x27, KeyCode::Quote),
    (0x28, KeyCode::KeyK), (0x29, KeyCode::Semicolon), (0x2a, KeyCode::Backslash),
    (0x2b, KeyCode::Comma), (0x2c, KeyCode::Slash), (0x2d, KeyCode::KeyN),
    (0x2e, KeyCode::KeyM), (0x2f, KeyCode::Period), (0x30, KeyCode::Tab),
    (0x31, KeyCode::Space), (0x32, KeyCode::Backquote), (0x33, KeyCode::Backspace),
    (0x35, KeyCode::Escape), (0x36, KeyCode::SuperRight), (0x37, KeyCode::SuperLeft),
    (0x38, KeyCode::ShiftLeft), (0x39, KeyCode::CapsLock), (0x3a, KeyCode::AltLeft),
    (0x3b, KeyCode::ControlLeft), (0x3c, KeyCode::ShiftRight), (0x3d, KeyCode::AltRight),
    (0x3e, KeyCode::ControlRight), (0x3f, KeyCode::Fn), (0x40, KeyCode::F17),
    (0x41, KeyCode::NumpadDecimal), (0x43, KeyCode::NumpadMultiply), (0x45, KeyCode::NumpadAdd),
    (0x47, KeyCode::NumLock), (0x49, KeyCode::AudioVolumeUp), (0x4a, KeyCode::AudioVolumeDown),
    (0x4b, KeyCode::NumpadDivide), (0x4c, KeyCode::NumpadEnter), (0x4e, KeyCode::NumpadSubtract),
    (0x4f, KeyCode::F18), (0x50, KeyCode::F19), (0x51, KeyCode::NumpadEqual),
    (0x52, KeyCode::Numpad0), (0x53, KeyCode::Numpad1), (0x54, KeyCode::Numpad2),
    (0x55, KeyCode::Numpad3), (0x56, KeyCode::Numpad4), (0x57, KeyCode::Numpad5),
    (0x58, KeyCode::Numpad6), (0x59, KeyCode::Numpad7), (0x5a, KeyCode::F20),
    (0x5b, KeyCode::Numpad8), (0x5c, KeyCode::Numpad9), (0x5d, KeyCode::IntlYen),
    (0x60, KeyCode::F5), (0x61, KeyCode::F6), (0x62, KeyCode::F7),
    (0x63, KeyCode::F3), (0x64, KeyCode::F8), (0x65, KeyCode::F9),
    (0x67, KeyCode::F11), (0x69, KeyCode::F13), (0x6a, KeyCode::F16),
    (0x6b, KeyCode::F14), (0x6d, KeyCode::F10), (0x6f, KeyCode::F12),
    (0x71, KeyCode::F15), (0x72, KeyCode::Insert), (0x73, KeyCode::Home),
    (0x74, KeyCode::PageUp), (0x75, KeyCode::Delete), (0x76, KeyCode::F4),
    (0x77, KeyCode::End), (0x78, KeyCode::F2), (0x79, KeyCode::PageDown),
    (0x7a, KeyCode::F1), (0x7b, KeyCode::ArrowLeft), (0x7c, KeyCode::ArrowRight),
    (0x7d, KeyCode::ArrowDown), (0x7e, KeyCode::ArrowUp), (0xa, KeyCode::Backquote),
];

/// Compile-time Linux evdev scancode table (XKB keycode minus 8).
const RAW_EVDEV: [(u16, KeyCode); 136] = [
    (1, KeyCode::Escape), (2, KeyCode::Digit1), (3, KeyCode::Digit2),
    (4, KeyCode::Digit3), (5, KeyCode::Digit4), (6, KeyCode::Digit5),
    (7, KeyCode::Digit6), (8, KeyCode::Digit7), (9, KeyCode::Digit8),
    (10, KeyCode::Digit9), (11, KeyCode::Digit0), (12, KeyCode::Minus),
    (13, KeyCode::Equal), (14, KeyCode::Backspace), (15, KeyCode::Tab),
    (16, KeyCode::KeyQ), (17, KeyCode::KeyW), (18, KeyCode::KeyE),
    (19, KeyCode::KeyR), (20, KeyCode::KeyT), (21, KeyCode::KeyY),
    (22, KeyCode::KeyU), (23, KeyCode::KeyI), (24, KeyCode::KeyO),
    (25, KeyCode::KeyP), (26, KeyCode::BracketLeft), (27, KeyCode::BracketRight),
    (28, KeyCode::Enter), (29, KeyCode::ControlLeft), (30, KeyCode::KeyA),
    (31, KeyCode::KeyS), (32, KeyCode::KeyD), (33, KeyCode::KeyF),
    (34, KeyCode::KeyG), (35, KeyCode::KeyH), (36, KeyCode::KeyJ),
    (37, KeyCode::KeyK), (38, KeyCode::KeyL), (39, KeyCode::Semicolon),
    (40, KeyCode::Quote), (41, KeyCode::Backquote), (42, KeyCode::ShiftLeft),
    (43, KeyCode::Backslash), (44, KeyCode::KeyZ), (45, KeyCode::KeyX),
    (46, KeyCode::KeyC), (47, KeyCode::KeyV), (48, KeyCode::KeyB),
    (49, KeyCode::KeyN), (50, KeyCode::KeyM), (51, KeyCode::Comma),
    (52, KeyCode::Period), (53, KeyCode::Slash), (54, KeyCode::ShiftRight),
    (55, KeyCode::NumpadMultiply), (56, KeyCode::AltLeft), (57, KeyCode::Space),
    (58, KeyCode::CapsLock), (59, KeyCode::F1), (60, KeyCode::F2),
    (61, KeyCode::F3), (62, KeyCode::F4), (63, KeyCode::F5),
    (64, KeyCode::F6), (65, KeyCode::F7), (66, KeyCode::F8),
    (67, KeyCode::F9), (68, KeyCode::F10), (69, KeyCode::NumLock),
    (70, KeyCode::ScrollLock), (71, KeyCode::Numpad7), (72, KeyCode::Numpad8),
    (73, KeyCode::Numpad9), (74, KeyCode::NumpadSubtract), (75, KeyCode::Numpad4),
    (76, KeyCode::Numpad5), (77, KeyCode::Numpad6), (78, KeyCode::NumpadAdd),
    (79, KeyCode::Numpad1), (80, KeyCode::Numpad2), (81, KeyCode::Numpad3),
    (82, KeyCode::Numpad0), (83, KeyCode::NumpadDecimal), (85, KeyCode::Lang5),
    (86, KeyCode::IntlBackslash), (87, KeyCode::F11), (88, KeyCode::F12),
    (89, KeyCode::IntlRo), (90, KeyCode::Lang3), (91, KeyCode::Lang4),
    (92, KeyCode::Convert), (93, KeyCode::KanaMode), (94, KeyCode::NonConvert),
    (96, KeyCode::NumpadEnter), (97, KeyCode::ControlRight), (98, KeyCode::NumpadDivide),
    (99, KeyCode::PrintScreen), (100, KeyCode::AltRight), (102, KeyCode::Home),
    (103, KeyCode::ArrowUp), (104, KeyCode::PageUp), (105, KeyCode::ArrowLeft),
    (106, KeyCode::ArrowRight), (107, KeyCode::End), (108, KeyCode::ArrowDown),
    (109, KeyCode::PageDown), (110, KeyCode::Insert), (111, KeyCode::Delete),
    (113, KeyCode::AudioVolumeMute), (114, KeyCode::AudioVolumeDown), (115, KeyCode::AudioVolumeUp),
    (117, KeyCode::NumpadEqual), (119, KeyCode::Pause), (121, KeyCode::NumpadComma),
    (122, KeyCode::Lang1), (123, KeyCode::Lang2), (124, KeyCode::IntlYen),
    (125, KeyCode::SuperLeft), (126, KeyCode::SuperRight), (127, KeyCode::ContextMenu),
    (163, KeyCode::MediaTrackNext), (164, KeyCode::MediaPlayPause), (165, KeyCode::MediaTrackPrevious),
    (166, KeyCode::MediaStop), (183, KeyCode::F13), (184, KeyCode::F14),
    (185, KeyCode::F15), (186, KeyCode::F16), (187, KeyCode::F17),
    (188, KeyCode::F18), (189, KeyCode::F19), (190, KeyCode::F20),
    (191, KeyCode::F21), (192, KeyCode::F22), (193, KeyCode::F23),
    (194, KeyCode::F24),
];
