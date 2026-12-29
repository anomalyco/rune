//! First-party Media Foundation COM vtables with compile-time `size_of` and `offset_of!` locks.

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use rune_win32::Win32::System::Com::StructuredStorage::PROPVARIANT;
use rune_win32::core::{BOOL, PCWSTR, PWSTR};

use super::{MF2DBuffer_LockFlags, MFBYTESTREAM_SEEK_ORIGIN, MF_OBJECT_TYPE};
use crate::win_com::{Guid, HResult, IUnknownVtbl};

#[repr(C)]
pub(crate) struct IMFAttributesVtbl {
    pub base: IUnknownVtbl,
    pub _pad_3_6: [usize; 4],
    pub GetUINT32:
        unsafe extern "system" fn(this: *mut c_void, key: *const Guid, value: *mut u32) -> HResult,
    pub GetUINT64:
        unsafe extern "system" fn(this: *mut c_void, key: *const Guid, value: *mut u64) -> HResult,
    pub _pad_9: usize,
    pub GetGUID:
        unsafe extern "system" fn(this: *mut c_void, key: *const Guid, value: *mut Guid) -> HResult,
    pub _pad_11_12: [usize; 2],
    pub GetAllocatedString: unsafe extern "system" fn(
        this: *mut c_void,
        key: *const Guid,
        value: *mut PWSTR,
        length: *mut u32,
    ) -> HResult,
    pub _pad_14: usize,
    pub GetBlob: unsafe extern "system" fn(
        this: *mut c_void,
        key: *const Guid,
        buf: *mut u8,
        buf_size: u32,
        blob_size: *mut u32,
    ) -> HResult,
    pub _pad_16_20: [usize; 5],
    pub SetUINT32:
        unsafe extern "system" fn(this: *mut c_void, key: *const Guid, value: u32) -> HResult,
    pub SetUINT64:
        unsafe extern "system" fn(this: *mut c_void, key: *const Guid, value: u64) -> HResult,
    pub _pad_23: usize,
    pub SetGUID: unsafe extern "system" fn(
        this: *mut c_void,
        key: *const Guid,
        value: *const Guid,
    ) -> HResult,
    pub _pad_25_26: [usize; 2],
    pub SetUnknown: unsafe extern "system" fn(
        this: *mut c_void,
        key: *const Guid,
        unknown: *mut c_void,
    ) -> HResult,
    pub _pad_28_32: [usize; 5],
}

#[repr(C)]
pub(crate) struct IMFActivateVtbl {
    pub base: IMFAttributesVtbl,
    pub ActivateObject: unsafe extern "system" fn(
        this: *mut c_void,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> HResult,
    pub _pad_34_35: [usize; 2],
}

#[repr(C)]
pub(crate) struct IMFMediaEventGeneratorVtbl {
    pub base: IUnknownVtbl,
    pub _pad_3_6: [usize; 4],
}

#[repr(C)]
pub(crate) struct IMFMediaSourceVtbl {
    pub base: IMFMediaEventGeneratorVtbl,
    pub _pad_7_11: [usize; 5],
    pub Shutdown: unsafe extern "system" fn(this: *mut c_void) -> HResult,
}

#[repr(C)]
pub(crate) struct IMFMediaTypeVtbl {
    pub base: IMFAttributesVtbl,
    pub GetMajorType:
        unsafe extern "system" fn(this: *mut c_void, major_type: *mut Guid) -> HResult,
    pub _pad_34_37: [usize; 4],
}

#[repr(C)]
pub(crate) struct IMFSampleVtbl {
    pub base: IMFAttributesVtbl,
    pub _pad_33_35: [usize; 3],
    pub SetSampleTime: unsafe extern "system" fn(this: *mut c_void, sample_time: i64) -> HResult,
    pub _pad_37: usize,
    pub SetSampleDuration:
        unsafe extern "system" fn(this: *mut c_void, sample_duration: i64) -> HResult,
    pub _pad_39: usize,
    pub GetBufferByIndex: unsafe extern "system" fn(
        this: *mut c_void,
        index: u32,
        buffer: *mut *mut c_void,
    ) -> HResult,
    pub ConvertToContiguousBuffer:
        unsafe extern "system" fn(this: *mut c_void, buffer: *mut *mut c_void) -> HResult,
    pub AddBuffer: unsafe extern "system" fn(this: *mut c_void, buffer: *mut c_void) -> HResult,
    pub _pad_43_46: [usize; 4],
}

#[repr(C)]
pub(crate) struct IMFMediaBufferVtbl {
    pub base: IUnknownVtbl,
    pub Lock: unsafe extern "system" fn(
        this: *mut c_void,
        buffer: *mut *mut u8,
        max_length: *mut u32,
        current_length: *mut u32,
    ) -> HResult,
    pub Unlock: unsafe extern "system" fn(this: *mut c_void) -> HResult,
    pub _pad_5: usize,
    pub SetCurrentLength:
        unsafe extern "system" fn(this: *mut c_void, current_length: u32) -> HResult,
    pub _pad_7: usize,
}

#[repr(C)]
pub(crate) struct IMF2DBufferVtbl {
    pub base: IUnknownVtbl,
    pub _pad_3: usize,
    pub Unlock2D: unsafe extern "system" fn(this: *mut c_void) -> HResult,
    pub _pad_5_9: [usize; 5],
}

#[repr(C)]
pub(crate) struct IMF2DBuffer2Vtbl {
    pub base: IMF2DBufferVtbl,
    pub Lock2DSize: unsafe extern "system" fn(
        this: *mut c_void,
        lock_flags: MF2DBuffer_LockFlags,
        scanline0: *mut *mut u8,
        pitch: *mut i32,
        buffer_start: *mut *mut u8,
        buffer_length: *mut u32,
    ) -> HResult,
    pub _pad_11: usize,
}

#[repr(C)]
pub(crate) struct IMFDXGIBufferVtbl {
    pub base: IUnknownVtbl,
    pub GetResource: unsafe extern "system" fn(
        this: *mut c_void,
        riid: *const Guid,
        object: *mut *mut c_void,
    ) -> HResult,
    pub GetSubresourceIndex:
        unsafe extern "system" fn(this: *mut c_void, subresource: *mut u32) -> HResult,
    pub GetUnknown: unsafe extern "system" fn(
        this: *mut c_void,
        guid: *const Guid,
        riid: *const Guid,
        object: *mut *mut c_void,
    ) -> HResult,
    pub _pad_6: usize,
}

#[repr(C)]
pub(crate) struct IMFD3D12SynchronizationObjectCommandsVtbl {
    pub base: IUnknownVtbl,
    pub _pad_3: usize,
    pub EnqueueResourceReadyWait: unsafe extern "system" fn(
        this: *mut c_void,
        consumer_queue: *mut c_void,
    ) -> HResult,
    pub _pad_5: usize,
    pub EnqueueResourceRelease: unsafe extern "system" fn(
        this: *mut c_void,
        consumer_queue: *mut c_void,
    ) -> HResult,
}

#[repr(C)]
pub(crate) struct IMFDXGIDeviceManagerVtbl {
    pub base: IUnknownVtbl,
    pub _pad_3_6: [usize; 4],
    pub ResetDevice: unsafe extern "system" fn(
        this: *mut c_void,
        device: *mut c_void,
        reset_token: u32,
    ) -> HResult,
    pub _pad_8_9: [usize; 2],
}

#[repr(C)]
pub(crate) struct IMFByteStreamVtbl {
    pub base: IUnknownVtbl,
    pub GetCapabilities:
        unsafe extern "system" fn(this: *mut c_void, capabilities: *mut u32) -> HResult,
    pub GetLength: unsafe extern "system" fn(this: *mut c_void, length: *mut u64) -> HResult,
    pub SetLength: unsafe extern "system" fn(this: *mut c_void, length: u64) -> HResult,
    pub GetCurrentPosition:
        unsafe extern "system" fn(this: *mut c_void, position: *mut u64) -> HResult,
    pub SetCurrentPosition:
        unsafe extern "system" fn(this: *mut c_void, position: u64) -> HResult,
    pub IsEndOfStream:
        unsafe extern "system" fn(this: *mut c_void, end_of_stream: *mut BOOL) -> HResult,
    pub Read: unsafe extern "system" fn(
        this: *mut c_void,
        pb: *mut u8,
        cb: u32,
        read: *mut u32,
    ) -> HResult,
    pub BeginRead: unsafe extern "system" fn(
        this: *mut c_void,
        pb: *mut u8,
        cb: u32,
        callback: *mut c_void,
        state: *mut c_void,
    ) -> HResult,
    pub EndRead: unsafe extern "system" fn(
        this: *mut c_void,
        result: *mut c_void,
        read: *mut u32,
    ) -> HResult,
    pub Write: unsafe extern "system" fn(
        this: *mut c_void,
        pb: *const u8,
        cb: u32,
        written: *mut u32,
    ) -> HResult,
    pub BeginWrite: unsafe extern "system" fn(
        this: *mut c_void,
        pb: *const u8,
        cb: u32,
        callback: *mut c_void,
        state: *mut c_void,
    ) -> HResult,
    pub EndWrite: unsafe extern "system" fn(
        this: *mut c_void,
        result: *mut c_void,
        written: *mut u32,
    ) -> HResult,
    pub Seek: unsafe extern "system" fn(
        this: *mut c_void,
        origin: MFBYTESTREAM_SEEK_ORIGIN,
        offset: i64,
        flags: u32,
        current_position: *mut u64,
    ) -> HResult,
    pub Flush: unsafe extern "system" fn(this: *mut c_void) -> HResult,
    pub Close: unsafe extern "system" fn(this: *mut c_void) -> HResult,
}

#[repr(C)]
pub(crate) struct IMFAsyncResultVtbl {
    pub base: IUnknownVtbl,
    pub _pad_3_5: [usize; 3],
    pub GetObject:
        unsafe extern "system" fn(this: *mut c_void, object: *mut *mut c_void) -> HResult,
    pub _pad_7: usize,
}

#[repr(C)]
pub(crate) struct IMFAsyncCallbackVtbl {
    pub base: IUnknownVtbl,
    pub _pad_3_4: [usize; 2],
}

#[repr(C)]
pub(crate) struct IMFSourceReaderVtbl {
    pub base: IUnknownVtbl,
    pub GetStreamSelection: unsafe extern "system" fn(
        this: *mut c_void,
        stream_index: u32,
        selected: *mut BOOL,
    ) -> HResult,
    pub SetStreamSelection:
        unsafe extern "system" fn(this: *mut c_void, stream_index: u32, selected: BOOL) -> HResult,
    pub GetNativeMediaType: unsafe extern "system" fn(
        this: *mut c_void,
        stream_index: u32,
        media_type_index: u32,
        media_type: *mut *mut c_void,
    ) -> HResult,
    pub GetCurrentMediaType: unsafe extern "system" fn(
        this: *mut c_void,
        stream_index: u32,
        media_type: *mut *mut c_void,
    ) -> HResult,
    pub SetCurrentMediaType: unsafe extern "system" fn(
        this: *mut c_void,
        stream_index: u32,
        reserved: *const u32,
        media_type: *mut c_void,
    ) -> HResult,
    pub SetCurrentPosition: unsafe extern "system" fn(
        this: *mut c_void,
        time_format: *const Guid,
        position: *const PROPVARIANT,
    ) -> HResult,
    pub ReadSample: unsafe extern "system" fn(
        this: *mut c_void,
        stream_index: u32,
        control_flags: u32,
        actual_stream_index: *mut u32,
        stream_flags: *mut u32,
        timestamp: *mut i64,
        sample: *mut *mut c_void,
    ) -> HResult,
    pub Flush: unsafe extern "system" fn(this: *mut c_void, stream_index: u32) -> HResult,
    pub _pad_11: usize,
    pub GetPresentationAttribute: unsafe extern "system" fn(
        this: *mut c_void,
        stream_index: u32,
        attribute: *const Guid,
        value: *mut PROPVARIANT,
    ) -> HResult,
}

#[repr(C)]
pub(crate) struct IMFSourceReaderExVtbl {
    pub base: IMFSourceReaderVtbl,
    pub _pad_13_15: [usize; 3],
    pub GetTransformForStream: unsafe extern "system" fn(
        this: *mut c_void,
        stream_index: u32,
        transform_index: u32,
        category: *mut Guid,
        transform: *mut *mut c_void,
    ) -> HResult,
}

#[repr(C)]
pub(crate) struct IMFSourceResolverVtbl {
    pub base: IUnknownVtbl,
    pub CreateObjectFromURL: unsafe extern "system" fn(
        this: *mut c_void,
        url: PCWSTR,
        flags: u32,
        props: *mut c_void,
        object_type: *mut MF_OBJECT_TYPE,
        object: *mut *mut c_void,
    ) -> HResult,
    pub CreateObjectFromByteStream: unsafe extern "system" fn(
        this: *mut c_void,
        byte_stream: *mut c_void,
        url: PCWSTR,
        flags: u32,
        props: *mut c_void,
        object_type: *mut MF_OBJECT_TYPE,
        object: *mut *mut c_void,
    ) -> HResult,
    pub _pad_5_9: [usize; 5],
}

#[repr(C)]
pub(crate) struct IMFSinkWriterVtbl {
    pub base: IUnknownVtbl,
    pub AddStream: unsafe extern "system" fn(
        this: *mut c_void,
        target_media_type: *mut c_void,
        stream_index: *mut u32,
    ) -> HResult,
    pub SetInputMediaType: unsafe extern "system" fn(
        this: *mut c_void,
        stream_index: u32,
        input_media_type: *mut c_void,
        encoding_parameters: *mut c_void,
    ) -> HResult,
    pub BeginWriting: unsafe extern "system" fn(this: *mut c_void) -> HResult,
    pub WriteSample: unsafe extern "system" fn(
        this: *mut c_void,
        stream_index: u32,
        sample: *mut c_void,
    ) -> HResult,
    pub _pad_7_10: [usize; 4],
    pub Finalize: unsafe extern "system" fn(this: *mut c_void) -> HResult,
    pub _pad_12_13: [usize; 2],
}

#[repr(C)]
pub(crate) struct IMFTransformVtbl {
    pub base: IUnknownVtbl,
    pub _pad_3_7: [usize; 5],
    pub GetAttributes:
        unsafe extern "system" fn(this: *mut c_void, attributes: *mut *mut c_void) -> HResult,
    pub _pad_9_25: [usize; 17],
}

const _: () = {
    const PTR: usize = size_of::<usize>();
    assert!(size_of::<IMFAttributesVtbl>() == 33 * PTR);
    assert!(offset_of!(IMFAttributesVtbl, GetUINT32) == 7 * PTR);
    assert!(offset_of!(IMFAttributesVtbl, GetUINT64) == 8 * PTR);
    assert!(offset_of!(IMFAttributesVtbl, GetGUID) == 10 * PTR);
    assert!(offset_of!(IMFAttributesVtbl, GetAllocatedString) == 13 * PTR);
    assert!(offset_of!(IMFAttributesVtbl, GetBlob) == 15 * PTR);
    assert!(size_of::<IMFActivateVtbl>() == 36 * PTR);
    assert!(offset_of!(IMFActivateVtbl, ActivateObject) == 33 * PTR);
    assert!(offset_of!(IMFAttributesVtbl, SetUINT32) == 21 * PTR);
    assert!(offset_of!(IMFAttributesVtbl, SetUINT64) == 22 * PTR);
    assert!(offset_of!(IMFAttributesVtbl, SetGUID) == 24 * PTR);
    assert!(offset_of!(IMFAttributesVtbl, SetUnknown) == 27 * PTR);
    assert!(size_of::<IMFMediaEventGeneratorVtbl>() == 7 * PTR);
    assert!(size_of::<IMFMediaSourceVtbl>() == 13 * PTR);
    assert!(offset_of!(IMFMediaSourceVtbl, Shutdown) == 12 * PTR);
    assert!(size_of::<IMFMediaTypeVtbl>() == 38 * PTR);
    assert!(offset_of!(IMFMediaTypeVtbl, GetMajorType) == 33 * PTR);
    assert!(size_of::<IMFSampleVtbl>() == 47 * PTR);
    assert!(offset_of!(IMFSampleVtbl, SetSampleTime) == 36 * PTR);
    assert!(offset_of!(IMFSampleVtbl, SetSampleDuration) == 38 * PTR);
    assert!(offset_of!(IMFSampleVtbl, GetBufferByIndex) == 40 * PTR);
    assert!(offset_of!(IMFSampleVtbl, ConvertToContiguousBuffer) == 41 * PTR);
    assert!(offset_of!(IMFSampleVtbl, AddBuffer) == 42 * PTR);
    assert!(size_of::<IMFMediaBufferVtbl>() == 8 * PTR);
    assert!(offset_of!(IMFMediaBufferVtbl, Lock) == 3 * PTR);
    assert!(offset_of!(IMFMediaBufferVtbl, Unlock) == 4 * PTR);
    assert!(offset_of!(IMFMediaBufferVtbl, SetCurrentLength) == 6 * PTR);
    assert!(size_of::<IMF2DBufferVtbl>() == 10 * PTR);
    assert!(offset_of!(IMF2DBufferVtbl, Unlock2D) == 4 * PTR);
    assert!(size_of::<IMF2DBuffer2Vtbl>() == 12 * PTR);
    assert!(offset_of!(IMF2DBuffer2Vtbl, Lock2DSize) == 10 * PTR);
    assert!(size_of::<IMFDXGIBufferVtbl>() == 7 * PTR);
    assert!(offset_of!(IMFDXGIBufferVtbl, GetResource) == 3 * PTR);
    assert!(offset_of!(IMFDXGIBufferVtbl, GetSubresourceIndex) == 4 * PTR);
    assert!(offset_of!(IMFDXGIBufferVtbl, GetUnknown) == 5 * PTR);
    assert!(size_of::<IMFD3D12SynchronizationObjectCommandsVtbl>() == 7 * PTR);
    assert!(offset_of!(IMFD3D12SynchronizationObjectCommandsVtbl, EnqueueResourceReadyWait) == 4 * PTR);
    assert!(offset_of!(IMFD3D12SynchronizationObjectCommandsVtbl, EnqueueResourceRelease) == 6 * PTR);
    assert!(size_of::<IMFDXGIDeviceManagerVtbl>() == 10 * PTR);
    assert!(offset_of!(IMFDXGIDeviceManagerVtbl, ResetDevice) == 7 * PTR);
    assert!(size_of::<IMFByteStreamVtbl>() == 18 * PTR);
    assert!(offset_of!(IMFByteStreamVtbl, GetCapabilities) == 3 * PTR);
    assert!(offset_of!(IMFByteStreamVtbl, GetLength) == 4 * PTR);
    assert!(offset_of!(IMFByteStreamVtbl, SetLength) == 5 * PTR);
    assert!(offset_of!(IMFByteStreamVtbl, GetCurrentPosition) == 6 * PTR);
    assert!(offset_of!(IMFByteStreamVtbl, SetCurrentPosition) == 7 * PTR);
    assert!(offset_of!(IMFByteStreamVtbl, IsEndOfStream) == 8 * PTR);
    assert!(offset_of!(IMFByteStreamVtbl, Read) == 9 * PTR);
    assert!(offset_of!(IMFByteStreamVtbl, BeginRead) == 10 * PTR);
    assert!(offset_of!(IMFByteStreamVtbl, EndRead) == 11 * PTR);
    assert!(offset_of!(IMFByteStreamVtbl, Write) == 12 * PTR);
    assert!(offset_of!(IMFByteStreamVtbl, BeginWrite) == 13 * PTR);
    assert!(offset_of!(IMFByteStreamVtbl, EndWrite) == 14 * PTR);
    assert!(offset_of!(IMFByteStreamVtbl, Seek) == 15 * PTR);
    assert!(offset_of!(IMFByteStreamVtbl, Flush) == 16 * PTR);
    assert!(offset_of!(IMFByteStreamVtbl, Close) == 17 * PTR);
    assert!(size_of::<IMFAsyncResultVtbl>() == 8 * PTR);
    assert!(offset_of!(IMFAsyncResultVtbl, GetObject) == 6 * PTR);
    assert!(size_of::<IMFAsyncCallbackVtbl>() == 5 * PTR);
    assert!(size_of::<IMFSourceReaderVtbl>() == 13 * PTR);
    assert!(offset_of!(IMFSourceReaderVtbl, GetStreamSelection) == 3 * PTR);
    assert!(offset_of!(IMFSourceReaderVtbl, SetStreamSelection) == 4 * PTR);
    assert!(offset_of!(IMFSourceReaderVtbl, GetNativeMediaType) == 5 * PTR);
    assert!(offset_of!(IMFSourceReaderVtbl, GetCurrentMediaType) == 6 * PTR);
    assert!(offset_of!(IMFSourceReaderVtbl, SetCurrentMediaType) == 7 * PTR);
    assert!(offset_of!(IMFSourceReaderVtbl, SetCurrentPosition) == 8 * PTR);
    assert!(offset_of!(IMFSourceReaderVtbl, ReadSample) == 9 * PTR);
    assert!(offset_of!(IMFSourceReaderVtbl, GetPresentationAttribute) == 12 * PTR);
    assert!(size_of::<IMFSourceReaderExVtbl>() == 17 * PTR);
    assert!(offset_of!(IMFSourceReaderExVtbl, GetTransformForStream) == 16 * PTR);
    assert!(size_of::<IMFSourceResolverVtbl>() == 10 * PTR);
    assert!(offset_of!(IMFSourceResolverVtbl, CreateObjectFromURL) == 3 * PTR);
    assert!(offset_of!(IMFSourceResolverVtbl, CreateObjectFromByteStream) == 4 * PTR);
    assert!(size_of::<IMFSinkWriterVtbl>() == 14 * PTR);
    assert!(offset_of!(IMFSinkWriterVtbl, AddStream) == 3 * PTR);
    assert!(offset_of!(IMFSinkWriterVtbl, SetInputMediaType) == 4 * PTR);
    assert!(offset_of!(IMFSinkWriterVtbl, BeginWriting) == 5 * PTR);
    assert!(offset_of!(IMFSinkWriterVtbl, WriteSample) == 6 * PTR);
    assert!(offset_of!(IMFSinkWriterVtbl, Finalize) == 11 * PTR);
    assert!(size_of::<IMFTransformVtbl>() == 26 * PTR);
    assert!(offset_of!(IMFTransformVtbl, GetAttributes) == 8 * PTR);
};
