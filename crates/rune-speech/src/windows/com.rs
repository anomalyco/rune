//! Minimal `#[repr(C)]` SAPI 5 COM vtables, GUIDs, event structs, and RAII `ComPtr`.
//!
//! All vtable layouts, GUIDs, flags, and `SPEVENT` bitfields match Windows SDK `um/sapi.h`.

#![allow(unsafe_code)]
#![allow(dead_code)]

use std::ffi::c_void;
use std::ptr::{self, NonNull};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows_core::{GUID, HRESULT, IUnknown, Interface, PCWSTR, PWSTR};

// Verified against Windows SDK `um/sapi.h`:
pub(super) const CLSID_SP_VOICE: GUID = GUID::from_u128(0x96749377_3391_11d2_9ee3_00c04f797396);
pub(super) const CLSID_SP_OBJECT_TOKEN_CATEGORY: GUID =
    GUID::from_u128(0xa910187f_0c7a_45ac_92cc_59edafb77b53);

pub(super) const IID_ISP_VOICE: GUID = GUID::from_u128(0x6c44df74_72b9_4992_a1ec_ef996e0422d4);
pub(super) const IID_ISP_OBJECT_TOKEN_CATEGORY: GUID =
    GUID::from_u128(0x2d3d3845_39af_4850_bbf9_40b49780011d);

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
                    let obj = lp as *mut *const IUnknownVtbl;
                    // SAFETY: SAPI guarantees `l_param` is a valid COM interface pointer for
                    // `SPET_LPARAM_IS_TOKEN` / `SPET_LPARAM_IS_OBJECT`.
                    unsafe {
                        ((**obj).release)(obj.cast());
                    }
                }
                SPET_LPARAM_IS_POINTER | SPET_LPARAM_IS_STRING => {
                    // SAFETY: SAPI allocated `l_param` via `CoTaskMemAlloc`.
                    unsafe {
                        CoTaskMemFree(Some(lp as *const c_void));
                    }
                }
                _ => {}
            }
        }
        *self = Self::default();
    }
}

/// Marker trait for `#[repr(C)]` COM vtable structs starting with [`IUnknownVtbl`].
///
/// # Safety
/// The implementing vtable struct must be `#[repr(C)]` with `IUnknownVtbl` at offset 0.
pub(super) unsafe trait ComVtbl {
    fn iunknown(&self) -> &IUnknownVtbl;
}

/// Owned, reference-counted COM interface pointer releasing automatically on `Drop`.
#[repr(transparent)]
pub(super) struct ComPtr<V: ComVtbl> {
    ptr: NonNull<*const V>,
}

impl<V: ComVtbl> ComPtr<V> {
    /// Wraps an already-AddRef'd raw COM interface pointer.
    ///
    /// # Safety
    /// `raw` must be null or a valid COM interface pointer matching vtable `V`.
    pub(super) unsafe fn from_raw(raw: *mut c_void) -> Option<Self> {
        NonNull::new(raw.cast::<*const V>()).map(|ptr| Self { ptr })
    }

    #[inline]
    pub(super) fn as_ptr(&self) -> *mut c_void {
        self.ptr.as_ptr().cast()
    }

    #[inline]
    pub(super) fn vtbl(&self) -> &V {
        // SAFETY: `self.ptr` points to a live COM object whose first word is its static vtable.
        unsafe { &**self.ptr.as_ptr() }
    }
}

impl<V: ComVtbl> Clone for ComPtr<V> {
    fn clone(&self) -> Self {
        // SAFETY: `self` is a live COM interface pointer; `AddRef` increments its refcount.
        unsafe {
            (self.vtbl().iunknown().add_ref)(self.as_ptr());
        }
        Self { ptr: self.ptr }
    }
}

impl<V: ComVtbl> Drop for ComPtr<V> {
    fn drop(&mut self) {
        // SAFETY: `self` owns one COM reference released exactly once here.
        unsafe {
            (self.vtbl().iunknown().release)(self.as_ptr());
        }
    }
}

/// Creates a COM object by `clsid` and queries `iid` into a typed [`ComPtr`].
pub(super) unsafe fn co_create_com<V: ComVtbl>(
    clsid: &GUID,
    iid: &GUID,
) -> Result<ComPtr<V>, HRESULT> {
    // SAFETY: Caller has initialized COM on this thread; `CoCreateInstance` returns an owned `IUnknown`.
    let unk: IUnknown = unsafe { CoCreateInstance(clsid, None, CLSCTX_ALL) }.map_err(|e| e.code())?;
    let raw_unk = unk.as_raw().cast::<*const IUnknownVtbl>();
    let mut out: *mut c_void = ptr::null_mut();
    // SAFETY: `raw_unk` is a live `IUnknown` with `QueryInterface` at vtable slot 0.
    let hr = unsafe { ((**raw_unk).query_interface)(raw_unk.cast(), iid, &mut out) };
    if hr.is_err() {
        return Err(hr);
    }
    // SAFETY: `QueryInterface` succeeded and returned an AddRef'd pointer for `iid`/`V`.
    unsafe { ComPtr::from_raw(out) }.ok_or(HRESULT(-2147467262))
}

#[repr(C)]
pub(super) struct IUnknownVtbl {
    pub query_interface: unsafe extern "system" fn(
        this: *mut c_void,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT,
    pub add_ref: unsafe extern "system" fn(this: *mut c_void) -> u32,
    pub release: unsafe extern "system" fn(this: *mut c_void) -> u32,
}

#[repr(C)]
pub(super) struct ISpNotifySourceVtbl {
    pub base: IUnknownVtbl,
    pub set_notify_sink: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub set_notify_window_message:
        unsafe extern "system" fn(*mut c_void, *mut c_void, u32, usize, isize) -> HRESULT,
    pub set_notify_callback_function:
        unsafe extern "system" fn(*mut c_void, *const c_void, usize, isize) -> HRESULT,
    pub set_notify_callback_interface:
        unsafe extern "system" fn(*mut c_void, *mut c_void, usize, isize) -> HRESULT,
    pub set_notify_win32_event: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    pub wait_for_notify_event: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    pub get_notify_event_handle: unsafe extern "system" fn(*mut c_void) -> HANDLE,
}

#[repr(C)]
pub(super) struct ISpEventSourceVtbl {
    pub base: ISpNotifySourceVtbl,
    pub set_interest: unsafe extern "system" fn(*mut c_void, u64, u64) -> HRESULT,
    pub get_events:
        unsafe extern "system" fn(*mut c_void, u32, *mut SpEvent, *mut u32) -> HRESULT,
    pub get_info: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
}

#[repr(C)]
pub(super) struct ISpVoiceVtbl {
    pub base: ISpEventSourceVtbl,
    pub set_output: unsafe extern "system" fn(*mut c_void, *mut c_void, i32) -> HRESULT,
    pub get_output_object_token:
        unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    pub get_output_stream: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    pub pause: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    pub resume: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    pub set_voice: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub get_voice: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    pub speak: unsafe extern "system" fn(*mut c_void, PCWSTR, u32, *mut u32) -> HRESULT,
    pub speak_stream:
        unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut u32) -> HRESULT,
    pub get_status: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut PWSTR) -> HRESULT,
    pub skip: unsafe extern "system" fn(*mut c_void, PCWSTR, i32, *mut u32) -> HRESULT,
    pub set_priority: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
    pub get_priority: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
    pub set_alert_boundary: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
    pub get_alert_boundary: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
    pub set_rate: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
    pub get_rate: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
    pub set_volume: unsafe extern "system" fn(*mut c_void, u16) -> HRESULT,
    pub get_volume: unsafe extern "system" fn(*mut c_void, *mut u16) -> HRESULT,
    pub wait_until_done: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    pub set_sync_speak_timeout: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    pub get_sync_speak_timeout: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    pub speak_complete_event: unsafe extern "system" fn(*mut c_void) -> HANDLE,
    pub is_ui_supported:
        unsafe extern "system" fn(*mut c_void, PCWSTR, *mut c_void, u32, *mut i32) -> HRESULT,
    pub display_ui: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        PCWSTR,
        PCWSTR,
        *mut c_void,
        u32,
    ) -> HRESULT,
}

#[repr(C)]
pub(super) struct ISpDataKeyVtbl {
    pub base: IUnknownVtbl,
    pub set_data: unsafe extern "system" fn(*mut c_void, PCWSTR, u32, *const u8) -> HRESULT,
    pub get_data: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut u32, *mut u8) -> HRESULT,
    pub set_string_value: unsafe extern "system" fn(*mut c_void, PCWSTR, PCWSTR) -> HRESULT,
    pub get_string_value: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut PWSTR) -> HRESULT,
    pub set_dword: unsafe extern "system" fn(*mut c_void, PCWSTR, u32) -> HRESULT,
    pub get_dword: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut u32) -> HRESULT,
    pub open_key: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut *mut c_void) -> HRESULT,
    pub create_key: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut *mut c_void) -> HRESULT,
    pub delete_key: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    pub delete_value: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    pub enum_keys: unsafe extern "system" fn(*mut c_void, u32, *mut PWSTR) -> HRESULT,
    pub enum_values: unsafe extern "system" fn(*mut c_void, u32, *mut PWSTR) -> HRESULT,
}

#[repr(C)]
pub(super) struct ISpObjectTokenVtbl {
    pub base: ISpDataKeyVtbl,
    pub set_id: unsafe extern "system" fn(*mut c_void, PCWSTR, PCWSTR, i32) -> HRESULT,
    pub get_id: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    pub get_category: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    pub create_instance: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        u32,
        *const GUID,
        *mut *mut c_void,
    ) -> HRESULT,
    pub get_storage_file_name: unsafe extern "system" fn(
        *mut c_void,
        *const GUID,
        PCWSTR,
        PCWSTR,
        u32,
        *mut PWSTR,
    ) -> HRESULT,
    pub remove_storage_file_name:
        unsafe extern "system" fn(*mut c_void, *const GUID, PCWSTR, i32) -> HRESULT,
    pub remove: unsafe extern "system" fn(*mut c_void, *const GUID) -> HRESULT,
    pub is_ui_supported: unsafe extern "system" fn(
        *mut c_void,
        PCWSTR,
        *mut c_void,
        u32,
        *mut c_void,
        *mut i32,
    ) -> HRESULT,
    pub display_ui: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        PCWSTR,
        PCWSTR,
        *mut c_void,
        u32,
        *mut c_void,
    ) -> HRESULT,
    pub matches_attributes: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut i32) -> HRESULT,
}

#[repr(C)]
pub(super) struct ISpObjectTokenCategoryVtbl {
    pub base: ISpDataKeyVtbl,
    pub set_id: unsafe extern "system" fn(*mut c_void, PCWSTR, i32) -> HRESULT,
    pub get_id: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    pub get_data_key: unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> HRESULT,
    pub enum_tokens:
        unsafe extern "system" fn(*mut c_void, PCWSTR, PCWSTR, *mut *mut c_void) -> HRESULT,
    pub set_default_token_id: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    pub get_default_token_id: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
}

#[repr(C)]
pub(super) struct IEnumSpObjectTokensVtbl {
    pub base: IUnknownVtbl,
    pub next:
        unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void, *mut u32) -> HRESULT,
    pub skip: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    pub reset: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    pub clone: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    pub item: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
    pub get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
}

// SAFETY: `ISpVoiceVtbl` is `#[repr(C)]` with `IUnknownVtbl` at byte offset 0.
unsafe impl ComVtbl for ISpVoiceVtbl {
    fn iunknown(&self) -> &IUnknownVtbl {
        &self.base.base.base
    }
}
// SAFETY: `ISpDataKeyVtbl` is `#[repr(C)]` with `IUnknownVtbl` at byte offset 0.
unsafe impl ComVtbl for ISpDataKeyVtbl {
    fn iunknown(&self) -> &IUnknownVtbl {
        &self.base
    }
}
// SAFETY: `ISpObjectTokenVtbl` is `#[repr(C)]` with `IUnknownVtbl` at byte offset 0.
unsafe impl ComVtbl for ISpObjectTokenVtbl {
    fn iunknown(&self) -> &IUnknownVtbl {
        &self.base.base
    }
}
// SAFETY: `ISpObjectTokenCategoryVtbl` is `#[repr(C)]` with `IUnknownVtbl` at byte offset 0.
unsafe impl ComVtbl for ISpObjectTokenCategoryVtbl {
    fn iunknown(&self) -> &IUnknownVtbl {
        &self.base.base
    }
}
// SAFETY: `IEnumSpObjectTokensVtbl` is `#[repr(C)]` with `IUnknownVtbl` at byte offset 0.
unsafe impl ComVtbl for IEnumSpObjectTokensVtbl {
    fn iunknown(&self) -> &IUnknownVtbl {
        &self.base
    }
}

/// Converts a NUL-terminated UTF-16 `PWSTR` returned by SAPI into a `String` and frees it
/// with `CoTaskMemFree`.
pub(super) unsafe fn take_co_pwstr(pwstr: PWSTR) -> Option<String> {
    if pwstr.is_null() {
        return None;
    }
    // SAFETY: SAPI guarantees `pwstr` is a NUL-terminated UTF-16 string allocated via `CoTaskMemAlloc`.
    let text = unsafe { pwstr.to_string().ok() };
    // SAFETY: Freed exactly once after reading.
    unsafe {
        CoTaskMemFree(Some(pwstr.0.cast()));
    }
    text
}

/// Encodes a Rust `&str` into a NUL-terminated UTF-16 buffer for Win32/SAPI calls.
pub(super) fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}