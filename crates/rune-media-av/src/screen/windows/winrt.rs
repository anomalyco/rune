//! Minimal first-party COM/WinRT bindings for `Windows.Graphics.Capture` and Direct3D 11 WinRT
//! interop, built directly over `rune_core::com` and `crate::win_com`.
//!
//! All IIDs and vtable layouts match Windows SDK `windows.graphics.capture.h`,
//! `windows.graphics.capture.interop.h`, `windows.graphics.directx.direct3d11.h`, and
//! `windows.graphics.directx.direct3d11.interop.h` and are locked with compile-time
//! `size_of` / `offset_of!` assertions.

#![allow(unsafe_code)]

use super::enumerate::load_symbol;
use crate::win_com::{
    AgileComServer, ComInterface, ComPtr, ComResult, ComServer, DxWrapper, Guid, HResult,
    IID_IAGILE_OBJECT, agile_iunknown_vtbl_for_slot, base_from_slot, drop_ftm, ffi_guard,
};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU32};
use rune_core::com::winrt::{
    RO_INIT_MULTITHREADED, RoGuard, TypedEventHandlerVtbl, ro_get_activation_factory, ro_initialize,
};
use rune_core::com::{IInspectable, IInspectableVtbl, IUnknown, IUnknownVtbl};
use rune_gpu::win_com::{ID3D11Texture2D, IDXGIDevice};
use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::Graphics::Gdi::HMONITOR;
use std::sync::OnceLock;

/// `RO_E_CLOSED` (`winerror.h`).
pub(super) const RO_E_CLOSED: i32 = 0x8000_0013_u32 as i32;

/// `DirectXPixelFormat::B8G8R8A8UIntNormalized` (`87`).
pub(super) const DIRECTX_PIXEL_FORMAT_BGRA8: i32 = 87;

pub(super) const CLASS_GRAPHICS_CAPTURE_ITEM: &str = "Windows.Graphics.Capture.GraphicsCaptureItem";
pub(super) const CLASS_DIRECT3D11_CAPTURE_FRAME_POOL: &str =
    "Windows.Graphics.Capture.Direct3D11CaptureFramePool";
pub(super) const CLASS_GRAPHICS_CAPTURE_SESSION: &str =
    "Windows.Graphics.Capture.GraphicsCaptureSession";

/// Parameterized `ITypedEventHandler<Direct3D11CaptureFramePool*, IInspectable*>`.
pub(super) const IID_HANDLER_FRAME_ARRIVED: Guid =
    Guid::from_u128(0x51a947f7_79cf_5a3e_a3a5_1289cfa6dfe8);

/// Parameterized `ITypedEventHandler<GraphicsCaptureItem*, IInspectable*>`.
pub(super) const IID_HANDLER_ITEM_CLOSED: Guid =
    Guid::from_u128(0xe9c610c0_a68c_5bd9_8021_8589346eeee2);

/// WinRT `Windows.Graphics.SizeInt32`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct SizeInt32 {
    pub(super) width: i32,
    pub(super) height: i32,
}

/// WinRT `EventRegistrationToken`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct EventRegistrationToken {
    pub(super) value: i64,
}

/// WinRT `Windows.Foundation.TimeSpan` (100-nanosecond ticks).
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct TimeSpan {
    pub(super) duration: i64,
}

/// Thread-affine WinRT MTA initialization guard.
///
/// Calls `RoUninitialize` only when `RoInitialize` succeeded; `RPC_E_CHANGED_MODE` leaves the
/// caller's existing apartment untouched.
pub(super) enum RoInit {
    Owned(#[allow(dead_code)] RoGuard),
    ChangedMode,
}

pub(super) fn init_winrt_mta() -> ComResult<RoInit> {
    match ro_initialize(RO_INIT_MULTITHREADED) {
        Ok(guard) => Ok(RoInit::Owned(guard)),
        Err(hr) if hr == HResult::RPC_E_CHANGED_MODE => Ok(RoInit::ChangedMode),
        Err(hr) => Err(hr),
    }
}

type FnCreateDirect3D11DeviceFromDXGIDevice =
    unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult;

fn create_direct3d_device_fn() -> Option<FnCreateDirect3D11DeviceFromDXGIDevice> {
    static FN: OnceLock<Option<FnCreateDirect3D11DeviceFromDXGIDevice>> = OnceLock::new();
    *FN.get_or_init(|| {
        // SAFETY: `CreateDirect3D11DeviceFromDXGIDevice` in `d3d11.dll` matches
        // `FnCreateDirect3D11DeviceFromDXGIDevice` (`windows.graphics.directx.direct3d11.interop.h`).
        unsafe { load_symbol("d3d11.dll", c"CreateDirect3D11DeviceFromDXGIDevice") }
    })
}

/// Returns `true` when `d3d11.dll!CreateDirect3D11DeviceFromDXGIDevice` is present at runtime.
pub(super) fn has_d3d11_winrt_interop() -> bool {
    create_direct3d_device_fn().is_some()
}

/// Wraps an `IDXGIDevice` in a WinRT `IDirect3DDevice` via `d3d11.dll`.
pub(super) fn direct3d_device_from_dxgi(dxgi: &IDXGIDevice) -> ComResult<ComPtr<IDirect3DDevice>> {
    let func = create_direct3d_device_fn().ok_or(HResult::E_NOTIMPL)?;
    let mut raw = ptr::null_mut();
    // SAFETY: `dxgi` is a live `IDXGIDevice` and `raw` receives an owned `IInspectable*`.
    unsafe { func(dxgi.as_raw(), &mut raw) }.ok()?;
    // SAFETY: `CreateDirect3D11DeviceFromDXGIDevice` transferred one owned `IInspectable` ref.
    let inspectable = unsafe { ComPtr::<IInspectable>::from_raw(raw) }.ok_or(HResult::E_POINTER)?;
    inspectable.cast::<IDirect3DDevice>()
}

/// Adopts an owned COM out-pointer when `hr` succeeded.
///
/// # Safety
/// When `hr.is_ok()` and `raw` is non-null, `raw` must be an owned COM interface pointer matching
/// `I::Vtbl`.
unsafe fn take_out_ptr<I: ComInterface>(hr: HResult, raw: *mut c_void) -> ComResult<ComPtr<I>> {
    hr.ok()?;
    // SAFETY: Forwarded from caller.
    unsafe { ComPtr::from_raw(raw) }.ok_or(HResult::E_POINTER)
}

#[repr(C)]
#[allow(non_snake_case, dead_code)]
pub(super) struct IClosableVtbl {
    pub(super) base: IInspectableVtbl,
    pub(super) Close: unsafe extern "system" fn(this: *mut c_void) -> HResult,
}

pub(super) struct IClosable;

// SAFETY: `IClosableVtbl` begins with `IInspectableVtbl` and matches `Windows.Foundation.IClosable`.
unsafe impl ComInterface for IClosable {
    type Vtbl = IClosableVtbl;
    const IID: Guid = Guid::from_u128(0x30d5a829_7fa4_4026_83bb_d75bae4ea99e);
}

/// Queries `IClosable` on `obj` and calls `Close()`, ignoring failure if already closed.
pub(super) fn close_closable<I: ComInterface>(obj: &ComPtr<I>) {
    if let Ok(closable) = obj.cast::<IClosable>() {
        // SAFETY: `closable` is a live `IClosable` interface pointer.
        let _hr = unsafe { (closable.vtbl().Close)(closable.as_raw()) };
    }
}

#[repr(C)]
#[allow(non_snake_case, dead_code)]
pub(super) struct IDirect3DDeviceVtbl {
    pub(super) base: IInspectableVtbl,
    pub(super) Trim: unsafe extern "system" fn(this: *mut c_void) -> HResult,
}

pub(super) struct IDirect3DDevice;

// SAFETY: Matches `Windows.Graphics.DirectX.Direct3D11.IDirect3DDevice`.
unsafe impl ComInterface for IDirect3DDevice {
    type Vtbl = IDirect3DDeviceVtbl;
    const IID: Guid = Guid::from_u128(0xa37624ab_8d5f_4650_9d3e_9eae3d9bc670);
}

#[repr(C)]
#[allow(non_snake_case, dead_code)]
pub(super) struct IDirect3DSurfaceVtbl {
    pub(super) base: IInspectableVtbl,
    pub(super) get_Description:
        unsafe extern "system" fn(this: *mut c_void, value: *mut c_void) -> HResult,
}

pub(super) struct IDirect3DSurface;

// SAFETY: Matches `Windows.Graphics.DirectX.Direct3D11.IDirect3DSurface`.
unsafe impl ComInterface for IDirect3DSurface {
    type Vtbl = IDirect3DSurfaceVtbl;
    const IID: Guid = Guid::from_u128(0x0bf4a146_13c1_4694_bee3_7abf15eaf586);
}

#[repr(C)]
#[allow(non_snake_case, dead_code)]
pub(super) struct IDirect3DDxgiInterfaceAccessVtbl {
    pub(super) base: IUnknownVtbl,
    pub(super) GetInterface: unsafe extern "system" fn(
        this: *mut c_void,
        iid: *const Guid,
        out: *mut *mut c_void,
    ) -> HResult,
}

pub(super) struct IDirect3DDxgiInterfaceAccess;

// SAFETY: Matches `IDirect3DDxgiInterfaceAccess` (`IUnknown` + `GetInterface`).
unsafe impl ComInterface for IDirect3DDxgiInterfaceAccess {
    type Vtbl = IDirect3DDxgiInterfaceAccessVtbl;
    const IID: Guid = Guid::from_u128(0xa9b3d012_3df2_4ee3_b8d1_8695f457d3c1);
}

#[repr(C)]
#[allow(non_snake_case, dead_code)]
pub(super) struct IGraphicsCaptureItemInteropVtbl {
    pub(super) base: IUnknownVtbl,
    pub(super) CreateForWindow: unsafe extern "system" fn(
        this: *mut c_void,
        window: HWND,
        riid: *const Guid,
        result: *mut *mut c_void,
    ) -> HResult,
    pub(super) CreateForMonitor: unsafe extern "system" fn(
        this: *mut c_void,
        monitor: HMONITOR,
        riid: *const Guid,
        result: *mut *mut c_void,
    ) -> HResult,
}

pub(super) struct IGraphicsCaptureItemInterop;

// SAFETY: Matches `IGraphicsCaptureItemInterop` (`windows.graphics.capture.interop.h`).
unsafe impl ComInterface for IGraphicsCaptureItemInterop {
    type Vtbl = IGraphicsCaptureItemInteropVtbl;
    const IID: Guid = Guid::from_u128(0x3628e81b_3cac_4c60_b7f4_23ce0e0c3356);
}

#[repr(C)]
#[allow(non_snake_case, dead_code)]
pub(super) struct IGraphicsCaptureItemVtbl {
    pub(super) base: IInspectableVtbl,
    pub(super) get_DisplayName:
        unsafe extern "system" fn(this: *mut c_void, value: *mut *mut c_void) -> HResult,
    pub(super) get_Size:
        unsafe extern "system" fn(this: *mut c_void, value: *mut SizeInt32) -> HResult,
    pub(super) add_Closed: unsafe extern "system" fn(
        this: *mut c_void,
        handler: *mut c_void,
        token: *mut EventRegistrationToken,
    ) -> HResult,
    pub(super) remove_Closed:
        unsafe extern "system" fn(this: *mut c_void, token: EventRegistrationToken) -> HResult,
}

pub(super) struct IGraphicsCaptureItem;

// SAFETY: Matches `Windows.Graphics.Capture.IGraphicsCaptureItem`.
unsafe impl ComInterface for IGraphicsCaptureItem {
    type Vtbl = IGraphicsCaptureItemVtbl;
    const IID: Guid = Guid::from_u128(0x79c3f95b_31f7_4ec2_a464_632ef5d30760);
}

#[repr(C)]
#[allow(non_snake_case, dead_code)]
pub(super) struct IDirect3D11CaptureFrameVtbl {
    pub(super) base: IInspectableVtbl,
    pub(super) get_Surface:
        unsafe extern "system" fn(this: *mut c_void, value: *mut *mut c_void) -> HResult,
    pub(super) get_SystemRelativeTime:
        unsafe extern "system" fn(this: *mut c_void, value: *mut TimeSpan) -> HResult,
    pub(super) get_ContentSize:
        unsafe extern "system" fn(this: *mut c_void, value: *mut SizeInt32) -> HResult,
}

pub(super) struct IDirect3D11CaptureFrame;

// SAFETY: Matches `Windows.Graphics.Capture.IDirect3D11CaptureFrame`.
unsafe impl ComInterface for IDirect3D11CaptureFrame {
    type Vtbl = IDirect3D11CaptureFrameVtbl;
    const IID: Guid = Guid::from_u128(0xfa50c623_38da_4b32_acf3_fa9734ad800e);
}

#[repr(C)]
#[allow(non_snake_case, dead_code)]
pub(super) struct IDirect3D11CaptureFramePoolVtbl {
    pub(super) base: IInspectableVtbl,
    pub(super) Recreate: unsafe extern "system" fn(
        this: *mut c_void,
        device: *mut c_void,
        pixel_format: i32,
        number_of_buffers: i32,
        size: SizeInt32,
    ) -> HResult,
    pub(super) TryGetNextFrame:
        unsafe extern "system" fn(this: *mut c_void, result: *mut *mut c_void) -> HResult,
    pub(super) add_FrameArrived: unsafe extern "system" fn(
        this: *mut c_void,
        handler: *mut c_void,
        token: *mut EventRegistrationToken,
    ) -> HResult,
    pub(super) remove_FrameArrived:
        unsafe extern "system" fn(this: *mut c_void, token: EventRegistrationToken) -> HResult,
    pub(super) CreateCaptureSession: unsafe extern "system" fn(
        this: *mut c_void,
        item: *mut c_void,
        result: *mut *mut c_void,
    ) -> HResult,
    pub(super) get_DispatcherQueue:
        unsafe extern "system" fn(this: *mut c_void, value: *mut *mut c_void) -> HResult,
}

pub(super) struct IDirect3D11CaptureFramePool;

// SAFETY: Matches `Windows.Graphics.Capture.IDirect3D11CaptureFramePool`.
unsafe impl ComInterface for IDirect3D11CaptureFramePool {
    type Vtbl = IDirect3D11CaptureFramePoolVtbl;
    const IID: Guid = Guid::from_u128(0x24eb6d22_1975_422e_82e7_780dbd8ddf24);
}

#[repr(C)]
#[allow(non_snake_case, dead_code)]
pub(super) struct IDirect3D11CaptureFramePoolStatics2Vtbl {
    pub(super) base: IInspectableVtbl,
    pub(super) CreateFreeThreaded: unsafe extern "system" fn(
        this: *mut c_void,
        device: *mut c_void,
        pixel_format: i32,
        number_of_buffers: i32,
        size: SizeInt32,
        result: *mut *mut c_void,
    ) -> HResult,
}

pub(super) struct IDirect3D11CaptureFramePoolStatics2;

// SAFETY: Matches `Windows.Graphics.Capture.IDirect3D11CaptureFramePoolStatics2` (Win10 1903+).
unsafe impl ComInterface for IDirect3D11CaptureFramePoolStatics2 {
    type Vtbl = IDirect3D11CaptureFramePoolStatics2Vtbl;
    const IID: Guid = Guid::from_u128(0x589b103f_6bbc_5df5_a991_02e28b3b66d5);
}

#[repr(C)]
#[allow(non_snake_case, dead_code)]
pub(super) struct IGraphicsCaptureSessionStaticsVtbl {
    pub(super) base: IInspectableVtbl,
    pub(super) IsSupported:
        unsafe extern "system" fn(this: *mut c_void, result: *mut u8) -> HResult,
}

pub(super) struct IGraphicsCaptureSessionStatics;

// SAFETY: Matches `Windows.Graphics.Capture.IGraphicsCaptureSessionStatics`.
unsafe impl ComInterface for IGraphicsCaptureSessionStatics {
    type Vtbl = IGraphicsCaptureSessionStaticsVtbl;
    const IID: Guid = Guid::from_u128(0x2224a540_5974_49aa_b232_0882536f4cb5);
}

#[repr(C)]
#[allow(non_snake_case, dead_code)]
pub(super) struct IGraphicsCaptureSessionVtbl {
    pub(super) base: IInspectableVtbl,
    pub(super) StartCapture: unsafe extern "system" fn(this: *mut c_void) -> HResult,
}

pub(super) struct IGraphicsCaptureSession;

// SAFETY: Matches `Windows.Graphics.Capture.IGraphicsCaptureSession`.
unsafe impl ComInterface for IGraphicsCaptureSession {
    type Vtbl = IGraphicsCaptureSessionVtbl;
    const IID: Guid = Guid::from_u128(0x814e42a9_f70f_4ad7_939b_fddcc6eb880d);
}

#[repr(C)]
#[allow(non_snake_case, dead_code)]
pub(super) struct IGraphicsCaptureSession2Vtbl {
    pub(super) base: IInspectableVtbl,
    pub(super) get_IsCursorCaptureEnabled:
        unsafe extern "system" fn(this: *mut c_void, value: *mut u8) -> HResult,
    pub(super) put_IsCursorCaptureEnabled:
        unsafe extern "system" fn(this: *mut c_void, value: u8) -> HResult,
}

pub(super) struct IGraphicsCaptureSession2;

// SAFETY: Matches `Windows.Graphics.Capture.IGraphicsCaptureSession2` (Win10 2004+).
unsafe impl ComInterface for IGraphicsCaptureSession2 {
    type Vtbl = IGraphicsCaptureSession2Vtbl;
    const IID: Guid = Guid::from_u128(0x2c39ae40_7d2e_5044_804e_8b6799d4cf9e);
}

#[repr(C)]
#[allow(non_snake_case, dead_code)]
pub(super) struct IGraphicsCaptureSession5Vtbl {
    pub(super) base: IInspectableVtbl,
    pub(super) get_MinUpdateInterval:
        unsafe extern "system" fn(this: *mut c_void, value: *mut TimeSpan) -> HResult,
    pub(super) put_MinUpdateInterval:
        unsafe extern "system" fn(this: *mut c_void, value: TimeSpan) -> HResult,
}

pub(super) struct IGraphicsCaptureSession5;

// SAFETY: Matches `Windows.Graphics.Capture.IGraphicsCaptureSession5` (Win11 24H2+).
unsafe impl ComInterface for IGraphicsCaptureSession5 {
    type Vtbl = IGraphicsCaptureSession5Vtbl;
    const IID: Guid = Guid::from_u128(0x67c0ea62_1f85_5061_925a_239be0ac09cb);
}

const _: () = {
    const PTR: usize = size_of::<usize>();
    assert!(size_of::<SizeInt32>() == 8);
    assert!(size_of::<EventRegistrationToken>() == 8);
    assert!(size_of::<TimeSpan>() == 8);
    assert!(size_of::<IClosableVtbl>() == 7 * PTR);
    assert!(offset_of!(IClosableVtbl, Close) == 6 * PTR);
    assert!(size_of::<IDirect3DDeviceVtbl>() == 7 * PTR);
    assert!(size_of::<IDirect3DSurfaceVtbl>() == 7 * PTR);
    assert!(size_of::<IDirect3DDxgiInterfaceAccessVtbl>() == 4 * PTR);
    assert!(offset_of!(IDirect3DDxgiInterfaceAccessVtbl, GetInterface) == 3 * PTR);
    assert!(size_of::<IGraphicsCaptureItemInteropVtbl>() == 5 * PTR);
    assert!(offset_of!(IGraphicsCaptureItemInteropVtbl, CreateForWindow) == 3 * PTR);
    assert!(offset_of!(IGraphicsCaptureItemInteropVtbl, CreateForMonitor) == 4 * PTR);
    assert!(size_of::<IGraphicsCaptureItemVtbl>() == 10 * PTR);
    assert!(offset_of!(IGraphicsCaptureItemVtbl, get_Size) == 7 * PTR);
    assert!(offset_of!(IGraphicsCaptureItemVtbl, add_Closed) == 8 * PTR);
    assert!(offset_of!(IGraphicsCaptureItemVtbl, remove_Closed) == 9 * PTR);
    assert!(size_of::<IDirect3D11CaptureFrameVtbl>() == 9 * PTR);
    assert!(offset_of!(IDirect3D11CaptureFrameVtbl, get_Surface) == 6 * PTR);
    assert!(offset_of!(IDirect3D11CaptureFrameVtbl, get_ContentSize) == 8 * PTR);
    assert!(size_of::<IDirect3D11CaptureFramePoolVtbl>() == 12 * PTR);
    assert!(offset_of!(IDirect3D11CaptureFramePoolVtbl, Recreate) == 6 * PTR);
    assert!(offset_of!(IDirect3D11CaptureFramePoolVtbl, TryGetNextFrame) == 7 * PTR);
    assert!(offset_of!(IDirect3D11CaptureFramePoolVtbl, add_FrameArrived) == 8 * PTR);
    assert!(offset_of!(IDirect3D11CaptureFramePoolVtbl, remove_FrameArrived) == 9 * PTR);
    assert!(offset_of!(IDirect3D11CaptureFramePoolVtbl, CreateCaptureSession) == 10 * PTR);
    assert!(size_of::<IDirect3D11CaptureFramePoolStatics2Vtbl>() == 7 * PTR);
    assert!(offset_of!(IDirect3D11CaptureFramePoolStatics2Vtbl, CreateFreeThreaded) == 6 * PTR);
    assert!(size_of::<IGraphicsCaptureSessionStaticsVtbl>() == 7 * PTR);
    assert!(size_of::<IGraphicsCaptureSessionVtbl>() == 7 * PTR);
    assert!(size_of::<IGraphicsCaptureSession2Vtbl>() == 8 * PTR);
    assert!(offset_of!(IGraphicsCaptureSession2Vtbl, put_IsCursorCaptureEnabled) == 7 * PTR);
    assert!(size_of::<IGraphicsCaptureSession5Vtbl>() == 8 * PTR);
    assert!(offset_of!(IGraphicsCaptureSession5Vtbl, put_MinUpdateInterval) == 7 * PTR);
};

/// Queries `GraphicsCaptureSession.IsSupported()`.
pub(super) fn is_capture_supported() -> ComResult<bool> {
    let statics: ComPtr<IGraphicsCaptureSessionStatics> =
        ro_get_activation_factory(CLASS_GRAPHICS_CAPTURE_SESSION)?;
    let mut supported = 0u8;
    // SAFETY: `statics` is live and `supported` is a valid `boolean` (`u8`) out-pointer.
    unsafe { (statics.vtbl().IsSupported)(statics.as_raw(), &mut supported) }.ok()?;
    Ok(supported != 0)
}

pub(super) fn create_item_for_monitor(
    monitor: HMONITOR,
) -> ComResult<ComPtr<IGraphicsCaptureItem>> {
    let interop: ComPtr<IGraphicsCaptureItemInterop> =
        ro_get_activation_factory(CLASS_GRAPHICS_CAPTURE_ITEM)?;
    let mut raw = ptr::null_mut();
    // SAFETY: `interop` is live, `monitor` is a valid `HMONITOR`, and `raw` receives an owned ref.
    let hr = unsafe {
        (interop.vtbl().CreateForMonitor)(
            interop.as_raw(),
            monitor,
            &IGraphicsCaptureItem::IID,
            &mut raw,
        )
    };
    // SAFETY: `raw` is an owned `IGraphicsCaptureItem` on success.
    unsafe { take_out_ptr(hr, raw) }
}

pub(super) fn create_item_for_window(window: HWND) -> ComResult<ComPtr<IGraphicsCaptureItem>> {
    let interop: ComPtr<IGraphicsCaptureItemInterop> =
        ro_get_activation_factory(CLASS_GRAPHICS_CAPTURE_ITEM)?;
    let mut raw = ptr::null_mut();
    // SAFETY: `interop` is live, `window` is a valid `HWND`, and `raw` receives an owned ref.
    let hr = unsafe {
        (interop.vtbl().CreateForWindow)(
            interop.as_raw(),
            window,
            &IGraphicsCaptureItem::IID,
            &mut raw,
        )
    };
    // SAFETY: `raw` is an owned `IGraphicsCaptureItem` on success.
    unsafe { take_out_ptr(hr, raw) }
}

pub(super) fn item_size(item: &ComPtr<IGraphicsCaptureItem>) -> ComResult<SizeInt32> {
    let mut size = SizeInt32::default();
    // SAFETY: `item` is live and `size` is a valid writable `SizeInt32`.
    unsafe { (item.vtbl().get_Size)(item.as_raw(), &mut size) }.ok()?;
    Ok(size)
}

pub(super) fn item_add_closed(
    item: &ComPtr<IGraphicsCaptureItem>,
    handler: &ComPtr<IUnknown>,
) -> ComResult<EventRegistrationToken> {
    let mut token = EventRegistrationToken::default();
    // SAFETY: `item` is live and `handler` is a 4-slot agile `TypedEventHandler` for `ItemClosed`.
    unsafe { (item.vtbl().add_Closed)(item.as_raw(), handler.as_raw(), &mut token) }.ok()?;
    Ok(token)
}

pub(super) fn item_remove_closed(
    item: &ComPtr<IGraphicsCaptureItem>,
    token: EventRegistrationToken,
) {
    // SAFETY: `item` is live and `token` was returned by `item_add_closed`.
    let _hr = unsafe { (item.vtbl().remove_Closed)(item.as_raw(), token) };
}

pub(super) fn create_frame_pool_free_threaded(
    device: &ComPtr<IDirect3DDevice>,
    buffer_count: i32,
    size: SizeInt32,
) -> ComResult<ComPtr<IDirect3D11CaptureFramePool>> {
    let statics: ComPtr<IDirect3D11CaptureFramePoolStatics2> =
        ro_get_activation_factory(CLASS_DIRECT3D11_CAPTURE_FRAME_POOL)?;
    let mut raw = ptr::null_mut();
    // SAFETY: `statics` and `device` are live; `raw` receives an owned frame pool on success.
    let hr = unsafe {
        (statics.vtbl().CreateFreeThreaded)(
            statics.as_raw(),
            device.as_raw(),
            DIRECTX_PIXEL_FORMAT_BGRA8,
            buffer_count,
            size,
            &mut raw,
        )
    };
    // SAFETY: `raw` is an owned `IDirect3D11CaptureFramePool` on success.
    unsafe { take_out_ptr(hr, raw) }
}

pub(super) fn frame_pool_recreate(
    pool: &ComPtr<IDirect3D11CaptureFramePool>,
    device: &ComPtr<IDirect3DDevice>,
    buffer_count: i32,
    size: SizeInt32,
) -> ComResult<()> {
    // SAFETY: `pool` and `device` are live; `size` has positive clamped dimensions.
    unsafe {
        (pool.vtbl().Recreate)(
            pool.as_raw(),
            device.as_raw(),
            DIRECTX_PIXEL_FORMAT_BGRA8,
            buffer_count,
            size,
        )
    }
    .ok()
}

pub(super) fn frame_pool_try_get_next_frame(
    pool: &ComPtr<IDirect3D11CaptureFramePool>,
) -> ComResult<Option<ComPtr<IDirect3D11CaptureFrame>>> {
    let mut raw = ptr::null_mut();
    // SAFETY: `pool` is live; `TryGetNextFrame` sets `raw = null` with `S_OK` when empty.
    unsafe { (pool.vtbl().TryGetNextFrame)(pool.as_raw(), &mut raw) }.ok()?;
    // SAFETY: When non-null on `S_OK`, `raw` is an owned `IDirect3D11CaptureFrame`.
    Ok(unsafe { ComPtr::from_raw(raw) })
}

pub(super) fn frame_pool_add_frame_arrived(
    pool: &ComPtr<IDirect3D11CaptureFramePool>,
    handler: &ComPtr<IUnknown>,
) -> ComResult<EventRegistrationToken> {
    let mut token = EventRegistrationToken::default();
    // SAFETY: `pool` is live and `handler` is a 4-slot agile `TypedEventHandler` for `FrameArrived`.
    unsafe { (pool.vtbl().add_FrameArrived)(pool.as_raw(), handler.as_raw(), &mut token) }.ok()?;
    Ok(token)
}

pub(super) fn frame_pool_remove_frame_arrived(
    pool: &ComPtr<IDirect3D11CaptureFramePool>,
    token: EventRegistrationToken,
) {
    // SAFETY: `pool` is live and `token` was returned by `frame_pool_add_frame_arrived`.
    let _hr = unsafe { (pool.vtbl().remove_FrameArrived)(pool.as_raw(), token) };
}

pub(super) fn frame_pool_create_session(
    pool: &ComPtr<IDirect3D11CaptureFramePool>,
    item: &ComPtr<IGraphicsCaptureItem>,
) -> ComResult<ComPtr<IGraphicsCaptureSession>> {
    let mut raw = ptr::null_mut();
    // SAFETY: `pool` and `item` are live; `raw` receives an owned session on success.
    let hr = unsafe { (pool.vtbl().CreateCaptureSession)(pool.as_raw(), item.as_raw(), &mut raw) };
    // SAFETY: `raw` is an owned `IGraphicsCaptureSession` on success.
    unsafe { take_out_ptr(hr, raw) }
}

pub(super) fn session_configure(
    session: &ComPtr<IGraphicsCaptureSession>,
    show_cursor: bool,
    min_interval_100ns: i64,
) {
    if let Ok(session2) = session.cast::<IGraphicsCaptureSession2>() {
        // SAFETY: `session2` is a live `IGraphicsCaptureSession2` (Win10 2004+).
        let _hr = unsafe {
            (session2.vtbl().put_IsCursorCaptureEnabled)(session2.as_raw(), u8::from(show_cursor))
        };
    }
    if min_interval_100ns > 0
        && let Ok(session5) = session.cast::<IGraphicsCaptureSession5>()
    {
        // SAFETY: `session5` is a live `IGraphicsCaptureSession5` (Win11 24H2+).
        let _hr = unsafe {
            (session5.vtbl().put_MinUpdateInterval)(
                session5.as_raw(),
                TimeSpan {
                    duration: min_interval_100ns,
                },
            )
        };
    }
}

pub(super) fn session_start(session: &ComPtr<IGraphicsCaptureSession>) -> ComResult<()> {
    // SAFETY: `session` is live and configured.
    unsafe { (session.vtbl().StartCapture)(session.as_raw()) }.ok()
}

pub(super) fn frame_content_size(frame: &ComPtr<IDirect3D11CaptureFrame>) -> ComResult<SizeInt32> {
    let mut size = SizeInt32::default();
    // SAFETY: `frame` is live and `size` is a valid writable `SizeInt32`.
    unsafe { (frame.vtbl().get_ContentSize)(frame.as_raw(), &mut size) }.ok()?;
    Ok(size)
}

pub(super) fn frame_texture(frame: &ComPtr<IDirect3D11CaptureFrame>) -> ComResult<ID3D11Texture2D> {
    let mut raw_surface = ptr::null_mut();
    // SAFETY: `frame` is live and `raw_surface` receives an owned `IDirect3DSurface`.
    let hr = unsafe { (frame.vtbl().get_Surface)(frame.as_raw(), &mut raw_surface) };
    // SAFETY: `raw_surface` is an owned `IDirect3DSurface` on success.
    let surface: ComPtr<IDirect3DSurface> = unsafe { take_out_ptr(hr, raw_surface) }?;
    let access: ComPtr<IDirect3DDxgiInterfaceAccess> = surface.cast()?;
    let mut raw_tex = ptr::null_mut();
    // SAFETY: `access` is live and `raw_tex` receives an owned `ID3D11Texture2D`.
    let hr = unsafe {
        (access.vtbl().GetInterface)(access.as_raw(), &ID3D11Texture2D::IID, &mut raw_tex)
    };
    // SAFETY: `raw_tex` is an owned `ID3D11Texture2D` on success.
    let tex_ptr: ComPtr<ID3D11Texture2D> = unsafe { take_out_ptr(hr, raw_tex) }?;
    Ok(ID3D11Texture2D::from_com(tex_ptr))
}

/// Atomic-refcounted agile WinRT `TypedEventHandler` delegate supporting both `IAgileObject` and
/// lazy free-threaded marshaling (`IMarshal`), built on `rune_core::com::server::TypedEventHandlerVtbl`
/// and `crate::win_com::AgileComServer`.
#[repr(C)]
pub(super) struct AgileTypedEventHandler<F> {
    vtbl: *const TypedEventHandlerVtbl,
    refs: AtomicU32,
    ftm: AtomicPtr<c_void>,
    handler_iid: Guid,
    f: F,
}

impl<F> Drop for AgileTypedEventHandler<F> {
    fn drop(&mut self) {
        drop_ftm(&mut self.ftm, &self.refs);
    }
}

// SAFETY: `AgileTypedEventHandler<F>` is `#[repr(C)]` with its single vtable pointer at slot 0,
// heap-allocated via `Box::into_raw` with initial refcount 1.
unsafe impl<F: Fn(*mut c_void, *mut c_void) -> ComResult<()> + Send + Sync + 'static> ComServer
    for AgileTypedEventHandler<F>
{
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }

    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        // SAFETY: `this` is a live `AgileTypedEventHandler<F>` per `ComServer`.
        let handler_iid = unsafe { (*this).handler_iid };
        (*iid == handler_iid || *iid == IID_IAGILE_OBJECT).then(|| this.cast())
    }
}

// SAFETY: `F: Send + Sync + 'static` and `ftm` starts null and is released via `drop_ftm` in `Drop`.
unsafe impl<F: Fn(*mut c_void, *mut c_void) -> ComResult<()> + Send + Sync + 'static> AgileComServer
    for AgileTypedEventHandler<F>
{
    fn ftm_slot(&self) -> &AtomicPtr<c_void> {
        &self.ftm
    }
}

impl<F: Fn(*mut c_void, *mut c_void) -> ComResult<()> + Send + Sync + 'static>
    AgileTypedEventHandler<F>
{
    const VTBL: TypedEventHandlerVtbl = TypedEventHandlerVtbl {
        base: agile_iunknown_vtbl_for_slot::<Self, 0>(),
        Invoke: Self::invoke,
    };

    // SAFETY: Matches the 4-slot WinRT `TypedEventHandler::Invoke` ABI; `ffi_guard` blocks panics
    // from unwinding across `extern "system"`.
    unsafe extern "system" fn invoke(
        this: *mut c_void,
        sender: *mut c_void,
        args: *mut c_void,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // SAFETY: `this` is slot 0 of a live `AgileTypedEventHandler<F>`.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            (base.f)(sender, args)
        })
    }

    /// Allocates a new agile `TypedEventHandler` COM server answering `handler_iid`, `IUnknown`,
    /// `IAgileObject`, and `IMarshal`.
    ///
    /// # Safety
    /// `handler_iid` must be the exact parameterized IID of a 4-slot WinRT
    /// `TypedEventHandler<TSender, TArgs>` delegate.
    pub(super) unsafe fn create(handler_iid: Guid, f: F) -> ComPtr<IUnknown> {
        let raw = Box::into_raw(Box::new(Self {
            vtbl: &Self::VTBL,
            refs: AtomicU32::new(1),
            ftm: AtomicPtr::new(ptr::null_mut()),
            handler_iid,
            f,
        }))
        .cast::<c_void>();
        // SAFETY: `raw` is non-null, begins with `TypedEventHandlerVtbl`, and has refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }
}
