//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("imm32.dll" "system" {
    pub fn ImmAssociateContextEx(param0: crate::Win32::Foundation::HWND, param1: HIMC, param2: u32) -> crate::core::BOOL;
    pub fn ImmGetCompositionStringW(param0: HIMC, param1: IME_COMPOSITION_STRING, lpbuf: *mut ::core::ffi::c_void, dwbuflen: u32) -> i32;
    pub fn ImmGetContext(param0: crate::Win32::Foundation::HWND) -> HIMC;
    pub fn ImmGetConversionStatus(param0: HIMC, lpfdwconversion: *mut IME_CONVERSION_MODE, lpfdwsentence: *mut IME_SENTENCE_MODE) -> crate::core::BOOL;
    pub fn ImmGetOpenStatus(param0: HIMC) -> crate::core::BOOL;
    pub fn ImmIsIME(param0: crate::Win32::UI::Input::KeyboardAndMouse::HKL) -> crate::core::BOOL;
    pub fn ImmNotifyIME(param0: HIMC, dwaction: NOTIFY_IME_ACTION, dwindex: NOTIFY_IME_INDEX, dwvalue: u32) -> crate::core::BOOL;
    pub fn ImmReleaseContext(param0: crate::Win32::Foundation::HWND, param1: HIMC) -> crate::core::BOOL;
    pub fn ImmSetCandidateWindow(param0: HIMC, lpcandidate: *const CANDIDATEFORM) -> crate::core::BOOL;
    pub fn ImmSetCompositionWindow(param0: HIMC, lpcompform: *const COMPOSITIONFORM) -> crate::core::BOOL;
});

pub type HIMC = *mut ::core::ffi::c_void;
pub type IME_COMPOSITION_STRING = u32;
pub type IME_CONVERSION_MODE = u32;
pub type IME_SENTENCE_MODE = u32;
pub type NOTIFY_IME_ACTION = u32;
pub type NOTIFY_IME_INDEX = u32;

pub const ATTR_CONVERTED: u32 = 2u32;
pub const ATTR_INPUT: u32 = 0u32;
pub const ATTR_TARGET_CONVERTED: u32 = 1u32;
pub const ATTR_TARGET_NOTCONVERTED: u32 = 3u32;
pub const CFS_EXCLUDE: u32 = 128u32;
pub const CFS_POINT: u32 = 2u32;
pub const CPS_CANCEL: NOTIFY_IME_INDEX = 4u32;
pub const CS_NOMOVECARET: u32 = 16384u32;
pub const GCS_COMPATTR: IME_COMPOSITION_STRING = 16u32;
pub const GCS_COMPCLAUSE: IME_COMPOSITION_STRING = 32u32;
pub const GCS_COMPSTR: IME_COMPOSITION_STRING = 8u32;
pub const GCS_CURSORPOS: IME_COMPOSITION_STRING = 128u32;
pub const GCS_RESULTSTR: IME_COMPOSITION_STRING = 2048u32;
pub const IACE_CHILDREN: u32 = 1u32;
pub const IACE_DEFAULT: u32 = 16u32;
pub const IME_CMODE_ALPHANUMERIC: IME_CONVERSION_MODE = 0u32;
pub const IME_CMODE_NATIVE: IME_CONVERSION_MODE = 1u32;
pub const IMN_CHANGECANDIDATE: u32 = 3u32;
pub const IMN_CLOSECANDIDATE: u32 = 4u32;
pub const IMN_OPENCANDIDATE: u32 = 5u32;
pub const IMN_SETCANDIDATEPOS: u32 = 9u32;
pub const IMN_SETCONVERSIONMODE: u32 = 6u32;
pub const IMN_SETOPENSTATUS: u32 = 8u32;
pub const IMR_CONFIRMRECONVERTSTRING: u32 = 5u32;
pub const IMR_DOCUMENTFEED: u32 = 7u32;
pub const IMR_QUERYCHARPOSITION: u32 = 6u32;
pub const IMR_RECONVERTSTRING: u32 = 4u32;
pub const ISC_SHOWUIALL: u32 = 3221225487u32;
pub const ISC_SHOWUIALLCANDIDATEWINDOW: u32 = 15u32;
pub const ISC_SHOWUICANDIDATEWINDOW: u32 = 1u32;
pub const ISC_SHOWUICOMPOSITIONWINDOW: u32 = 2147483648u32;
pub const ISC_SHOWUIGUIDELINE: u32 = 1073741824u32;
pub const NI_COMPOSITIONSTR: NOTIFY_IME_ACTION = 21u32;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CANDIDATEFORM {
    pub dwIndex: u32,
    pub dwStyle: u32,
    pub ptCurrentPos: crate::Win32::Foundation::POINT,
    pub rcArea: crate::Win32::Foundation::RECT,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct COMPOSITIONFORM {
    pub dwStyle: u32,
    pub ptCurrentPos: crate::Win32::Foundation::POINT,
    pub rcArea: crate::Win32::Foundation::RECT,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct IMECHARPOSITION {
    pub dwSize: u32,
    pub dwCharPos: u32,
    pub pt: crate::Win32::Foundation::POINT,
    pub cLineHeight: u32,
    pub rcDocument: crate::Win32::Foundation::RECT,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RECONVERTSTRING {
    pub dwSize: u32,
    pub dwVersion: u32,
    pub dwStrLen: u32,
    pub dwStrOffset: u32,
    pub dwCompStrLen: u32,
    pub dwCompStrOffset: u32,
    pub dwTargetStrLen: u32,
    pub dwTargetStrOffset: u32,
}
