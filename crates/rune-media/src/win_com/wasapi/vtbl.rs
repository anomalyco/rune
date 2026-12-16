//! WASAPI, MMDevice, and `IPropertyStore` COM vtables with compile-time slot locks.

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use windows_sys::Win32::Foundation::{HANDLE, PROPERTYKEY};
use windows_sys::Win32::Media::Audio::{AUDCLNT_SHAREMODE, DEVICE_STATE, EDataFlow, ERole, WAVEFORMATEX};
use windows_sys::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows_sys::Win32::System::Com::{CLSCTX, STGM};
use windows_sys::core::{PCWSTR, PWSTR};

use crate::win_com::{Guid, HResult, IUnknownVtbl};

#[repr(C)]
pub(crate) struct IMMDeviceEnumeratorVtbl {
    pub base: IUnknownVtbl,
    pub EnumAudioEndpoints: unsafe extern "system" fn(
        this: *mut c_void,
        data_flow: EDataFlow,
        state_mask: DEVICE_STATE,
        devices: *mut *mut c_void,
    ) -> HResult,
    pub GetDefaultAudioEndpoint: unsafe extern "system" fn(
        this: *mut c_void,
        data_flow: EDataFlow,
        role: ERole,
        endpoint: *mut *mut c_void,
    ) -> HResult,
    pub GetDevice: unsafe extern "system" fn(
        this: *mut c_void,
        id: PCWSTR,
        device: *mut *mut c_void,
    ) -> HResult,
    pub RegisterEndpointNotificationCallback:
        unsafe extern "system" fn(this: *mut c_void, client: *mut c_void) -> HResult,
    pub UnregisterEndpointNotificationCallback:
        unsafe extern "system" fn(this: *mut c_void, client: *mut c_void) -> HResult,
}

#[repr(C)]
pub(crate) struct IMMDeviceVtbl {
    pub base: IUnknownVtbl,
    pub Activate: unsafe extern "system" fn(
        this: *mut c_void,
        iid: *const Guid,
        clsctx: CLSCTX,
        activation_params: *const PROPVARIANT,
        interface: *mut *mut c_void,
    ) -> HResult,
    pub OpenPropertyStore: unsafe extern "system" fn(
        this: *mut c_void,
        access: STGM,
        properties: *mut *mut c_void,
    ) -> HResult,
    pub GetId: unsafe extern "system" fn(this: *mut c_void, id: *mut PWSTR) -> HResult,
    pub GetState: unsafe extern "system" fn(this: *mut c_void, state: *mut DEVICE_STATE) -> HResult,
}

#[repr(C)]
pub(crate) struct IMMDeviceCollectionVtbl {
    pub base: IUnknownVtbl,
    pub GetCount: unsafe extern "system" fn(this: *mut c_void, count: *mut u32) -> HResult,
    pub Item: unsafe extern "system" fn(
        this: *mut c_void,
        index: u32,
        device: *mut *mut c_void,
    ) -> HResult,
}

#[repr(C)]
pub(crate) struct IMMEndpointVtbl {
    pub base: IUnknownVtbl,
    pub GetDataFlow:
        unsafe extern "system" fn(this: *mut c_void, data_flow: *mut EDataFlow) -> HResult,
}

#[repr(C)]
pub(crate) struct IMMNotificationClientVtbl {
    pub base: IUnknownVtbl,
    pub OnDeviceStateChanged: unsafe extern "system" fn(
        this: *mut c_void,
        device_id: PCWSTR,
        new_state: DEVICE_STATE,
    ) -> HResult,
    pub OnDeviceAdded: unsafe extern "system" fn(this: *mut c_void, device_id: PCWSTR) -> HResult,
    pub OnDeviceRemoved: unsafe extern "system" fn(this: *mut c_void, device_id: PCWSTR) -> HResult,
    pub OnDefaultDeviceChanged: unsafe extern "system" fn(
        this: *mut c_void,
        flow: EDataFlow,
        role: ERole,
        default_device_id: PCWSTR,
    ) -> HResult,
    pub OnPropertyValueChanged: unsafe extern "system" fn(
        this: *mut c_void,
        device_id: PCWSTR,
        key: PROPERTYKEY,
    ) -> HResult,
}

#[repr(C)]
pub(crate) struct IAudioClientVtbl {
    pub base: IUnknownVtbl,
    pub Initialize: unsafe extern "system" fn(
        this: *mut c_void,
        share_mode: AUDCLNT_SHAREMODE,
        stream_flags: u32,
        buffer_duration: i64,
        periodicity: i64,
        format: *const WAVEFORMATEX,
        audio_session_guid: *const Guid,
    ) -> HResult,
    pub GetBufferSize:
        unsafe extern "system" fn(this: *mut c_void, num_buffer_frames: *mut u32) -> HResult,
    pub GetStreamLatency:
        unsafe extern "system" fn(this: *mut c_void, latency: *mut i64) -> HResult,
    pub GetCurrentPadding:
        unsafe extern "system" fn(this: *mut c_void, num_padding_frames: *mut u32) -> HResult,
    pub _pad_7: usize,
    pub GetMixFormat:
        unsafe extern "system" fn(this: *mut c_void, device_format: *mut *mut WAVEFORMATEX)
            -> HResult,
    pub _pad_9: usize,
    pub Start: unsafe extern "system" fn(this: *mut c_void) -> HResult,
    pub Stop: unsafe extern "system" fn(this: *mut c_void) -> HResult,
    pub Reset: unsafe extern "system" fn(this: *mut c_void) -> HResult,
    pub SetEventHandle: unsafe extern "system" fn(this: *mut c_void, event: HANDLE) -> HResult,
    pub GetService: unsafe extern "system" fn(
        this: *mut c_void,
        riid: *const Guid,
        service: *mut *mut c_void,
    ) -> HResult,
}

#[repr(C)]
pub(crate) struct IAudioRenderClientVtbl {
    pub base: IUnknownVtbl,
    pub GetBuffer: unsafe extern "system" fn(
        this: *mut c_void,
        num_frames_requested: u32,
        data: *mut *mut u8,
    ) -> HResult,
    pub ReleaseBuffer: unsafe extern "system" fn(
        this: *mut c_void,
        num_frames_written: u32,
        flags: u32,
    ) -> HResult,
}

#[repr(C)]
pub(crate) struct IAudioCaptureClientVtbl {
    pub base: IUnknownVtbl,
    pub GetBuffer: unsafe extern "system" fn(
        this: *mut c_void,
        data: *mut *mut u8,
        num_frames_to_read: *mut u32,
        flags: *mut u32,
        device_position: *mut u64,
        qpc_position: *mut u64,
    ) -> HResult,
    pub ReleaseBuffer:
        unsafe extern "system" fn(this: *mut c_void, num_frames_read: u32) -> HResult,
    pub GetNextPacketSize:
        unsafe extern "system" fn(this: *mut c_void, num_frames_in_next_packet: *mut u32)
            -> HResult,
}

#[repr(C)]
pub(crate) struct IAudioClockVtbl {
    pub base: IUnknownVtbl,
    pub GetFrequency:
        unsafe extern "system" fn(this: *mut c_void, frequency: *mut u64) -> HResult,
    pub GetPosition: unsafe extern "system" fn(
        this: *mut c_void,
        position: *mut u64,
        qpc_position: *mut u64,
    ) -> HResult,
    pub _pad_5: usize,
}

#[repr(C)]
pub(crate) struct IAudioStreamVolumeVtbl {
    pub base: IUnknownVtbl,
    pub GetChannelCount: unsafe extern "system" fn(this: *mut c_void, count: *mut u32) -> HResult,
    pub _pad_4_5: [usize; 2],
    pub SetAllVolumes: unsafe extern "system" fn(
        this: *mut c_void,
        count: u32,
        volumes: *const f32,
    ) -> HResult,
    pub _pad_7: usize,
}

#[repr(C)]
pub(crate) struct IPropertyStoreVtbl {
    pub base: IUnknownVtbl,
    pub _pad_3_4: [usize; 2],
    pub GetValue: unsafe extern "system" fn(
        this: *mut c_void,
        key: *const PROPERTYKEY,
        value: *mut PROPVARIANT,
    ) -> HResult,
    pub _pad_6_7: [usize; 2],
}

const _: () = {
    const PTR: usize = size_of::<usize>();
    assert!(size_of::<IMMDeviceEnumeratorVtbl>() == 8 * PTR);
    assert!(offset_of!(IMMDeviceEnumeratorVtbl, EnumAudioEndpoints) == 3 * PTR);
    assert!(offset_of!(IMMDeviceEnumeratorVtbl, GetDefaultAudioEndpoint) == 4 * PTR);
    assert!(offset_of!(IMMDeviceEnumeratorVtbl, GetDevice) == 5 * PTR);
    assert!(offset_of!(IMMDeviceEnumeratorVtbl, RegisterEndpointNotificationCallback) == 6 * PTR);
    assert!(offset_of!(IMMDeviceEnumeratorVtbl, UnregisterEndpointNotificationCallback) == 7 * PTR);
    assert!(size_of::<IMMDeviceVtbl>() == 7 * PTR);
    assert!(offset_of!(IMMDeviceVtbl, Activate) == 3 * PTR);
    assert!(offset_of!(IMMDeviceVtbl, OpenPropertyStore) == 4 * PTR);
    assert!(offset_of!(IMMDeviceVtbl, GetId) == 5 * PTR);
    assert!(offset_of!(IMMDeviceVtbl, GetState) == 6 * PTR);
    assert!(size_of::<IMMDeviceCollectionVtbl>() == 5 * PTR);
    assert!(offset_of!(IMMDeviceCollectionVtbl, GetCount) == 3 * PTR);
    assert!(offset_of!(IMMDeviceCollectionVtbl, Item) == 4 * PTR);
    assert!(size_of::<IMMEndpointVtbl>() == 4 * PTR);
    assert!(offset_of!(IMMEndpointVtbl, GetDataFlow) == 3 * PTR);
    assert!(size_of::<IMMNotificationClientVtbl>() == 8 * PTR);
    assert!(offset_of!(IMMNotificationClientVtbl, OnDeviceStateChanged) == 3 * PTR);
    assert!(offset_of!(IMMNotificationClientVtbl, OnDeviceAdded) == 4 * PTR);
    assert!(offset_of!(IMMNotificationClientVtbl, OnDeviceRemoved) == 5 * PTR);
    assert!(offset_of!(IMMNotificationClientVtbl, OnDefaultDeviceChanged) == 6 * PTR);
    assert!(offset_of!(IMMNotificationClientVtbl, OnPropertyValueChanged) == 7 * PTR);
    assert!(size_of::<IAudioClientVtbl>() == 15 * PTR);
    assert!(offset_of!(IAudioClientVtbl, Initialize) == 3 * PTR);
    assert!(offset_of!(IAudioClientVtbl, GetBufferSize) == 4 * PTR);
    assert!(offset_of!(IAudioClientVtbl, GetStreamLatency) == 5 * PTR);
    assert!(offset_of!(IAudioClientVtbl, GetCurrentPadding) == 6 * PTR);
    assert!(offset_of!(IAudioClientVtbl, GetMixFormat) == 8 * PTR);
    assert!(offset_of!(IAudioClientVtbl, Start) == 10 * PTR);
    assert!(offset_of!(IAudioClientVtbl, Stop) == 11 * PTR);
    assert!(offset_of!(IAudioClientVtbl, Reset) == 12 * PTR);
    assert!(offset_of!(IAudioClientVtbl, SetEventHandle) == 13 * PTR);
    assert!(offset_of!(IAudioClientVtbl, GetService) == 14 * PTR);
    assert!(size_of::<IAudioRenderClientVtbl>() == 5 * PTR);
    assert!(offset_of!(IAudioRenderClientVtbl, GetBuffer) == 3 * PTR);
    assert!(offset_of!(IAudioRenderClientVtbl, ReleaseBuffer) == 4 * PTR);
    assert!(size_of::<IAudioCaptureClientVtbl>() == 6 * PTR);
    assert!(offset_of!(IAudioCaptureClientVtbl, GetBuffer) == 3 * PTR);
    assert!(offset_of!(IAudioCaptureClientVtbl, ReleaseBuffer) == 4 * PTR);
    assert!(offset_of!(IAudioCaptureClientVtbl, GetNextPacketSize) == 5 * PTR);
    assert!(size_of::<IAudioClockVtbl>() == 6 * PTR);
    assert!(offset_of!(IAudioClockVtbl, GetFrequency) == 3 * PTR);
    assert!(offset_of!(IAudioClockVtbl, GetPosition) == 4 * PTR);
    assert!(size_of::<IAudioStreamVolumeVtbl>() == 8 * PTR);
    assert!(offset_of!(IAudioStreamVolumeVtbl, GetChannelCount) == 3 * PTR);
    assert!(offset_of!(IAudioStreamVolumeVtbl, SetAllVolumes) == 6 * PTR);
    assert!(size_of::<IPropertyStoreVtbl>() == 8 * PTR);
    assert!(offset_of!(IPropertyStoreVtbl, GetValue) == 5 * PTR);
};
