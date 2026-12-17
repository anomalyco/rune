//! Unit tests for Win32 `uxtheme.dll` ordinal 132 (`ShouldAppsUseDarkMode`) FFI decoding.

use crate::win32::dll::{self, ShouldAppsUseDarkModeFn};

use super::{decode_should_apps_use_dark_mode, win10_build_version};

extern "system" fn stub_0x40() -> u8 {
    0x40
}

extern "system" fn stub_0xfe() -> u8 {
    0xfe
}

extern "system" fn stub_0x41() -> u8 {
    0x41
}

extern "system" fn stub_0xff() -> u8 {
    0xff
}

fn assert_stub_decode(stub: ShouldAppsUseDarkModeFn, expected_raw: u8, expected_dark: bool) {
    // SAFETY: each stub is a pure `extern "system" fn() -> u8` returning a constant byte.
    let raw: u8 = unsafe { stub() };
    assert_eq!(raw, expected_raw, "stub returned unexpected raw byte");
    assert_eq!(
        decode_should_apps_use_dark_mode(raw),
        expected_dark,
        "unexpected dark-mode decode for stub byte {raw:#04x}",
    );
}

#[test]
fn decode_should_apps_use_dark_mode_tests_only_bit_zero_across_all_u8_values() {
    const CONST_FALSE: bool = decode_should_apps_use_dark_mode(0xfe);
    const CONST_TRUE: bool = decode_should_apps_use_dark_mode(0x41);
    assert!(!CONST_FALSE);
    assert!(CONST_TRUE);

    for raw in 0u8..=255u8 {
        assert_eq!(
            decode_should_apps_use_dark_mode(raw),
            (raw & 1) == 1,
            "unexpected dark-mode decode for raw byte {raw:#04x}",
        );
    }
}

#[test]
fn should_apps_use_dark_mode_fn_accepts_unmasked_upper_bits_via_u8_stubs() {
    assert_stub_decode(stub_0x40, 0x40, false);
    assert_stub_decode(stub_0xfe, 0xfe, false);
    assert_stub_decode(stub_0x41, 0x41, true);
    assert_stub_decode(stub_0xff, 0xff, true);
}

#[test]
fn live_should_apps_use_dark_mode_fn_smoke_on_win10_17763_plus() {
    if !win10_build_version().is_some_and(|build| build >= 17763) {
        return;
    }
    let Some(func) = dll::should_apps_use_dark_mode_fn() else {
        return;
    };
    // SAFETY: `uxtheme.dll` ordinal 132 takes no arguments on Win10 >= 17763 and returns a raw
    // byte in `AL`; reading it as `u8` is sound regardless of bits 1..=7.
    let raw: u8 = unsafe { func() };
    assert_eq!(decode_should_apps_use_dark_mode(raw), (raw & 1) != 0);
}
