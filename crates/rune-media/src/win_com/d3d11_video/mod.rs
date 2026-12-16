//! First-party D3D11 video processor ABI types and COM wrappers used by `video::windows::layer`.
//!
//! `ID3D11VideoContext1` intentionally does **not** implement `FreeThreaded` (`Sync`); callers
//! must serialize access via `SendCom` / `Mutex` alongside the immediate context.

mod vtbl;
use vtbl::*;

use core::ffi::c_void;
use core::ptr;
use rune_gpu::win_com::{DXGI_COLOR_SPACE_TYPE, DXGI_RATIONAL, DxWrapper};
use windows_sys::Win32::Foundation::RECT;
use windows_sys::core::BOOL;

use crate::win_com::{ComResult, HResult};

media_enum!(pub(crate) struct D3D11_VIDEO_FRAME_FORMAT(pub i32););
pub(crate) const D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE: D3D11_VIDEO_FRAME_FORMAT =
    D3D11_VIDEO_FRAME_FORMAT(0);

media_enum!(pub(crate) struct D3D11_VIDEO_USAGE(pub i32););
pub(crate) const D3D11_VIDEO_USAGE_PLAYBACK_NORMAL: D3D11_VIDEO_USAGE = D3D11_VIDEO_USAGE(0);

media_enum!(pub(crate) struct D3D11_VPIV_DIMENSION(pub i32););
pub(crate) const D3D11_VPIV_DIMENSION_TEXTURE2D: D3D11_VPIV_DIMENSION = D3D11_VPIV_DIMENSION(1);

media_enum!(pub(crate) struct D3D11_VPOV_DIMENSION(pub i32););
pub(crate) const D3D11_VPOV_DIMENSION_TEXTURE2D: D3D11_VPOV_DIMENSION = D3D11_VPOV_DIMENSION(1);

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct D3D11_TEX2D_VPIV {
    pub MipSlice: u32,
    pub ArraySlice: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
    pub Texture2D: D3D11_TEX2D_VPIV,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
    pub FourCC: u32,
    pub ViewDimension: D3D11_VPIV_DIMENSION,
    pub Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
}

impl Default for D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
    fn default() -> Self {
        Self {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION(0),
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV::default(),
            },
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct D3D11_TEX2D_VPOV {
    pub MipSlice: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct D3D11_TEX2D_ARRAY_VPOV {
    pub MipSlice: u32,
    pub FirstArraySlice: u32,
    pub ArraySize: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
    pub Texture2D: D3D11_TEX2D_VPOV,
    pub Texture2DArray: D3D11_TEX2D_ARRAY_VPOV,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
    pub ViewDimension: D3D11_VPOV_DIMENSION,
    pub Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
}

impl Default for D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
    fn default() -> Self {
        Self {
            ViewDimension: D3D11_VPOV_DIMENSION(0),
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2DArray: D3D11_TEX2D_ARRAY_VPOV::default(),
            },
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
    pub InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT,
    pub InputFrameRate: DXGI_RATIONAL,
    pub InputWidth: u32,
    pub InputHeight: u32,
    pub OutputFrameRate: DXGI_RATIONAL,
    pub OutputWidth: u32,
    pub OutputHeight: u32,
    pub Usage: D3D11_VIDEO_USAGE,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct D3D11_VIDEO_PROCESSOR_STREAM {
    pub Enable: BOOL,
    pub OutputIndex: u32,
    pub InputFrameOrField: u32,
    pub PastFrames: u32,
    pub FutureFrames: u32,
    pub ppPastSurfaces: *mut *mut c_void,
    pub pInputSurface: *mut c_void,
    pub ppFutureSurfaces: *mut *mut c_void,
    pub ppPastSurfacesRight: *mut *mut c_void,
    pub pInputSurfaceRight: *mut c_void,
    pub ppFutureSurfacesRight: *mut *mut c_void,
}

impl Default for D3D11_VIDEO_PROCESSOR_STREAM {
    fn default() -> Self {
        Self {
            Enable: 0,
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: ptr::null_mut(),
            pInputSurface: ptr::null_mut(),
            ppFutureSurfaces: ptr::null_mut(),
            ppPastSurfacesRight: ptr::null_mut(),
            pInputSurfaceRight: ptr::null_mut(),
            ppFutureSurfacesRight: ptr::null_mut(),
        }
    }
}

media_interface!(pub(crate) struct ID3D11VideoDevice : FreeThreaded, vtbl = ID3D11VideoDeviceVtbl, iid = 0x10ec4d5b_975a_4689_b9e4_d0aac30fe333);
media_interface!(pub(crate) struct ID3D11VideoProcessorInputView, vtbl = ID3D11VideoProcessorInputViewVtbl, iid = 0x11ec5a5f_51dc_4945_ab34_6e8c21300ea5);
media_interface!(pub(crate) struct ID3D11VideoProcessorOutputView, vtbl = ID3D11VideoProcessorOutputViewVtbl, iid = 0xa048285e_25a9_4527_bd93_d68b68c44254);
media_interface!(pub(crate) struct ID3D11VideoProcessor, vtbl = ID3D11VideoProcessorVtbl, iid = 0x1d7b0652_185f_41c6_85ce_0c5be3d4ae6c);
media_interface!(pub(crate) struct ID3D11VideoProcessorEnumerator, vtbl = ID3D11VideoProcessorEnumeratorVtbl, iid = 0x31627037_53ab_4200_9061_05faa9ab45f9);
media_interface!(pub(crate) struct ID3D11VideoContext1, vtbl = ID3D11VideoContext1Vtbl, iid = 0xa7f026da_a5f8_4487_a564_15e34357651e);

impl ID3D11VideoDevice {
    pub(crate) unsafe fn CreateVideoProcessorEnumerator(
        &self,
        desc: &D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    ) -> ComResult<ID3D11VideoProcessorEnumerator> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().CreateVideoProcessorEnumerator)(self.as_raw(), desc, &mut out) }
            .ok()?;
        unsafe { ID3D11VideoProcessorEnumerator::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }

    pub(crate) unsafe fn CreateVideoProcessor(
        &self,
        enumerator: &ID3D11VideoProcessorEnumerator,
        rate_conversion_index: u32,
    ) -> ComResult<ID3D11VideoProcessor> {
        let mut out = ptr::null_mut();
        unsafe {
            (self.vtbl().CreateVideoProcessor)(
                self.as_raw(),
                enumerator.as_raw(),
                rate_conversion_index,
                &mut out,
            )
        }
        .ok()?;
        unsafe { ID3D11VideoProcessor::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }

    pub(crate) unsafe fn CreateVideoProcessorInputView(
        &self,
        resource: &impl DxWrapper,
        enumerator: &ID3D11VideoProcessorEnumerator,
        desc: &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    ) -> ComResult<ID3D11VideoProcessorInputView> {
        let mut out = ptr::null_mut();
        unsafe {
            (self.vtbl().CreateVideoProcessorInputView)(
                self.as_raw(),
                resource.as_raw(),
                enumerator.as_raw(),
                desc,
                &mut out,
            )
        }
        .ok()?;
        unsafe { ID3D11VideoProcessorInputView::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }

    pub(crate) unsafe fn CreateVideoProcessorOutputView(
        &self,
        resource: &impl DxWrapper,
        enumerator: &ID3D11VideoProcessorEnumerator,
        desc: &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    ) -> ComResult<ID3D11VideoProcessorOutputView> {
        let mut out = ptr::null_mut();
        unsafe {
            (self.vtbl().CreateVideoProcessorOutputView)(
                self.as_raw(),
                resource.as_raw(),
                enumerator.as_raw(),
                desc,
                &mut out,
            )
        }
        .ok()?;
        unsafe { ID3D11VideoProcessorOutputView::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }
}

impl ID3D11VideoContext1 {
    pub(crate) unsafe fn VideoProcessorSetStreamFrameFormat(
        &self,
        processor: &ID3D11VideoProcessor,
        stream_index: u32,
        frame_format: D3D11_VIDEO_FRAME_FORMAT,
    ) {
        unsafe {
            (self.vtbl().base.VideoProcessorSetStreamFrameFormat)(
                self.as_raw(),
                processor.as_raw(),
                stream_index,
                frame_format,
            );
        }
    }

    pub(crate) unsafe fn VideoProcessorSetStreamAutoProcessingMode(
        &self,
        processor: &ID3D11VideoProcessor,
        stream_index: u32,
        enable: bool,
    ) {
        unsafe {
            (self.vtbl().base.VideoProcessorSetStreamAutoProcessingMode)(
                self.as_raw(),
                processor.as_raw(),
                stream_index,
                i32::from(enable),
            );
        }
    }

    pub(crate) unsafe fn VideoProcessorSetStreamColorSpace1(
        &self,
        processor: &ID3D11VideoProcessor,
        stream_index: u32,
        color_space: DXGI_COLOR_SPACE_TYPE,
    ) {
        unsafe {
            (self.vtbl().VideoProcessorSetStreamColorSpace1)(
                self.as_raw(),
                processor.as_raw(),
                stream_index,
                color_space,
            );
        }
    }

    pub(crate) unsafe fn VideoProcessorSetOutputColorSpace1(
        &self,
        processor: &ID3D11VideoProcessor,
        color_space: DXGI_COLOR_SPACE_TYPE,
    ) {
        unsafe {
            (self.vtbl().VideoProcessorSetOutputColorSpace1)(
                self.as_raw(),
                processor.as_raw(),
                color_space,
            );
        }
    }

    pub(crate) unsafe fn VideoProcessorSetStreamSourceRect(
        &self,
        processor: &ID3D11VideoProcessor,
        stream_index: u32,
        enable: bool,
        rect: Option<&RECT>,
    ) {
        unsafe {
            (self.vtbl().base.VideoProcessorSetStreamSourceRect)(
                self.as_raw(),
                processor.as_raw(),
                stream_index,
                i32::from(enable),
                rect.map_or(ptr::null(), ptr::from_ref),
            );
        }
    }

    pub(crate) unsafe fn VideoProcessorSetStreamDestRect(
        &self,
        processor: &ID3D11VideoProcessor,
        stream_index: u32,
        enable: bool,
        rect: Option<&RECT>,
    ) {
        unsafe {
            (self.vtbl().base.VideoProcessorSetStreamDestRect)(
                self.as_raw(),
                processor.as_raw(),
                stream_index,
                i32::from(enable),
                rect.map_or(ptr::null(), ptr::from_ref),
            );
        }
    }

    pub(crate) unsafe fn VideoProcessorSetOutputTargetRect(
        &self,
        processor: &ID3D11VideoProcessor,
        enable: bool,
        rect: Option<&RECT>,
    ) {
        unsafe {
            (self.vtbl().base.VideoProcessorSetOutputTargetRect)(
                self.as_raw(),
                processor.as_raw(),
                i32::from(enable),
                rect.map_or(ptr::null(), ptr::from_ref),
            );
        }
    }

    pub(crate) unsafe fn VideoProcessorBlt(
        &self,
        processor: &ID3D11VideoProcessor,
        view: &ID3D11VideoProcessorOutputView,
        output_frame: u32,
        streams: &[D3D11_VIDEO_PROCESSOR_STREAM],
    ) -> ComResult<()> {
        let count = u32::try_from(streams.len()).map_err(|_| HResult::E_INVALIDARG)?;
        unsafe {
            (self.vtbl().base.VideoProcessorBlt)(
                self.as_raw(),
                processor.as_raw(),
                view.as_raw(),
                output_frame,
                count,
                streams.as_ptr(),
            )
        }
        .ok()
    }
}
