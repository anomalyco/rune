//! DirectComposition COM vtables (7 interfaces) with MSVC C++ reversed overload slots locked at
//! compile time.

#![allow(unsafe_code, non_snake_case, non_camel_case_types, clippy::too_many_arguments)]

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;

use windows_sys::Win32::Foundation::{HANDLE, HWND};
use windows_sys::core::BOOL;

use super::dxgi::DXGI_RATIONAL;
use super::{ComArg, ComResult, ComUnknown, DxWrapper, HResult, IUnknownVtbl};

dx_enum!(pub struct DCOMPOSITION_BORDER_MODE(pub i32););
pub const DCOMPOSITION_BORDER_MODE_SOFT: DCOMPOSITION_BORDER_MODE = DCOMPOSITION_BORDER_MODE(0);

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DCOMPOSITION_FRAME_STATISTICS {
    pub lastFrameTime: i64,
    pub currentCompositionRate: DXGI_RATIONAL,
    pub currentTime: i64,
    pub timeFrequency: i64,
    pub nextEstimatedFrameTime: i64,
}

#[repr(C)]
pub struct IDCompositionDeviceVtbl {
    pub base: IUnknownVtbl,
    pub Commit: unsafe extern "system" fn(this: *mut c_void) -> HResult,
    pub WaitForCommitCompletion: unsafe extern "system" fn(this: *mut c_void) -> HResult,
    pub GetFrameStatistics: unsafe extern "system" fn(
        this: *mut c_void,
        statistics: *mut DCOMPOSITION_FRAME_STATISTICS,
    ) -> HResult,
    pub CreateTargetForHwnd: unsafe extern "system" fn(
        this: *mut c_void,
        hwnd: HWND,
        topmost: BOOL,
        target: *mut *mut c_void,
    ) -> HResult,
    pub CreateVisual:
        unsafe extern "system" fn(this: *mut c_void, visual: *mut *mut c_void) -> HResult,
    pub _pad_8_9: [usize; 2],
    pub CreateSurfaceFromHandle: unsafe extern "system" fn(
        this: *mut c_void,
        handle: HANDLE,
        surface: *mut *mut c_void,
    ) -> HResult,
    pub _pad_11_22: [usize; 12],
    pub CreateEffectGroup:
        unsafe extern "system" fn(this: *mut c_void, effect_group: *mut *mut c_void) -> HResult,
    pub CreateRectangleClip:
        unsafe extern "system" fn(this: *mut c_void, clip: *mut *mut c_void) -> HResult,
    pub _pad_25: usize,
    pub CheckDeviceState: unsafe extern "system" fn(this: *mut c_void, valid: *mut BOOL) -> HResult,
}

#[repr(C)]
pub struct IDCompositionTargetVtbl {
    pub base: IUnknownVtbl,
    pub SetRoot: unsafe extern "system" fn(this: *mut c_void, visual: *mut c_void) -> HResult,
}

/// MSVC C++ reversed overload order: `SetOffsetX(anim)` @ 3, `SetOffsetX2(f32)` @ 4,
/// `SetOffsetY(anim)` @ 5, `SetOffsetY2(f32)` @ 6, `SetClip(clip)` @ 13, `SetClip2(rect)` @ 14.
#[repr(C)]
pub struct IDCompositionVisualVtbl {
    pub base: IUnknownVtbl,
    pub SetOffsetX: unsafe extern "system" fn(this: *mut c_void, anim: *mut c_void) -> HResult,
    pub SetOffsetX2: unsafe extern "system" fn(this: *mut c_void, offset_x: f32) -> HResult,
    pub SetOffsetY: unsafe extern "system" fn(this: *mut c_void, anim: *mut c_void) -> HResult,
    pub SetOffsetY2: unsafe extern "system" fn(this: *mut c_void, offset_y: f32) -> HResult,
    pub _pad_7_9: [usize; 3],
    pub SetEffect: unsafe extern "system" fn(this: *mut c_void, effect: *mut c_void) -> HResult,
    pub _pad_11: usize,
    pub SetBorderMode: unsafe extern "system" fn(
        this: *mut c_void,
        border_mode: DCOMPOSITION_BORDER_MODE,
    ) -> HResult,
    pub SetClip: unsafe extern "system" fn(this: *mut c_void, clip: *mut c_void) -> HResult,
    pub SetClip2: unsafe extern "system" fn(this: *mut c_void, rect: *const [f32; 4]) -> HResult,
    pub SetContent: unsafe extern "system" fn(this: *mut c_void, content: *mut c_void) -> HResult,
    pub AddVisual: unsafe extern "system" fn(
        this: *mut c_void,
        visual: *mut c_void,
        insert_above: BOOL,
        reference_visual: *mut c_void,
    ) -> HResult,
    pub RemoveVisual: unsafe extern "system" fn(this: *mut c_void, visual: *mut c_void) -> HResult,
    pub RemoveAllVisuals: unsafe extern "system" fn(this: *mut c_void) -> HResult,
    pub _pad_19: usize,
}

#[repr(C)]
pub struct IDCompositionEffectVtbl {
    pub base: IUnknownVtbl,
}

/// MSVC C++ reversed overload order: `SetOpacity(anim)` @ 3, `SetOpacity2(f32)` @ 4.
#[repr(C)]
pub struct IDCompositionEffectGroupVtbl {
    pub base: IDCompositionEffectVtbl,
    pub SetOpacity: unsafe extern "system" fn(this: *mut c_void, anim: *mut c_void) -> HResult,
    pub SetOpacity2: unsafe extern "system" fn(this: *mut c_void, opacity: f32) -> HResult,
    pub SetTransform3D:
        unsafe extern "system" fn(this: *mut c_void, transform: *mut c_void) -> HResult,
}

#[repr(C)]
pub struct IDCompositionClipVtbl {
    pub base: IUnknownVtbl,
}

/// MSVC C++ reversed overload order: every `(anim)` setter is at even-indexed slots `3,5,...,25`
/// and every `(f32)` setter (`*2`) is at odd-indexed slots `4,6,...,26`.
#[repr(C)]
pub struct IDCompositionRectangleClipVtbl {
    pub base: IDCompositionClipVtbl,
    pub SetLeft: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub SetLeft2: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
    pub SetTop: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub SetTop2: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
    pub SetRight: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub SetRight2: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
    pub SetBottom: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub SetBottom2: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
    pub SetTopLeftRadiusX: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub SetTopLeftRadiusX2: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
    pub SetTopLeftRadiusY: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub SetTopLeftRadiusY2: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
    pub SetTopRightRadiusX: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub SetTopRightRadiusX2: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
    pub SetTopRightRadiusY: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub SetTopRightRadiusY2: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
    pub SetBottomLeftRadiusX: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub SetBottomLeftRadiusX2: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
    pub SetBottomLeftRadiusY: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub SetBottomLeftRadiusY2: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
    pub SetBottomRightRadiusX: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub SetBottomRightRadiusX2: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
    pub SetBottomRightRadiusY: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub SetBottomRightRadiusY2: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
}

const _: () = {
    const PTR: usize = size_of::<usize>();
    assert!(size_of::<IDCompositionDeviceVtbl>() == 27 * PTR);
    assert!(offset_of!(IDCompositionDeviceVtbl, Commit) == 3 * PTR);
    assert!(offset_of!(IDCompositionDeviceVtbl, CreateTargetForHwnd) == 6 * PTR);
    assert!(offset_of!(IDCompositionDeviceVtbl, CreateSurfaceFromHandle) == 10 * PTR);
    assert!(offset_of!(IDCompositionDeviceVtbl, CreateEffectGroup) == 23 * PTR);
    assert!(offset_of!(IDCompositionDeviceVtbl, CreateRectangleClip) == 24 * PTR);
    assert!(offset_of!(IDCompositionDeviceVtbl, CheckDeviceState) == 26 * PTR);

    assert!(size_of::<IDCompositionTargetVtbl>() == 4 * PTR);
    assert!(offset_of!(IDCompositionTargetVtbl, SetRoot) == 3 * PTR);

    assert!(size_of::<IDCompositionVisualVtbl>() == 20 * PTR);
    assert!(offset_of!(IDCompositionVisualVtbl, SetOffsetX2) == 4 * PTR);
    assert!(offset_of!(IDCompositionVisualVtbl, SetOffsetY2) == 6 * PTR);
    assert!(offset_of!(IDCompositionVisualVtbl, SetEffect) == 10 * PTR);
    assert!(offset_of!(IDCompositionVisualVtbl, SetBorderMode) == 12 * PTR);
    assert!(offset_of!(IDCompositionVisualVtbl, SetClip) == 13 * PTR);
    assert!(offset_of!(IDCompositionVisualVtbl, SetContent) == 15 * PTR);
    assert!(offset_of!(IDCompositionVisualVtbl, AddVisual) == 16 * PTR);
    assert!(offset_of!(IDCompositionVisualVtbl, RemoveVisual) == 17 * PTR);
    assert!(offset_of!(IDCompositionVisualVtbl, RemoveAllVisuals) == 18 * PTR);

    assert!(size_of::<IDCompositionEffectVtbl>() == 3 * PTR);
    assert!(size_of::<IDCompositionEffectGroupVtbl>() == 6 * PTR);
    assert!(offset_of!(IDCompositionEffectGroupVtbl, SetOpacity2) == 4 * PTR);

    assert!(size_of::<IDCompositionClipVtbl>() == 3 * PTR);
    assert!(size_of::<IDCompositionRectangleClipVtbl>() == 27 * PTR);
    assert!(offset_of!(IDCompositionRectangleClipVtbl, SetLeft2) == 4 * PTR);
    assert!(offset_of!(IDCompositionRectangleClipVtbl, SetTop2) == 6 * PTR);
    assert!(offset_of!(IDCompositionRectangleClipVtbl, SetRight2) == 8 * PTR);
    assert!(offset_of!(IDCompositionRectangleClipVtbl, SetBottom2) == 10 * PTR);
    assert!(offset_of!(IDCompositionRectangleClipVtbl, SetTopLeftRadiusX2) == 12 * PTR);
    assert!(offset_of!(IDCompositionRectangleClipVtbl, SetBottomRightRadiusY2) == 26 * PTR);
};

dx_interface!(pub struct IDCompositionDevice, vtbl = IDCompositionDeviceVtbl, iid = 0xc37ea93a_e7aa_450d_b16f_9746cb0407f3);
dx_interface!(pub struct IDCompositionTarget, vtbl = IDCompositionTargetVtbl, iid = 0xeacdd04c_117e_4e17_88f4_d1b12b0e3d89);
dx_interface!(pub struct IDCompositionVisual, vtbl = IDCompositionVisualVtbl, iid = 0x4d93059d_097b_4651_9a60_f0f25116e2f3);
dx_interface!(pub struct IDCompositionEffect, vtbl = IDCompositionEffectVtbl, iid = 0xec81b08f_bfcb_4e8d_b193_a915587999e8);
dx_interface!(pub struct IDCompositionEffectGroup, vtbl = IDCompositionEffectGroupVtbl, iid = 0xa7929a74_e6b2_4bd6_8b95_4040119ca34d);
dx_interface!(pub struct IDCompositionClip, vtbl = IDCompositionClipVtbl, iid = 0x64ac3703_9d3f_45ec_a109_7cac0e7a13a7);
dx_interface!(pub struct IDCompositionRectangleClip, vtbl = IDCompositionRectangleClipVtbl, iid = 0x9842ad7d_d9cf_4908_aed7_48b51da5e7c2);

impl IDCompositionDevice {
    pub unsafe fn Commit(&self) -> ComResult<()> {
        unsafe { (self.vtbl().Commit)(self.as_raw()) }.ok()
    }
    pub unsafe fn WaitForCommitCompletion(&self) -> ComResult<()> {
        unsafe { (self.vtbl().WaitForCommitCompletion)(self.as_raw()) }.ok()
    }
    pub unsafe fn CreateTargetForHwnd(&self, hwnd: HWND, topmost: bool) -> ComResult<IDCompositionTarget> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().CreateTargetForHwnd)(self.as_raw(), hwnd, i32::from(topmost), &mut out) }.ok()?;
        unsafe { IDCompositionTarget::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }
    pub unsafe fn CreateVisual(&self) -> ComResult<IDCompositionVisual> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().CreateVisual)(self.as_raw(), &mut out) }.ok()?;
        unsafe { IDCompositionVisual::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }
    pub unsafe fn CreateSurfaceFromHandle(&self, handle: HANDLE) -> ComResult<ComUnknown> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().CreateSurfaceFromHandle)(self.as_raw(), handle, &mut out) }.ok()?;
        unsafe { ComUnknown::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }
    pub unsafe fn CreateEffectGroup(&self) -> ComResult<IDCompositionEffectGroup> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().CreateEffectGroup)(self.as_raw(), &mut out) }.ok()?;
        unsafe { IDCompositionEffectGroup::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }
    pub unsafe fn CreateRectangleClip(&self) -> ComResult<IDCompositionRectangleClip> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().CreateRectangleClip)(self.as_raw(), &mut out) }.ok()?;
        unsafe { IDCompositionRectangleClip::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }
    pub unsafe fn CheckDeviceState(&self) -> ComResult<bool> {
        let mut valid: BOOL = 0;
        unsafe { (self.vtbl().CheckDeviceState)(self.as_raw(), &mut valid) }.ok()?;
        Ok(valid != 0)
    }
}

impl IDCompositionTarget {
    pub unsafe fn SetRoot(&self, visual: Option<&IDCompositionVisual>) -> ComResult<()> {
        unsafe { (self.vtbl().SetRoot)(self.as_raw(), visual.as_com_ptr()) }.ok()
    }
}

impl IDCompositionVisual {
    pub unsafe fn SetOffsetX2(&self, x: f32) -> ComResult<()> {
        unsafe { (self.vtbl().SetOffsetX2)(self.as_raw(), x) }.ok()
    }
    pub unsafe fn SetOffsetY2(&self, y: f32) -> ComResult<()> {
        unsafe { (self.vtbl().SetOffsetY2)(self.as_raw(), y) }.ok()
    }
    pub unsafe fn SetEffect(&self, effect: impl ComArg) -> ComResult<()> {
        unsafe { (self.vtbl().SetEffect)(self.as_raw(), effect.as_com_ptr()) }.ok()
    }
    pub unsafe fn SetBorderMode(&self, mode: DCOMPOSITION_BORDER_MODE) -> ComResult<()> {
        unsafe { (self.vtbl().SetBorderMode)(self.as_raw(), mode) }.ok()
    }
    pub unsafe fn SetClip(&self, clip: impl ComArg) -> ComResult<()> {
        unsafe { (self.vtbl().SetClip)(self.as_raw(), clip.as_com_ptr()) }.ok()
    }
    pub unsafe fn SetContent(&self, content: impl ComArg) -> ComResult<()> {
        unsafe { (self.vtbl().SetContent)(self.as_raw(), content.as_com_ptr()) }.ok()
    }
    pub unsafe fn AddVisual(
        &self,
        visual: &IDCompositionVisual,
        insert_above: bool,
        reference: Option<&IDCompositionVisual>,
    ) -> ComResult<()> {
        unsafe {
            (self.vtbl().AddVisual)(
                self.as_raw(),
                visual.as_raw(),
                i32::from(insert_above),
                reference.as_com_ptr(),
            )
        }
        .ok()
    }
    pub unsafe fn RemoveVisual(&self, visual: &IDCompositionVisual) -> ComResult<()> {
        unsafe { (self.vtbl().RemoveVisual)(self.as_raw(), visual.as_raw()) }.ok()
    }
    pub unsafe fn RemoveAllVisuals(&self) -> ComResult<()> {
        unsafe { (self.vtbl().RemoveAllVisuals)(self.as_raw()) }.ok()
    }
}

impl IDCompositionEffectGroup {
    pub unsafe fn SetOpacity2(&self, opacity: f32) -> ComResult<()> {
        unsafe { (self.vtbl().SetOpacity2)(self.as_raw(), opacity) }.ok()
    }
}

impl IDCompositionRectangleClip {
    pub unsafe fn SetLeft2(&self, v: f32) -> ComResult<()> { unsafe { (self.vtbl().SetLeft2)(self.as_raw(), v) }.ok() }
    pub unsafe fn SetTop2(&self, v: f32) -> ComResult<()> { unsafe { (self.vtbl().SetTop2)(self.as_raw(), v) }.ok() }
    pub unsafe fn SetRight2(&self, v: f32) -> ComResult<()> { unsafe { (self.vtbl().SetRight2)(self.as_raw(), v) }.ok() }
    pub unsafe fn SetBottom2(&self, v: f32) -> ComResult<()> { unsafe { (self.vtbl().SetBottom2)(self.as_raw(), v) }.ok() }
    pub unsafe fn SetTopLeftRadiusX2(&self, v: f32) -> ComResult<()> { unsafe { (self.vtbl().SetTopLeftRadiusX2)(self.as_raw(), v) }.ok() }
    pub unsafe fn SetTopLeftRadiusY2(&self, v: f32) -> ComResult<()> { unsafe { (self.vtbl().SetTopLeftRadiusY2)(self.as_raw(), v) }.ok() }
    pub unsafe fn SetTopRightRadiusX2(&self, v: f32) -> ComResult<()> { unsafe { (self.vtbl().SetTopRightRadiusX2)(self.as_raw(), v) }.ok() }
    pub unsafe fn SetTopRightRadiusY2(&self, v: f32) -> ComResult<()> { unsafe { (self.vtbl().SetTopRightRadiusY2)(self.as_raw(), v) }.ok() }
    pub unsafe fn SetBottomLeftRadiusX2(&self, v: f32) -> ComResult<()> { unsafe { (self.vtbl().SetBottomLeftRadiusX2)(self.as_raw(), v) }.ok() }
    pub unsafe fn SetBottomLeftRadiusY2(&self, v: f32) -> ComResult<()> { unsafe { (self.vtbl().SetBottomLeftRadiusY2)(self.as_raw(), v) }.ok() }
    pub unsafe fn SetBottomRightRadiusX2(&self, v: f32) -> ComResult<()> { unsafe { (self.vtbl().SetBottomRightRadiusX2)(self.as_raw(), v) }.ok() }
    pub unsafe fn SetBottomRightRadiusY2(&self, v: f32) -> ComResult<()> { unsafe { (self.vtbl().SetBottomRightRadiusY2)(self.as_raw(), v) }.ok() }
}
