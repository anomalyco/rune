//! Bindings extracted from `windows-sys` 0.61.2.

pub type _AUDCLNT_BUFFERFLAGS = i32;
pub type AUDCLNT_SHAREMODE = i32;
pub type DEVICE_STATE = u32;
pub type EDataFlow = i32;
pub type ERole = i32;

pub const AUDCLNT_BUFFERFLAGS_SILENT: _AUDCLNT_BUFFERFLAGS = 2i32;
pub const AUDCLNT_E_DEVICE_INVALIDATED: crate::core::HRESULT = 0x88890004_u32 as _;
pub const AUDCLNT_E_ENDPOINT_CREATE_FAILED: crate::core::HRESULT = 0x8889000F_u32 as _;
pub const AUDCLNT_E_RESOURCES_INVALIDATED: crate::core::HRESULT = 0x88890026_u32 as _;
pub const AUDCLNT_E_SERVICE_NOT_RUNNING: crate::core::HRESULT = 0x88890010_u32 as _;
pub const AUDCLNT_SHAREMODE_SHARED: AUDCLNT_SHAREMODE = 0i32;
pub const AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM: u32 = 2147483648u32;
pub const AUDCLNT_STREAMFLAGS_EVENTCALLBACK: u32 = 262144u32;
pub const AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY: u32 = 134217728u32;
pub const DEVICE_STATE_ACTIVE: DEVICE_STATE = 1u32;
pub const eCapture: EDataFlow = 1i32;
pub const eConsole: ERole = 0i32;
pub const eMultimedia: ERole = 1i32;
pub const eRender: EDataFlow = 0i32;

#[repr(C, packed(1))]
#[derive(Clone, Copy, Default)]
pub struct WAVEFORMATEX {
    pub wFormatTag: u16,
    pub nChannels: u16,
    pub nSamplesPerSec: u32,
    pub nAvgBytesPerSec: u32,
    pub nBlockAlign: u16,
    pub wBitsPerSample: u16,
    pub cbSize: u16,
}
