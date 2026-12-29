//! First-party Media Foundation COM wrappers.

mod guids;
mod types;
mod vtbl;

pub(crate) use guids::*;
pub(crate) use types::*;
pub(crate) use vtbl::IMFByteStreamVtbl;

use core::ffi::c_void;
use core::ptr;
use vtbl::*;
use rune_win32::core::{PCWSTR, PWSTR};

use crate::win_com::{
    ComArg, ComInterface, ComResult, ComUnknown, DxWrapper, Guid, HResult, PropVariant,
    pwstr_to_string_and_free,
};

media_interface!(pub(crate) struct IMFAttributes, vtbl = IMFAttributesVtbl, iid = 0x2cd2d921_c447_44a7_a13c_4adabfc247e3);
media_interface!(pub(crate) struct IMFActivate, vtbl = IMFActivateVtbl, iid = 0x7fee9e9a_4a89_47a6_899c_b6a53a70fb67);
media_interface!(pub(crate) struct IMFMediaSource, vtbl = IMFMediaSourceVtbl, iid = 0x279a808d_aec7_40c8_9c6b_a6b492c78a66);
media_interface!(pub(crate) struct IMFMediaType, vtbl = IMFMediaTypeVtbl, iid = 0x44ae0fa8_ea31_4109_8d2e_4cae4997c555);
media_interface!(pub(crate) struct IMFSample, vtbl = IMFSampleVtbl, iid = 0xc40a00f2_b93a_4d80_ae8c_5a1c634f58e4);
media_interface!(pub(crate) struct IMFMediaBuffer, vtbl = IMFMediaBufferVtbl, iid = 0x045fa593_8799_42b8_bc8d_8968c6453507);
media_interface!(pub(crate) struct IMF2DBuffer2, vtbl = IMF2DBuffer2Vtbl, iid = 0x33ae5ea6_4316_436f_8ddd_d73d22f829ec);
media_interface!(pub(crate) struct IMFDXGIBuffer, vtbl = IMFDXGIBufferVtbl, iid = 0xe7174cfa_1c9e_48b1_8866_626226bfc258);
media_interface!(pub(crate) struct IMFD3D12SynchronizationObjectCommands, vtbl = IMFD3D12SynchronizationObjectCommandsVtbl, iid = 0x09d0f835_92ff_4e53_8efa_40faa551f233);
media_interface!(pub(crate) struct IMFDXGIDeviceManager, vtbl = IMFDXGIDeviceManagerVtbl, iid = 0xeb533d5d_2db6_40f8_97a9_494692014f07);
media_interface!(pub(crate) struct IMFByteStream, vtbl = IMFByteStreamVtbl, iid = 0xad4c1b00_4bf7_422f_9175_756693d9130d);
media_interface!(pub(crate) struct IMFAsyncResult, vtbl = IMFAsyncResultVtbl, iid = 0xac6b7889_0740_4d51_8619_905994a55cc6);
media_interface!(pub(crate) struct IMFAsyncCallback, vtbl = IMFAsyncCallbackVtbl, iid = 0xa27003cf_2354_4f2a_8d6a_ab7cff15437e);
media_interface!(pub(crate) struct IMFSourceReader, vtbl = IMFSourceReaderVtbl, iid = 0x70ae66f2_c809_4e4f_8915_bdcb406b7993);
media_interface!(pub(crate) struct IMFSourceReaderEx, vtbl = IMFSourceReaderExVtbl, iid = 0x7b981cf0_560e_4116_9875_b099895f23d7);
media_interface!(pub(crate) struct IMFSourceResolver, vtbl = IMFSourceResolverVtbl, iid = 0xfbe5a32d_a497_4b61_bb85_97b1a848a6e3);
media_interface!(pub(crate) struct IMFSinkWriter, vtbl = IMFSinkWriterVtbl, iid = 0x3137f1cd_fe5e_4805_a5d8_fb477448cb3d);
media_interface!(pub(crate) struct IMFTransform, vtbl = IMFTransformVtbl, iid = 0xbf94c121_5b05_4e6f_8000_ba598961414d);

impl IMFAttributes {
    pub(crate) unsafe fn GetUINT32(&self, key: &Guid) -> ComResult<u32> {
        let mut out = 0;
        unsafe { (self.vtbl().GetUINT32)(self.as_raw(), key, &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn SetUINT32(&self, key: &Guid, value: u32) -> ComResult<()> {
        unsafe { (self.vtbl().SetUINT32)(self.as_raw(), key, value) }.ok()
    }

    pub(crate) unsafe fn SetGUID(&self, key: &Guid, value: &Guid) -> ComResult<()> {
        unsafe { (self.vtbl().SetGUID)(self.as_raw(), key, value) }.ok()
    }

    pub(crate) unsafe fn GetAllocatedString(&self, key: &Guid) -> ComResult<String> {
        let mut raw: PWSTR = ptr::null_mut();
        let mut len: u32 = 0;
        // SAFETY: `self` is a live `IMFAttributes`; `raw` and `len` are valid out-pointers.
        unsafe { (self.vtbl().GetAllocatedString)(self.as_raw(), key, &mut raw, &mut len) }.ok()?;
        // SAFETY: On success `GetAllocatedString` transfers a COM-allocated NUL-terminated UTF-16 string.
        Ok(unsafe { pwstr_to_string_and_free(raw) })
    }

    pub(crate) unsafe fn SetUnknown(&self, key: &Guid, unknown: &impl DxWrapper) -> ComResult<()> {
        unsafe { (self.vtbl().SetUnknown)(self.as_raw(), key, unknown.as_raw()) }.ok()
    }
}

impl IMFActivate {
    pub(crate) unsafe fn ActivateObject<T: DxWrapper>(&self) -> ComResult<T> {
        let mut raw = ptr::null_mut();
        // SAFETY: `self` is a live `IMFActivate`; `T::IID` identifies the requested interface.
        unsafe { (self.vtbl().ActivateObject)(self.as_raw(), &<T as ComInterface>::IID, &mut raw) }
            .ok()?;
        // SAFETY: On success `ActivateObject` transfers one owned `T` COM pointer into `raw`.
        unsafe { T::from_raw_opt(raw) }.ok_or(HResult::E_POINTER)
    }

    pub(crate) unsafe fn GetAllocatedString(&self, key: &Guid) -> ComResult<String> {
        let mut raw: PWSTR = ptr::null_mut();
        let mut len: u32 = 0;
        // SAFETY: `self` is a live `IMFActivate` inheriting `IMFAttributes` at offset 0.
        unsafe { (self.vtbl().base.GetAllocatedString)(self.as_raw(), key, &mut raw, &mut len) }
            .ok()?;
        // SAFETY: On success `GetAllocatedString` transfers a COM-allocated NUL-terminated UTF-16 string.
        Ok(unsafe { pwstr_to_string_and_free(raw) })
    }
}

impl IMFMediaSource {
    pub(crate) unsafe fn Shutdown(&self) -> ComResult<()> {
        unsafe { (self.vtbl().Shutdown)(self.as_raw()) }.ok()
    }
}

impl IMFMediaType {
    pub(crate) unsafe fn GetMajorType(&self) -> ComResult<Guid> {
        let mut out = Guid::default();
        unsafe { (self.vtbl().GetMajorType)(self.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn GetUINT32(&self, key: &Guid) -> ComResult<u32> {
        let mut out = 0;
        unsafe { (self.vtbl().base.GetUINT32)(self.as_raw(), key, &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn GetUINT64(&self, key: &Guid) -> ComResult<u64> {
        let mut out = 0;
        unsafe { (self.vtbl().base.GetUINT64)(self.as_raw(), key, &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn GetGUID(&self, key: &Guid) -> ComResult<Guid> {
        let mut out = Guid::default();
        // SAFETY: `self` is a live `IMFMediaType` inheriting `IMFAttributes` at offset 0;
        // `key` and `out` are valid pointers for the duration of the call.
        unsafe { (self.vtbl().base.GetGUID)(self.as_raw(), key, &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn GetBlob(
        &self,
        key: &Guid,
        buf: &mut [u8],
        blob_size: Option<&mut u32>,
    ) -> ComResult<()> {
        let len = u32::try_from(buf.len()).map_err(|_| HResult::E_INVALIDARG)?;
        let out_ptr = blob_size.map_or(ptr::null_mut(), ptr::from_mut);
        unsafe { (self.vtbl().base.GetBlob)(self.as_raw(), key, buf.as_mut_ptr(), len, out_ptr) }
            .ok()
    }

    pub(crate) unsafe fn SetUINT32(&self, key: &Guid, value: u32) -> ComResult<()> {
        unsafe { (self.vtbl().base.SetUINT32)(self.as_raw(), key, value) }.ok()
    }

    pub(crate) unsafe fn SetUINT64(&self, key: &Guid, value: u64) -> ComResult<()> {
        // SAFETY: `self` is a live `IMFMediaType` inheriting `IMFAttributes` at offset 0;
        // `key` is a valid pointer for the duration of the call.
        unsafe { (self.vtbl().base.SetUINT64)(self.as_raw(), key, value) }.ok()
    }

    pub(crate) unsafe fn SetGUID(&self, key: &Guid, value: &Guid) -> ComResult<()> {
        unsafe { (self.vtbl().base.SetGUID)(self.as_raw(), key, value) }.ok()
    }
}

impl IMFSample {
    pub(crate) unsafe fn SetSampleTime(&self, t: i64) -> ComResult<()> { unsafe { (self.vtbl().SetSampleTime)(self.as_raw(), t) }.ok() }

    pub(crate) unsafe fn SetSampleDuration(&self, d: i64) -> ComResult<()> { unsafe { (self.vtbl().SetSampleDuration)(self.as_raw(), d) }.ok() }

    pub(crate) unsafe fn GetBufferByIndex(&self, index: u32) -> ComResult<IMFMediaBuffer> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().GetBufferByIndex)(self.as_raw(), index, &mut out) }.ok()?;
        unsafe { IMFMediaBuffer::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }

    pub(crate) unsafe fn ConvertToContiguousBuffer(&self) -> ComResult<IMFMediaBuffer> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().ConvertToContiguousBuffer)(self.as_raw(), &mut out) }.ok()?;
        unsafe { IMFMediaBuffer::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }

    pub(crate) unsafe fn AddBuffer(&self, buffer: &IMFMediaBuffer) -> ComResult<()> {
        unsafe { (self.vtbl().AddBuffer)(self.as_raw(), buffer.as_raw()) }.ok()
    }
}

impl IMFMediaBuffer {
    pub(crate) unsafe fn Lock(
        &self,
        buffer: &mut *mut u8,
        max_length: Option<&mut u32>,
        current_length: Option<&mut u32>,
    ) -> ComResult<()> {
        let max_ptr = max_length.map_or(ptr::null_mut(), ptr::from_mut);
        let cur_ptr = current_length.map_or(ptr::null_mut(), ptr::from_mut);
        unsafe { (self.vtbl().Lock)(self.as_raw(), buffer, max_ptr, cur_ptr) }.ok()
    }

    pub(crate) unsafe fn Unlock(&self) -> ComResult<()> { unsafe { (self.vtbl().Unlock)(self.as_raw()) }.ok() }

    pub(crate) unsafe fn SetCurrentLength(&self, current_length: u32) -> ComResult<()> {
        unsafe { (self.vtbl().SetCurrentLength)(self.as_raw(), current_length) }.ok()
    }
}

impl IMF2DBuffer2 {
    pub(crate) unsafe fn Unlock2D(&self) -> ComResult<()> {
        unsafe { (self.vtbl().base.Unlock2D)(self.as_raw()) }.ok()
    }

    pub(crate) unsafe fn Lock2DSize(
        &self,
        lock_flags: MF2DBuffer_LockFlags,
        scanline0: &mut *mut u8,
        pitch: &mut i32,
        buffer_start: &mut *mut u8,
        buffer_length: &mut u32,
    ) -> ComResult<()> {
        unsafe {
            (self.vtbl().Lock2DSize)(
                self.as_raw(),
                lock_flags,
                scanline0,
                pitch,
                buffer_start,
                buffer_length,
            )
        }
        .ok()
    }
}

impl IMFDXGIBuffer {
    pub(crate) unsafe fn GetResource(&self, riid: &Guid, object: &mut *mut c_void) -> ComResult<()> {
        unsafe { (self.vtbl().GetResource)(self.as_raw(), riid, object) }.ok()
    }

    pub(crate) unsafe fn GetSubresourceIndex(&self) -> ComResult<u32> {
        let mut out = 0;
        unsafe { (self.vtbl().GetSubresourceIndex)(self.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn GetUnknown(
        &self,
        guid: &Guid,
        riid: &Guid,
        object: &mut *mut c_void,
    ) -> ComResult<()> {
        unsafe { (self.vtbl().GetUnknown)(self.as_raw(), guid, riid, object) }.ok()
    }
}

impl IMFD3D12SynchronizationObjectCommands {
    pub(crate) unsafe fn EnqueueResourceReadyWait(
        &self,
        consumer_queue: &impl DxWrapper,
    ) -> ComResult<()> {
        unsafe { (self.vtbl().EnqueueResourceReadyWait)(self.as_raw(), consumer_queue.as_raw()) }
            .ok()
    }

    pub(crate) unsafe fn EnqueueResourceRelease(
        &self,
        consumer_queue: &impl DxWrapper,
    ) -> ComResult<()> {
        unsafe { (self.vtbl().EnqueueResourceRelease)(self.as_raw(), consumer_queue.as_raw()) }
            .ok()
    }
}

impl IMFDXGIDeviceManager {
    pub(crate) unsafe fn ResetDevice(
        &self,
        device: &impl DxWrapper,
        reset_token: u32,
    ) -> ComResult<()> {
        unsafe { (self.vtbl().ResetDevice)(self.as_raw(), device.as_raw(), reset_token) }.ok()
    }
}

impl IMFAsyncResult {
    pub(crate) unsafe fn GetObject(&self) -> ComResult<ComUnknown> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().GetObject)(self.as_raw(), &mut out) }.ok()?;
        unsafe { ComUnknown::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }
}

impl IMFSourceReader {
    #[cfg(test)]
    pub(crate) unsafe fn GetStreamSelection(&self, stream_index: u32) -> ComResult<bool> {
        let mut selected = 0;
        unsafe { (self.vtbl().GetStreamSelection)(self.as_raw(), stream_index, &mut selected) }
            .ok()?;
        Ok(selected != 0)
    }

    pub(crate) unsafe fn Flush(&self, stream_index: u32) -> ComResult<()> {
        unsafe { (self.vtbl().Flush)(self.as_raw(), stream_index) }.ok()
    }

    pub(crate) unsafe fn SetStreamSelection(
        &self,
        stream_index: u32,
        selected: bool,
    ) -> ComResult<()> {
        unsafe {
            (self.vtbl().SetStreamSelection)(self.as_raw(), stream_index, i32::from(selected))
        }
        .ok()
    }

    pub(crate) unsafe fn GetNativeMediaType(
        &self,
        stream_index: u32,
        media_type_index: u32,
    ) -> ComResult<IMFMediaType> {
        let mut out = ptr::null_mut();
        unsafe {
            (self.vtbl().GetNativeMediaType)(
                self.as_raw(),
                stream_index,
                media_type_index,
                &mut out,
            )
        }
        .ok()?;
        unsafe { IMFMediaType::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }

    pub(crate) unsafe fn GetCurrentMediaType(&self, stream_index: u32) -> ComResult<IMFMediaType> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().GetCurrentMediaType)(self.as_raw(), stream_index, &mut out) }.ok()?;
        unsafe { IMFMediaType::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }

    pub(crate) unsafe fn SetCurrentMediaType(
        &self,
        stream_index: u32,
        reserved: Option<&u32>,
        media_type: &IMFMediaType,
    ) -> ComResult<()> {
        let res_ptr = reserved.map_or(ptr::null(), ptr::from_ref);
        unsafe {
            (self.vtbl().SetCurrentMediaType)(
                self.as_raw(),
                stream_index,
                res_ptr,
                media_type.as_raw(),
            )
        }
        .ok()
    }

    pub(crate) unsafe fn SetCurrentPosition(
        &self,
        time_format: &Guid,
        position: &PropVariant,
    ) -> ComResult<()> {
        unsafe {
            (self.vtbl().SetCurrentPosition)(self.as_raw(), time_format, position.as_raw_ptr())
        }
        .ok()
    }

    pub(crate) unsafe fn ReadSample(
        &self,
        stream_index: u32,
        control_flags: u32,
        actual_stream: Option<&mut u32>,
        stream_flags: Option<&mut u32>,
        timestamp: Option<&mut i64>,
        sample: Option<&mut Option<IMFSample>>,
    ) -> ComResult<()> {
        let actual_ptr = actual_stream.map_or(ptr::null_mut(), ptr::from_mut);
        let flags_ptr = stream_flags.map_or(ptr::null_mut(), ptr::from_mut);
        let ts_ptr = timestamp.map_or(ptr::null_mut(), ptr::from_mut);
        let mut raw_sample = ptr::null_mut();
        let sample_ptr = if sample.is_some() { &mut raw_sample } else { ptr::null_mut() };
        unsafe {
            (self.vtbl().ReadSample)(
                self.as_raw(),
                stream_index,
                control_flags,
                actual_ptr,
                flags_ptr,
                ts_ptr,
                sample_ptr,
            )
        }
        .ok()?;
        if let Some(slot) = sample {
            *slot = unsafe { IMFSample::from_raw_opt(raw_sample) };
        }
        Ok(())
    }

    pub(crate) unsafe fn GetPresentationAttribute(
        &self,
        stream_index: u32,
        attribute: &Guid,
    ) -> ComResult<PropVariant> {
        let mut pv = PropVariant::empty();
        unsafe {
            (self.vtbl().GetPresentationAttribute)(
                self.as_raw(),
                stream_index,
                attribute,
                pv.out_ptr(),
            )
        }
        .ok()?;
        Ok(pv)
    }
}

impl IMFSourceReaderEx {
    pub(crate) unsafe fn GetTransformForStream(
        &self,
        stream_index: u32,
        transform_index: u32,
        category: Option<&mut Guid>,
        transform: &mut Option<IMFTransform>,
    ) -> ComResult<()> {
        let cat_ptr = category.map_or(ptr::null_mut(), ptr::from_mut);
        let mut raw = ptr::null_mut();
        unsafe {
            (self.vtbl().GetTransformForStream)(
                self.as_raw(),
                stream_index,
                transform_index,
                cat_ptr,
                &mut raw,
            )
        }
        .ok()?;
        *transform = unsafe { IMFTransform::from_raw_opt(raw) };
        Ok(())
    }
}

impl IMFSourceResolver {
    pub(crate) unsafe fn CreateObjectFromURL(
        &self,
        url: PCWSTR,
        flags: u32,
        props: Option<&crate::win_com::wasapi::IPropertyStore>,
        object_type: &mut MF_OBJECT_TYPE,
        object: &mut Option<ComUnknown>,
    ) -> ComResult<()> {
        let mut raw = ptr::null_mut();
        unsafe {
            (self.vtbl().CreateObjectFromURL)(
                self.as_raw(),
                url,
                flags,
                props.as_com_ptr(),
                object_type,
                &mut raw,
            )
        }
        .ok()?;
        *object = unsafe { ComUnknown::from_raw_opt(raw) };
        Ok(())
    }

    pub(crate) unsafe fn CreateObjectFromByteStream(
        &self,
        byte_stream: &IMFByteStream,
        url: PCWSTR,
        flags: u32,
        props: Option<&crate::win_com::wasapi::IPropertyStore>,
        object_type: &mut MF_OBJECT_TYPE,
        object: &mut Option<ComUnknown>,
    ) -> ComResult<()> {
        let mut raw = ptr::null_mut();
        unsafe {
            (self.vtbl().CreateObjectFromByteStream)(
                self.as_raw(),
                byte_stream.as_raw(),
                url,
                flags,
                props.as_com_ptr(),
                object_type,
                &mut raw,
            )
        }
        .ok()?;
        *object = unsafe { ComUnknown::from_raw_opt(raw) };
        Ok(())
    }
}

impl IMFSinkWriter {
    pub(crate) unsafe fn AddStream(&self, target_media_type: &IMFMediaType) -> ComResult<u32> {
        let mut out = 0;
        unsafe { (self.vtbl().AddStream)(self.as_raw(), target_media_type.as_raw(), &mut out) }
            .ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn SetInputMediaType(
        &self,
        stream_index: u32,
        input_media_type: &IMFMediaType,
        encoding_parameters: Option<&IMFAttributes>,
    ) -> ComResult<()> {
        unsafe {
            (self.vtbl().SetInputMediaType)(
                self.as_raw(),
                stream_index,
                input_media_type.as_raw(),
                encoding_parameters.as_com_ptr(),
            )
        }
        .ok()
    }

    pub(crate) unsafe fn BeginWriting(&self) -> ComResult<()> { unsafe { (self.vtbl().BeginWriting)(self.as_raw()) }.ok() }

    pub(crate) unsafe fn WriteSample(
        &self,
        stream_index: u32,
        sample: &IMFSample,
    ) -> ComResult<()> {
        unsafe { (self.vtbl().WriteSample)(self.as_raw(), stream_index, sample.as_raw()) }.ok()
    }

    pub(crate) unsafe fn Finalize(&self) -> ComResult<()> { unsafe { (self.vtbl().Finalize)(self.as_raw()) }.ok() }
}

impl IMFTransform {
    pub(crate) unsafe fn GetAttributes(&self) -> ComResult<IMFAttributes> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().GetAttributes)(self.as_raw(), &mut out) }.ok()?;
        unsafe { IMFAttributes::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }
}
