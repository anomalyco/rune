//! First-party `#[repr(C)]` STA COM vtables and constants for Windows DirectManipulation.
//! None implement `FreeThreaded`.

#![allow(non_snake_case, dead_code)]

use core::ffi::c_void;
use core::mem::{offset_of, size_of};

use rune_core::com::{ComInterface, Guid, HResult, IUnknownVtbl};
use rune_win32::Win32::Foundation::{HWND, RECT};
use rune_win32::core::BOOL;

#[doc(hidden)] pub type RawFn = *const c_void;

#[doc(hidden)] pub const CLSID_DIRECT_MANIPULATION_MANAGER: Guid =
    Guid::from_u128(0x54e211b6_3650_4f75_8334_fa359598e1c5);

#[doc(hidden)] pub const DIRECTMANIPULATION_CONFIGURATION_INTERACTION: i32 = 1;
#[doc(hidden)] pub const DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_X: i32 = 2;
#[doc(hidden)] pub const DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_Y: i32 = 4;
#[doc(hidden)] pub const DIRECTMANIPULATION_CONFIGURATION_SCALING: i32 = 16;
#[doc(hidden)] pub const DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_INERTIA: i32 = 32;
#[doc(hidden)] pub const DIRECTMANIPULATION_CONFIGURATION_RAILS_X: i32 = 256;
#[doc(hidden)] pub const DIRECTMANIPULATION_CONFIGURATION_RAILS_Y: i32 = 512;
#[doc(hidden)] pub const DIRECTMANIPULATION_VIEWPORT_OPTIONS_MANUALUPDATE: i32 = 2;

#[repr(C)]
#[doc(hidden)] pub struct IDirectManipulationManagerVtbl {
    pub base: IUnknownVtbl,
    pub Activate: unsafe extern "system" fn(*mut c_void, HWND) -> HResult,
    pub Deactivate: unsafe extern "system" fn(*mut c_void, HWND) -> HResult,
    pub _register_hit_test_target: RawFn,
    pub _process_input: RawFn,
    pub GetUpdateManager:
        unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult,
    pub CreateViewport: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        HWND,
        *const Guid,
        *mut *mut c_void,
    ) -> HResult,
    pub _create_content: RawFn,
}
#[doc(hidden)] pub struct IDirectManipulationManager;
unsafe impl ComInterface for IDirectManipulationManager {
    type Vtbl = IDirectManipulationManagerVtbl;
    const IID: Guid = Guid::from_u128(0xfbf5d3b4_70c7_4163_9322_5a6f660d6fbc);
}

#[repr(C)]
#[doc(hidden)] pub struct IDirectManipulationUpdateManagerVtbl {
    pub base: IUnknownVtbl,
    pub _register_wait_handle_callback: RawFn,
    pub _unregister_wait_handle_callback: RawFn,
    pub Update: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
}
#[doc(hidden)] pub struct IDirectManipulationUpdateManager;
unsafe impl ComInterface for IDirectManipulationUpdateManager {
    type Vtbl = IDirectManipulationUpdateManagerVtbl;
    const IID: Guid = Guid::from_u128(0xb0ae62fd_be34_46e7_9caa_d361facbb9cc);
}

#[repr(C)]
#[doc(hidden)] pub struct IDirectManipulationViewportVtbl {
    pub base: IUnknownVtbl,
    pub Enable: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub Disable: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub SetContact: unsafe extern "system" fn(*mut c_void, u32) -> HResult,
    pub _before_rect: [RawFn; 6],
    pub SetViewportRect: unsafe extern "system" fn(*mut c_void, *const RECT) -> HResult,
    pub ZoomToRect: unsafe extern "system" fn(*mut c_void, f32, f32, f32, f32, BOOL) -> HResult,
    pub _before_primary: [RawFn; 2],
    pub GetPrimaryContent:
        unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult,
    pub _before_opts: [RawFn; 2],
    pub SetViewportOptions: unsafe extern "system" fn(*mut c_void, i32) -> HResult,
    pub _before_act: [RawFn; 2],
    pub ActivateConfiguration: unsafe extern "system" fn(*mut c_void, i32) -> HResult,
    pub _before_handler: [RawFn; 2],
    pub AddEventHandler:
        unsafe extern "system" fn(*mut c_void, HWND, *mut c_void, *mut u32) -> HResult,
    pub RemoveEventHandler: unsafe extern "system" fn(*mut c_void, u32) -> HResult,
    pub _before_stop: [RawFn; 2],
    pub Stop: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub Abandon: unsafe extern "system" fn(*mut c_void) -> HResult,
}
#[doc(hidden)] pub struct IDirectManipulationViewport;
unsafe impl ComInterface for IDirectManipulationViewport {
    type Vtbl = IDirectManipulationViewportVtbl;
    const IID: Guid = Guid::from_u128(0x28b85a3d_60a0_48bd_9ba1_5ce8d9ea3a6d);
}

#[repr(C)]
#[doc(hidden)] pub struct IDirectManipulationContentVtbl {
    pub base: IUnknownVtbl,
    pub _before_transform: [RawFn; 6],
    pub GetContentTransform: unsafe extern "system" fn(*mut c_void, *mut f32, u32) -> HResult,
    pub SyncContentTransform: unsafe extern "system" fn(*mut c_void, *const f32, u32) -> HResult,
}
#[doc(hidden)] pub struct IDirectManipulationContent;
unsafe impl ComInterface for IDirectManipulationContent {
    type Vtbl = IDirectManipulationContentVtbl;
    const IID: Guid = Guid::from_u128(0xb89962cb_3d89_442b_bb58_5098fa0f9f16);
}

#[repr(C)]
#[doc(hidden)] pub struct IDirectManipulationPrimaryContentVtbl {
    pub base: IUnknownVtbl,
    pub _before_zoom: [RawFn; 4],
    pub SetZoomBoundaries: unsafe extern "system" fn(*mut c_void, f32, f32) -> HResult,
    pub _tail: [RawFn; 4],
}
#[doc(hidden)] pub struct IDirectManipulationPrimaryContent;
unsafe impl ComInterface for IDirectManipulationPrimaryContent {
    type Vtbl = IDirectManipulationPrimaryContentVtbl;
    const IID: Guid = Guid::from_u128(0xc12851e4_1698_4625_b9b1_7ca3ec18630b);
}

#[repr(C)]
#[doc(hidden)] pub struct IDirectManipulationViewportEventHandlerVtbl {
    pub base: IUnknownVtbl,
    pub OnViewportStatusChanged:
        unsafe extern "system" fn(*mut c_void, *mut c_void, i32, i32) -> HResult,
    pub OnViewportUpdated: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub OnContentUpdated:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HResult,
}
#[doc(hidden)] pub struct IDirectManipulationViewportEventHandler;
unsafe impl ComInterface for IDirectManipulationViewportEventHandler {
    type Vtbl = IDirectManipulationViewportEventHandlerVtbl;
    const IID: Guid = Guid::from_u128(0x952121da_d69f_45f9_b0f9_f23944321a6d);
}

#[repr(C)]
#[doc(hidden)] pub struct IDirectManipulationInteractionEventHandlerVtbl {
    pub base: IUnknownVtbl,
    pub OnInteraction: unsafe extern "system" fn(*mut c_void, *mut c_void, i32) -> HResult,
}
#[doc(hidden)] pub struct IDirectManipulationInteractionEventHandler;
unsafe impl ComInterface for IDirectManipulationInteractionEventHandler {
    type Vtbl = IDirectManipulationInteractionEventHandlerVtbl;
    const IID: Guid = Guid::from_u128(0xe43f45b8_42b4_403e_b1f2_273b8f510830);
}

const _: () = {
    const P: usize = size_of::<usize>();
    assert!(size_of::<IDirectManipulationManagerVtbl>() == 10 * P);
    assert!(offset_of!(IDirectManipulationManagerVtbl, GetUpdateManager) == 7 * P);
    assert!(offset_of!(IDirectManipulationManagerVtbl, CreateViewport) == 8 * P);
    assert!(size_of::<IDirectManipulationUpdateManagerVtbl>() == 6 * P);
    assert!(offset_of!(IDirectManipulationUpdateManagerVtbl, Update) == 5 * P);
    assert!(size_of::<IDirectManipulationViewportVtbl>() == 31 * P);
    assert!(offset_of!(IDirectManipulationViewportVtbl, SetViewportRect) == 12 * P);
    assert!(offset_of!(IDirectManipulationViewportVtbl, ZoomToRect) == 13 * P);
    assert!(offset_of!(IDirectManipulationViewportVtbl, GetPrimaryContent) == 16 * P);
    assert!(offset_of!(IDirectManipulationViewportVtbl, SetViewportOptions) == 19 * P);
    assert!(offset_of!(IDirectManipulationViewportVtbl, ActivateConfiguration) == 22 * P);
    assert!(offset_of!(IDirectManipulationViewportVtbl, AddEventHandler) == 25 * P);
    assert!(offset_of!(IDirectManipulationViewportVtbl, RemoveEventHandler) == 26 * P);
    assert!(offset_of!(IDirectManipulationViewportVtbl, Stop) == 29 * P);
    assert!(offset_of!(IDirectManipulationViewportVtbl, Abandon) == 30 * P);
    assert!(size_of::<IDirectManipulationContentVtbl>() == 11 * P);
    assert!(offset_of!(IDirectManipulationContentVtbl, GetContentTransform) == 9 * P);
    assert!(offset_of!(IDirectManipulationContentVtbl, SyncContentTransform) == 10 * P);
    assert!(size_of::<IDirectManipulationPrimaryContentVtbl>() == 12 * P);
    assert!(offset_of!(IDirectManipulationPrimaryContentVtbl, SetZoomBoundaries) == 7 * P);
    assert!(size_of::<IDirectManipulationViewportEventHandlerVtbl>() == 6 * P);
    assert!(offset_of!(IDirectManipulationViewportEventHandlerVtbl, OnContentUpdated) == 5 * P);
    assert!(size_of::<IDirectManipulationInteractionEventHandlerVtbl>() == 4 * P);
    assert!(offset_of!(IDirectManipulationInteractionEventHandlerVtbl, OnInteraction) == 3 * P);
};
