#![cfg(target_os = "windows")]
#![allow(non_snake_case, non_upper_case_globals, unsafe_code, unused_macros, dead_code, unused_imports, clippy::all)]

//! Exhaustive ABI parity suite verifying `rune-win32` against `windows-sys` 0.61.2:
//! - `size_of` and `align_of` for every struct, union, and type alias.
//! - `offset_of!` for every field of every struct.
//! - Exact type and value equality for every constant (scalars, pointers, floats, GUIDs).
//! - `Default` availability matching `windows-sys`.
//! - `core` primitives, `GUID::from_u128`, base COM vtables, and `s!` / `w!` macros.
//! - Live link-time and load-time PE import verification for 442 of 443 `raw-dylib` Win32
//!   functions; the remaining function (`comctl32.dll!TaskDialogIndirect`) receives exact
//!   `unsafe extern "system" fn` signature-only verification (matching `windows_sys`) because
//!   this unmanifested test executable lacks a ComCtl32 v6.0 WinSxS manifest.

use core::mem::{align_of, offset_of, size_of};

macro_rules! check_layout {
    ($($p:ident)::+) => {
        assert_eq!(
            ::core::mem::size_of::<rune_win32::$($p)::+>(),
            ::core::mem::size_of::<windows_sys::$($p)::+>(),
            concat!("size_of mismatch for ", stringify!($($p)::+)),
        );
        assert_eq!(
            ::core::mem::align_of::<rune_win32::$($p)::+>(),
            ::core::mem::align_of::<windows_sys::$($p)::+>(),
            concat!("align_of mismatch for ", stringify!($($p)::+)),
        );
    };
}

macro_rules! check_offsets {
    ($($p:ident)::+ => $($f:ident),+ $(,)?) => {{
        type R = rune_win32::$($p)::+;
        type W = windows_sys::$($p)::+;
        const NAME: &str = stringify!($($p)::+);
        $(
            assert_eq!(
                ::core::mem::offset_of!(R, $f),
                ::core::mem::offset_of!(W, $f),
                "offset_of mismatch for {NAME}.{}",
                stringify!($f),
            );
        )+
    }};
}

macro_rules! check_val {
    ($($p:ident)::+) => {
        crate::assert_same_val(
            stringify!($($p)::+),
            rune_win32::$($p)::+,
            windows_sys::$($p)::+,
        );
    };
}

macro_rules! check_ptr_const {
    ($($p:ident)::+) => {
        crate::assert_same_ptr(
            stringify!($($p)::+),
            rune_win32::$($p)::+,
            windows_sys::$($p)::+,
        );
    };
}

macro_rules! check_ptr_mut {
    ($($p:ident)::+) => {
        crate::assert_same_mut_ptr(
            stringify!($($p)::+),
            rune_win32::$($p)::+,
            windows_sys::$($p)::+,
        );
    };
}

macro_rules! check_float_const {
    ($($p:ident)::+) => {
        crate::assert_same_f64(
            stringify!($($p)::+),
            rune_win32::$($p)::+,
            windows_sys::$($p)::+,
        );
    };
}

macro_rules! check_guid {
    ($($p:ident)::+) => {
        crate::assert_same_guid(
            stringify!($($p)::+),
            rune_win32::$($p)::+,
            windows_sys::$($p)::+,
        );
    };
}

#[path = "abi_parity/consts0.rs"]
mod consts0;
#[path = "abi_parity/consts1.rs"]
mod consts1;
#[path = "abi_parity/funcs0.rs"]
mod funcs0;
#[path = "abi_parity/layout0.rs"]
mod layout0;
#[path = "abi_parity/layout1.rs"]
mod layout1;

pub fn check_default<T: Default + Copy>() {
    let _ = core::hint::black_box(T::default());
}

pub fn assert_same_val<T: PartialEq + core::fmt::Debug>(name: &str, a: T, b: T) {
    assert_eq!(a, b, "const mismatch for {name}");
}

pub fn assert_same_ptr<T>(name: &str, a: *const T, b: *const T) {
    assert_eq!(a as usize, b as usize, "ptr const mismatch for {name}");
}

pub fn assert_same_mut_ptr<T>(name: &str, a: *mut T, b: *mut T) {
    assert_eq!(a as usize, b as usize, "mut ptr const mismatch for {name}");
}

pub fn assert_same_f64(name: &str, a: f64, b: f64) {
    assert_eq!(a.to_bits(), b.to_bits(), "f64 const mismatch for {name}");
}

pub fn assert_same_guid(name: &str, a: rune_win32::core::GUID, b: windows_sys::core::GUID) {
    assert_eq!(
        (a.data1, a.data2, a.data3, a.data4),
        (b.data1, b.data2, b.data3, b.data4),
        "GUID mismatch for {name}",
    );
}

pub fn touch_fn(addr: usize, name: &str) {
    assert_ne!(core::hint::black_box(addr), 0, "null import address for {name}");
}

unsafe fn read_cstr(mut p: *const u8) -> Vec<u8> {
    let mut out = Vec::new();
    // SAFETY: Caller passes a NUL-terminated static literal pointer from `s!`.
    unsafe {
        while *p != 0 {
            out.push(*p);
            p = p.add(1);
        }
    }
    out
}

unsafe fn read_wstr(mut p: *const u16) -> Vec<u16> {
    let mut out = Vec::new();
    // SAFETY: Caller passes a NUL-terminated static literal pointer from `w!`.
    unsafe {
        while *p != 0 {
            out.push(*p);
            p = p.add(1);
        }
    }
    out
}

#[test]
fn core_primitives_and_literals() {
    check_layout!(core::BOOL);
    check_layout!(core::HRESULT);
    check_layout!(core::PSTR);
    check_layout!(core::PWSTR);
    check_layout!(core::PCSTR);
    check_layout!(core::PCWSTR);
    check_layout!(core::BSTR);
    check_layout!(core::HSTRING);
    check_layout!(core::GUID);
    check_offsets!(core::GUID => data1, data2, data3, data4);
    check_layout!(core::IUnknown_Vtbl);
    check_offsets!(core::IUnknown_Vtbl => QueryInterface, AddRef, Release);
    check_layout!(core::IInspectable_Vtbl);
    check_offsets!(core::IInspectable_Vtbl => base, GetIids, GetRuntimeClassName, GetTrustLevel);
    check_default::<rune_win32::core::GUID>();
    check_guid!(core::IID_IUnknown);
    check_guid!(core::IID_IInspectable);

    assert_same_guid(
        "GUID::from_u128",
        rune_win32::core::GUID::from_u128(0x0123_4567_89ab_cdef_fedc_ba98_7654_3210),
        windows_sys::core::GUID::from_u128(0x0123_4567_89ab_cdef_fedc_ba98_7654_3210),
    );

    // Const evaluation works for both crate-root and `core::` paths.
    const _: rune_win32::core::PCSTR = rune_win32::s!("const-ansi");
    const _: rune_win32::core::PCSTR = rune_win32::core::s!("const-ansi");
    const _: rune_win32::core::PCWSTR = rune_win32::w!("const-wide");
    const _: rune_win32::core::PCWSTR = rune_win32::core::w!("const-wide");

    macro_rules! cmp_lit {
        ($lit:literal) => {
            // SAFETY: Both macros expand to NUL-terminated static arrays.
            unsafe {
                assert_eq!(read_cstr(rune_win32::s!($lit)), read_cstr(windows_sys::s!($lit)));
                assert_eq!(read_cstr(rune_win32::core::s!($lit)), read_cstr(windows_sys::core::s!($lit)));
                assert_eq!(read_wstr(rune_win32::w!($lit)), read_wstr(windows_sys::w!($lit)));
                assert_eq!(read_wstr(rune_win32::core::w!($lit)), read_wstr(windows_sys::core::w!($lit)));
            }
        };
    }

    cmp_lit!("");
    cmp_lit!("Hello, Win32!");
    cmp_lit!("caf\u{00e9}");
    cmp_lit!("\u{65e5}\u{672c}\u{8a9e}");
    cmp_lit!("\u{1f980}\u{1f680}");
    let _ = (size_of::<usize>(), align_of::<usize>(), offset_of!(rune_win32::core::GUID, data1));
}
