//! D3D11 video processor COM vtables with compile-time layout and slot locks.

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use rune_gpu::win_com::{DXGI_COLOR_SPACE_TYPE, ID3D11DeviceChildVtbl, ID3D11ViewVtbl};
use windows_sys::Win32::Foundation::RECT;
use windows_sys::core::BOOL;

use super::{
    D3D11_VIDEO_FRAME_FORMAT, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_STREAM,
};
use crate::win_com::{HResult, IUnknownVtbl};

#[repr(C)]
pub(crate) struct ID3D11VideoProcessorInputViewVtbl {
    pub base: ID3D11ViewVtbl,
    pub _pad_8: usize,
}

#[repr(C)]
pub(crate) struct ID3D11VideoProcessorOutputViewVtbl {
    pub base: ID3D11ViewVtbl,
    pub _pad_8: usize,
}

#[repr(C)]
pub(crate) struct ID3D11VideoProcessorVtbl {
    pub base: ID3D11DeviceChildVtbl,
    pub _pad_7_8: [usize; 2],
}

#[repr(C)]
pub(crate) struct ID3D11VideoProcessorEnumeratorVtbl {
    pub base: ID3D11DeviceChildVtbl,
    pub _pad_7_12: [usize; 6],
}

#[repr(C)]
pub(crate) struct ID3D11VideoDeviceVtbl {
    pub base: IUnknownVtbl,
    pub _pad_3: usize,
    pub CreateVideoProcessor: unsafe extern "system" fn(
        this: *mut c_void,
        enumerator: *mut c_void,
        rate_conversion_index: u32,
        video_processor: *mut *mut c_void,
    ) -> HResult,
    pub _pad_5_7: [usize; 3],
    pub CreateVideoProcessorInputView: unsafe extern "system" fn(
        this: *mut c_void,
        resource: *mut c_void,
        enumerator: *mut c_void,
        desc: *const D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
        input_view: *mut *mut c_void,
    ) -> HResult,
    pub CreateVideoProcessorOutputView: unsafe extern "system" fn(
        this: *mut c_void,
        resource: *mut c_void,
        enumerator: *mut c_void,
        desc: *const D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
        output_view: *mut *mut c_void,
    ) -> HResult,
    pub CreateVideoProcessorEnumerator: unsafe extern "system" fn(
        this: *mut c_void,
        desc: *const D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
        enumerator: *mut *mut c_void,
    ) -> HResult,
    pub _pad_11_19: [usize; 9],
}

#[repr(C)]
pub(crate) struct ID3D11VideoContextVtbl {
    pub base: ID3D11DeviceChildVtbl,
    pub _pad_7_12: [usize; 6],
    pub VideoProcessorSetOutputTargetRect: unsafe extern "system" fn(
        this: *mut c_void,
        processor: *mut c_void,
        enable: BOOL,
        rect: *const RECT,
    ),
    pub _pad_14_26: [usize; 13],
    pub VideoProcessorSetStreamFrameFormat: unsafe extern "system" fn(
        this: *mut c_void,
        processor: *mut c_void,
        stream_index: u32,
        frame_format: D3D11_VIDEO_FRAME_FORMAT,
    ),
    pub _pad_28_29: [usize; 2],
    pub VideoProcessorSetStreamSourceRect: unsafe extern "system" fn(
        this: *mut c_void,
        processor: *mut c_void,
        stream_index: u32,
        enable: BOOL,
        rect: *const RECT,
    ),
    pub VideoProcessorSetStreamDestRect: unsafe extern "system" fn(
        this: *mut c_void,
        processor: *mut c_void,
        stream_index: u32,
        enable: BOOL,
        rect: *const RECT,
    ),
    pub _pad_32_36: [usize; 5],
    pub VideoProcessorSetStreamAutoProcessingMode: unsafe extern "system" fn(
        this: *mut c_void,
        processor: *mut c_void,
        stream_index: u32,
        enable: BOOL,
    ),
    pub _pad_38_52: [usize; 15],
    pub VideoProcessorBlt: unsafe extern "system" fn(
        this: *mut c_void,
        processor: *mut c_void,
        view: *mut c_void,
        output_frame: u32,
        stream_count: u32,
        streams: *const D3D11_VIDEO_PROCESSOR_STREAM,
    ) -> HResult,
    pub _pad_54_64: [usize; 11],
}

#[repr(C)]
pub(crate) struct ID3D11VideoContext1Vtbl {
    pub base: ID3D11VideoContextVtbl,
    pub _pad_65_69: [usize; 5],
    pub VideoProcessorSetOutputColorSpace1: unsafe extern "system" fn(
        this: *mut c_void,
        processor: *mut c_void,
        color_space: DXGI_COLOR_SPACE_TYPE,
    ),
    pub _pad_71_73: [usize; 3],
    pub VideoProcessorSetStreamColorSpace1: unsafe extern "system" fn(
        this: *mut c_void,
        processor: *mut c_void,
        stream_index: u32,
        color_space: DXGI_COLOR_SPACE_TYPE,
    ),
    pub _pad_75_78: [usize; 4],
}

const _: () = {
    const PTR: usize = size_of::<usize>();
    assert!(size_of::<D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC>() == 16);
    assert!(size_of::<D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC>() == 16);
    assert!(size_of::<D3D11_VIDEO_PROCESSOR_CONTENT_DESC>() == 40);
    #[cfg(target_pointer_width = "64")]
    {
        assert!(size_of::<D3D11_VIDEO_PROCESSOR_STREAM>() == 72);
        assert!(offset_of!(D3D11_VIDEO_PROCESSOR_STREAM, ppPastSurfaces) == 24);
        assert!(offset_of!(D3D11_VIDEO_PROCESSOR_STREAM, pInputSurface) == 32);
    }
    assert!(size_of::<ID3D11VideoProcessorInputViewVtbl>() == 9 * PTR);
    assert!(size_of::<ID3D11VideoProcessorOutputViewVtbl>() == 9 * PTR);
    assert!(size_of::<ID3D11VideoProcessorVtbl>() == 9 * PTR);
    assert!(size_of::<ID3D11VideoProcessorEnumeratorVtbl>() == 13 * PTR);
    assert!(size_of::<ID3D11VideoDeviceVtbl>() == 20 * PTR);
    assert!(offset_of!(ID3D11VideoDeviceVtbl, CreateVideoProcessor) == 4 * PTR);
    assert!(offset_of!(ID3D11VideoDeviceVtbl, CreateVideoProcessorInputView) == 8 * PTR);
    assert!(offset_of!(ID3D11VideoDeviceVtbl, CreateVideoProcessorOutputView) == 9 * PTR);
    assert!(offset_of!(ID3D11VideoDeviceVtbl, CreateVideoProcessorEnumerator) == 10 * PTR);
    assert!(size_of::<ID3D11VideoContextVtbl>() == 65 * PTR);
    assert!(offset_of!(ID3D11VideoContextVtbl, VideoProcessorSetOutputTargetRect) == 13 * PTR);
    assert!(offset_of!(ID3D11VideoContextVtbl, VideoProcessorSetStreamFrameFormat) == 27 * PTR);
    assert!(offset_of!(ID3D11VideoContextVtbl, VideoProcessorSetStreamSourceRect) == 30 * PTR);
    assert!(offset_of!(ID3D11VideoContextVtbl, VideoProcessorSetStreamDestRect) == 31 * PTR);
    assert!(
        offset_of!(ID3D11VideoContextVtbl, VideoProcessorSetStreamAutoProcessingMode) == 37 * PTR
    );
    assert!(offset_of!(ID3D11VideoContextVtbl, VideoProcessorBlt) == 53 * PTR);
    assert!(size_of::<ID3D11VideoContext1Vtbl>() == 79 * PTR);
    assert!(offset_of!(ID3D11VideoContext1Vtbl, VideoProcessorSetOutputColorSpace1) == 70 * PTR);
    assert!(offset_of!(ID3D11VideoContext1Vtbl, VideoProcessorSetStreamColorSpace1) == 74 * PTR);
};
