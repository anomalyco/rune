//! Translate shortcut display labels with the calling thread's active Win32 keyboard layout.

#![allow(unsafe_code)]

use std::cell::Cell;

use rune_win32::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, HKL, MAP_VIRTUAL_KEY_TYPE, MAPVK_VSC_TO_VK_EX, MapVirtualKeyExW,
};
use winit::platform::scancode::PhysicalKeyExtScancode;

use super::PhysicalKeyCode;

/// `MAPVK_VK_TO_CHAR` (`2`): translates a virtual-key code into an unshifted UTF-16 code unit in
/// the low word, setting bit 31 (`0x8000_0000`) for dead keys.
const MAPVK_VK_TO_CHAR: MAP_VIRTUAL_KEY_TYPE = 2;

rune_core::tls::thread_local! {
    static LAST_HKL: Cell<usize> = const { Cell::new(0) };
    static GENERATION: Cell<u64> = const { Cell::new(0) };
}

/// Returns the unshifted printable label for `key` in the calling thread's active layout.
#[doc(hidden)]
pub fn label(key: PhysicalKeyCode) -> Option<String> {
    let scancode = key.to_scancode()?;
    // SAFETY: `GetKeyboardLayout(0)` queries the calling thread's active `HKL` without mutation.
    let hkl = unsafe { GetKeyboardLayout(0) };
    if hkl.is_null() {
        return None;
    }
    note_hkl(hkl);
    // SAFETY: `hkl` is the non-null `HKL` returned by `GetKeyboardLayout(0)` above.
    unsafe { label_for_hkl(scancode, hkl) }
}

/// Returns the unshifted printable label for a Win32 `scancode` under `hkl`.
///
/// # Safety
///
/// `hkl` must be a valid, loaded Win32 `HKL` handle.
#[doc(hidden)]
pub unsafe fn label_for_hkl(scancode: u32, hkl: HKL) -> Option<String> {
    // SAFETY: caller guarantees `hkl` is a valid `HKL`; `MapVirtualKeyExW` reads the layout table
    // without mutating kernel dead-key state.
    let vk = unsafe { MapVirtualKeyExW(scancode, MAPVK_VSC_TO_VK_EX, hkl) };
    if vk == 0 {
        return None;
    }
    // SAFETY: same as above; `MAPVK_VK_TO_CHAR` returns 0 or a UTF-16 code unit in the low word
    // (with bit 31 set for dead keys).
    let raw = unsafe { MapVirtualKeyExW(vk, MAPVK_VK_TO_CHAR, hkl) };
    decode_mapvk_char(raw)
}

/// Decodes a `MapVirtualKeyExW(..., MAPVK_VK_TO_CHAR, ...)` result into a printable label.
#[doc(hidden)]
pub fn decode_mapvk_char(raw: u32) -> Option<String> {
    if raw == 0 {
        return None;
    }
    // Masking to the low UTF-16 code unit also strips the `0x8000_0000` dead-key flag so dead
    // keys display their spacing diacritic, matching macOS `kUCKeyTranslateNoDeadKeysMask`.
    let ch = char::from_u32(raw & 0xffff)?;
    if ch.is_control() || ch.is_whitespace() {
        return None;
    }
    Some(String::from(ch))
}

/// Monotonic counter incremented on the calling thread whenever its active `HKL` changes.
#[doc(hidden)]
pub fn generation() -> u64 {
    // SAFETY: `GetKeyboardLayout(0)` queries the calling thread's active `HKL` without mutation.
    let hkl = unsafe { GetKeyboardLayout(0) };
    if !hkl.is_null() {
        note_hkl(hkl);
    }
    GENERATION.with(Cell::get)
}

fn note_hkl(hkl: HKL) {
    let addr = hkl.addr();
    LAST_HKL.with(|last| {
        let prev = last.get();
        if prev != addr {
            last.set(addr);
            if prev != 0 {
                GENERATION.with(|g| g.set(g.get().wrapping_add(1)));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_mapvk_char_handles_printable_dead_and_non_printable_values() {
        assert_eq!(decode_mapvk_char(u32::from('&')).as_deref(), Some("&"));
        assert_eq!(decode_mapvk_char(u32::from('A')).as_deref(), Some("A"));
        assert_eq!(decode_mapvk_char(u32::from('é')).as_deref(), Some("é"));
        assert_eq!(decode_mapvk_char(0x8000_0000 | u32::from('^')).as_deref(), Some("^"));
        assert_eq!(decode_mapvk_char(0), None);
        assert_eq!(decode_mapvk_char(0x8000_0000), None);
        assert_eq!(decode_mapvk_char(u32::from('\r')), None);
        assert_eq!(decode_mapvk_char(u32::from(' ')), None);
        assert_eq!(decode_mapvk_char(0xd800), None);
    }

    #[test]
    fn note_hkl_bumps_generation_only_on_subsequent_layout_change() {
        LAST_HKL.set(0);
        GENERATION.set(0);
        let us: HKL = std::ptr::without_provenance_mut(0x0409_0409);
        let fr: HKL = std::ptr::without_provenance_mut(0x040c_040c);
        note_hkl(us);
        assert_eq!(GENERATION.get(), 0);
        note_hkl(us);
        assert_eq!(GENERATION.get(), 0);
        note_hkl(fr);
        assert_eq!(GENERATION.get(), 1);
        note_hkl(fr);
        assert_eq!(GENERATION.get(), 1);
        note_hkl(us);
        assert_eq!(GENERATION.get(), 2);
    }
}
