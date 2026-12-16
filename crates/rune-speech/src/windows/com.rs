//! Minimal `#[repr(C)]` SAPI 5 COM vtables, GUIDs, and event structs built on `rune_core::com`.
//!
//! All vtable layouts, GUIDs, flags, and `SPEVENT` bitfields match Windows SDK `um/sapi.h`.

#![allow(unsafe_code)]
#![allow(dead_code)]

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

pub(super) use rune_core::com::{ComInterface, ComPtr, ComResult, Guid, HResult, IUnknownVtbl};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};
use windows_sys::core::{PCWSTR, PWSTR};

// Verified against Windows SDK `um/sapi.h`:
pub(super) const CLSID_SP_VOICE: Guid = Guid::from_u128(0x96749377_3391_11d2_9ee3_00c04f797396);
pub(super) const CLSID_SP_OBJECT_TOKEN_CATEGORY: Guid =
    Guid::from_u128(0xa910187f_0c7a_45ac_92cc_59edafb77b53);

/// Classic SAPI 5 desktop voices registry category (`SPCAT_VOICES`).
pub(super) const SPCAT_VOICES: &str =
    "HKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Speech\\Voices";
/// Windows 10/11 OneCore voices registry category.
pub(super) const SPCAT_ONECORE_VOICES: &str =
    "HKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Speech_OneCore\\Voices";

// `SPEAKFLAGS` from `sapi.h`:
pub(super) const SPF_ASYNC: u32 = 1 << 0;
pub(super) const SPF_PURGEBEFORESPEAK: u32 = 1 << 1;
pub(super) const SPF_IS_XML: u32 = 1 << 3;
pub(super) const SPF_IS_NOT_XML: u32 = 1 << 4;

// `SPEVENTENUM` and `SPFEI_FLAGCHECK` from `sapi.h`:
pub(super) const SPEI_START_INPUT_STREAM: u16 = 1;
pub(super) const SPEI_END_INPUT_STREAM: u16 = 2;
pub(super) const SPEI_WORD_BOUNDARY: u16 = 5;
pub(super) const SPEI_SENTENCE_BOUNDARY: u16 = 7;

const SPEI_RESERVED1: u64 = 30;
const SPEI_RESERVED2: u64 = 33;
/// Required SAPI 5 validation bits (`(1 << SPEI_RESERVED1) | (1 << SPEI_RESERVED2)`).
pub(super) const SPFEI_FLAGCHECK: u64 = (1u64 << SPEI_RESERVED1) | (1u64 << SPEI_RESERVED2);

#[inline]
pub(super) const fn spfei(event_id: u16) -> u64 {
    (1u64 << (event_id as u64)) | SPFEI_FLAGCHECK
}

// `SPEVENTLPARAMTYPE` from `sapi.h`:
const SPET_LPARAM_IS_TOKEN: u16 = 1;
const SPET_LPARAM_IS_OBJECT: u16 = 2;
const SPET_LPARAM_IS_POINTER: u16 = 3;
const SPET_LPARAM_IS_STRING: u16 = 4;

/// `SPEVENT` from `sapi.h`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct SpEvent {
    /// Low 16 bits: `SPEVENTENUM eEventId`; high 16 bits: `SPEVENTLPARAMTYPE elParamType`.
    pub event_id_and_param_type: u32,
    pub stream_num: u32,
    pub audio_stream_offset: u64,
    pub w_param: usize,
    pub l_param: isize,
}

impl SpEvent {
    #[inline]
    pub(super) const fn event_id(&self) -> u16 {
        (self.event_id_and_param_type & 0xFFFF) as u16
    }

    #[inline]
    pub(super) const fn param_type(&self) -> u16 {
        (self.event_id_and_param_type >> 16) as u16
    }

    /// Releases any COM interface or `CoTaskMemAlloc` payload owned by this `SPEVENT`
    /// (matching `SpClearEvent` in `sphelper.h`).
    pub(super) unsafe fn clear(&mut self) {
        let lp = self.l_param as usize;
        if lp != 0 {
            match self.param_type() {
                SPET_LPARAM_IS_TOKEN | SPET_LPARAM_IS_OBJECT => {
                    let obj = ptr::with_exposed_provenance_mut::<*const IUnknownVtbl>(lp);
                    // SAFETY: SAPI guarantees `l_param` is a valid COM interface pointer for
                    // `SPET_LPARAM_IS_TOKEN` / `SPET_LPARAM_IS_OBJECT`.
                    unsafe {
                        ((**obj).Release)(obj.cast());
                    }
                }
                SPET_LPARAM_IS_POINTER | SPET_LPARAM_IS_STRING => {
                    let raw = ptr::with_exposed_provenance::<c_void>(lp);
                    // SAFETY: SAPI allocated `l_param` via `CoTaskMemAlloc`.
                    unsafe {
                        CoTaskMemFree(raw);
                    }
                }
                _ => {}
            }
        }
        *self = Self::default();
    }
}

/// Creates a COM object by `clsid` and returns typed [`ComPtr<I>`] using `CLSCTX_ALL`.
///
/// # Safety
/// Caller must have initialized COM on this thread.
pub(super) unsafe fn co_create_com<I: ComInterface>(clsid: &Guid) -> ComResult<ComPtr<I>> {
    // SAFETY: Caller has initialized COM on this thread; `co_create` queries `I::IID`.
    unsafe { rune_core::com::co_create(clsid, CLSCTX_ALL) }
}

pub(super) struct ISpVoice;
pub(super) struct ISpDataKey;
pub(super) struct ISpObjectToken;
pub(super) struct ISpObjectTokenCategory;
pub(super) struct IEnumSpObjectTokens;

#[repr(C)]
pub(super) struct ISpNotifySourceVtbl {
    pub base: IUnknownVtbl,
    pub set_notify_sink: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub set_notify_window_message:
        unsafe extern "system" fn(*mut c_void, *mut c_void, u32, usize, isize) -> HResult,
    pub set_notify_callback_function:
        unsafe extern "system" fn(*mut c_void, *const c_void, usize, isize) -> HResult,
    pub set_notify_callback_interface:
        unsafe extern "system" fn(*mut c_void, *mut c_void, usize, isize) -> HResult,
    pub set_notify_win32_event: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub wait_for_notify_event: unsafe extern "system" fn(*mut c_void, u32) -> HResult,
    pub get_notify_event_handle: unsafe extern "system" fn(*mut c_void) -> HANDLE,
}

#[repr(C)]
pub(super) struct ISpEventSourceVtbl {
    pub base: ISpNotifySourceVtbl,
    pub set_interest: unsafe extern "system" fn(*mut c_void, u64, u64) -> HResult,
    pub get_events:
        unsafe extern "system" fn(*mut c_void, u32, *mut SpEvent, *mut u32) -> HResult,
    pub get_info: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
}

#[repr(C)]
pub(super) struct ISpVoiceVtbl {
    pub base: ISpEventSourceVtbl,
    pub set_output: unsafe extern "system" fn(*mut c_void, *mut c_void, i32) -> HResult,
    pub get_output_object_token:
        unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub get_output_stream: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub pause: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub resume: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub set_voice: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub get_voice: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub speak: unsafe extern "system" fn(*mut c_void, PCWSTR, u32, *mut u32) -> HResult,
    pub speak_stream:
        unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut u32) -> HResult,
    pub get_status: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut PWSTR) -> HResult,
    pub skip: unsafe extern "system" fn(*mut c_void, PCWSTR, i32, *mut u32) -> HResult,
    pub set_priority: unsafe extern "system" fn(*mut c_void, i32) -> HResult,
    pub get_priority: unsafe extern "system" fn(*mut c_void, *mut i32) -> HResult,
    pub set_alert_boundary: unsafe extern "system" fn(*mut c_void, i32) -> HResult,
    pub get_alert_boundary: unsafe extern "system" fn(*mut c_void, *mut i32) -> HResult,
    pub set_rate: unsafe extern "system" fn(*mut c_void, i32) -> HResult,
    pub get_rate: unsafe extern "system" fn(*mut c_void, *mut i32) -> HResult,
    pub set_volume: unsafe extern "system" fn(*mut c_void, u16) -> HResult,
    pub get_volume: unsafe extern "system" fn(*mut c_void, *mut u16) -> HResult,
    pub wait_until_done: unsafe extern "system" fn(*mut c_void, u32) -> HResult,
    pub set_sync_speak_timeout: unsafe extern "system" fn(*mut c_void, u32) -> HResult,
    pub get_sync_speak_timeout: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
    pub speak_complete_event: unsafe extern "system" fn(*mut c_void) -> HANDLE,
    pub is_ui_supported:
        unsafe extern "system" fn(*mut c_void, PCWSTR, *mut c_void, u32, *mut i32) -> HResult,
    pub display_ui: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        PCWSTR,
        PCWSTR,
        *mut c_void,
        u32,
    ) -> HResult,
}

#[repr(C)]
pub(super) struct ISpDataKeyVtbl {
    pub base: IUnknownVtbl,
    pub set_data: unsafe extern "system" fn(*mut c_void, PCWSTR, u32, *const u8) -> HResult,
    pub get_data: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut u32, *mut u8) -> HResult,
    pub set_string_value: unsafe extern "system" fn(*mut c_void, PCWSTR, PCWSTR) -> HResult,
    pub get_string_value: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut PWSTR) -> HResult,
    pub set_dword: unsafe extern "system" fn(*mut c_void, PCWSTR, u32) -> HResult,
    pub get_dword: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut u32) -> HResult,
    pub open_key: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut *mut c_void) -> HResult,
    pub create_key: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut *mut c_void) -> HResult,
    pub delete_key: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
    pub delete_value: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
    pub enum_keys: unsafe extern "system" fn(*mut c_void, u32, *mut PWSTR) -> HResult,
    pub enum_values: unsafe extern "system" fn(*mut c_void, u32, *mut PWSTR) -> HResult,
}

#[repr(C)]
pub(super) struct ISpObjectTokenVtbl {
    pub base: ISpDataKeyVtbl,
    pub set_id: unsafe extern "system" fn(*mut c_void, PCWSTR, PCWSTR, i32) -> HResult,
    pub get_id: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HResult,
    pub get_category: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub create_instance: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        u32,
        *const Guid,
        *mut *mut c_void,
    ) -> HResult,
    pub get_storage_file_name: unsafe extern "system" fn(
        *mut c_void,
        *const Guid,
        PCWSTR,
        PCWSTR,
        u32,
        *mut PWSTR,
    ) -> HResult,
    pub remove_storage_file_name:
        unsafe extern "system" fn(*mut c_void, *const Guid, PCWSTR, i32) -> HResult,
    pub remove: unsafe extern "system" fn(*mut c_void, *const Guid) -> HResult,
    pub is_ui_supported: unsafe extern "system" fn(
        *mut c_void,
        PCWSTR,
        *mut c_void,
        u32,
        *mut c_void,
        *mut i32,
    ) -> HResult,
    pub display_ui: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        PCWSTR,
        PCWSTR,
        *mut c_void,
        u32,
        *mut c_void,
    ) -> HResult,
    pub matches_attributes: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut i32) -> HResult,
}

#[repr(C)]
pub(super) struct ISpObjectTokenCategoryVtbl {
    pub base: ISpDataKeyVtbl,
    pub set_id: unsafe extern "system" fn(*mut c_void, PCWSTR, i32) -> HResult,
    pub get_id: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HResult,
    pub get_data_key: unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> HResult,
    pub enum_tokens:
        unsafe extern "system" fn(*mut c_void, PCWSTR, PCWSTR, *mut *mut c_void) -> HResult,
    pub set_default_token_id: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
    pub get_default_token_id: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HResult,
}

#[repr(C)]
pub(super) struct IEnumSpObjectTokensVtbl {
    pub base: IUnknownVtbl,
    pub next: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void, *mut u32) -> HResult,
    pub skip: unsafe extern "system" fn(*mut c_void, u32) -> HResult,
    pub reset: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub clone: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub item: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
    pub get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
}

const _: () = {
    assert!(size_of::<ISpNotifySourceVtbl>() == 10 * size_of::<usize>());
    assert!(size_of::<ISpEventSourceVtbl>() == 13 * size_of::<usize>());
    assert!(size_of::<ISpVoiceVtbl>() == 38 * size_of::<usize>());
    assert!(size_of::<ISpDataKeyVtbl>() == 15 * size_of::<usize>());
    assert!(size_of::<ISpObjectTokenVtbl>() == 25 * size_of::<usize>());
    assert!(size_of::<ISpObjectTokenCategoryVtbl>() == 21 * size_of::<usize>());
    assert!(size_of::<IEnumSpObjectTokensVtbl>() == 9 * size_of::<usize>());
};

// SAFETY: `ISpVoiceVtbl` is `#[repr(C)]` with `IUnknownVtbl` at offset 0 and matches `um/sapi.h`.
unsafe impl ComInterface for ISpVoice {
    type Vtbl = ISpVoiceVtbl;
    const IID: Guid = Guid::from_u128(0x6c44df74_72b9_4992_a1ec_ef996e0422d4);
}
// SAFETY: `ISpDataKeyVtbl` is `#[repr(C)]` with `IUnknownVtbl` at offset 0 and matches `um/sapi.h`.
unsafe impl ComInterface for ISpDataKey {
    type Vtbl = ISpDataKeyVtbl;
    const IID: Guid = Guid::from_u128(0x14056581_e16c_11d2_bb90_00c04f8ee6c0);
}
// SAFETY: `ISpObjectTokenVtbl` is `#[repr(C)]` with `IUnknownVtbl` at offset 0 and matches `um/sapi.h`.
unsafe impl ComInterface for ISpObjectToken {
    type Vtbl = ISpObjectTokenVtbl;
    const IID: Guid = Guid::from_u128(0x14056589_e16c_11d2_bb90_00c04f8ee6c0);
}
// SAFETY: `ISpObjectTokenCategoryVtbl` is `#[repr(C)]` with `IUnknownVtbl` at offset 0 and matches `um/sapi.h`.
unsafe impl ComInterface for ISpObjectTokenCategory {
    type Vtbl = ISpObjectTokenCategoryVtbl;
    const IID: Guid = Guid::from_u128(0x2d3d3845_39af_4850_bbf9_40b49780011d);
}
// SAFETY: `IEnumSpObjectTokensVtbl` is `#[repr(C)]` with `IUnknownVtbl` at offset 0 and matches `um/sapi.h`.
unsafe impl ComInterface for IEnumSpObjectTokens {
    type Vtbl = IEnumSpObjectTokensVtbl;
    const IID: Guid = Guid::from_u128(0x06b64f9e_7fda_11d2_b4f2_00c04f797396);
}

/// Converts a NUL-terminated UTF-16 `PWSTR` returned by SAPI into a `String` and frees it
/// with `CoTaskMemFree`.
pub(super) unsafe fn take_co_pwstr(pwstr: PWSTR) -> Option<String> {
    if pwstr.is_null() {
        return None;
    }
    // SAFETY: SAPI guarantees `pwstr` is a NUL-terminated UTF-16 string allocated via `CoTaskMemAlloc`.
    let text = unsafe {
        let mut len = 0usize;
        while *pwstr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16(std::slice::from_raw_parts(pwstr, len)).ok()
    };
    // SAFETY: Freed exactly once after reading.
    unsafe {
        CoTaskMemFree(pwstr.cast());
    }
    text
}

/// Encodes a Rust `&str` into a NUL-terminated UTF-16 buffer for Win32/SAPI calls.
pub(super) fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}