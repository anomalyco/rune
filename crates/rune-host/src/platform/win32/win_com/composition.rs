//! First-party WinRT vtables and helpers for `Windows.UI.Composition`,
//! `Windows.UI.Composition.Desktop`, `Windows.System.DispatcherQueue`, and `IClosable`.
//!
//! Only `ICompositionCapabilities` implements `FreeThreaded` (WinRT `[marshaling_behavior(agile)]`);
//! compositor/visual/target/brush/clip/controller handles are thread-affine and remain `!Send`.

#![allow(non_snake_case, dead_code)]

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;

use rune_core::com::winrt::{ro_activate_instance, ro_get_activation_factory, with_hstring_ref};
use rune_core::com::{
    ComInterface, ComPtr, ComResult, FreeThreaded, Guid, HResult, IInspectable, IInspectableVtbl,
    IUnknownVtbl,
};
use rune_win32::Win32::Foundation::HWND;
use rune_win32::core::BOOL;

use super::{AgileTypedEventHandler, WinColor, take_out_ptr};

#[doc(hidden)] pub type RawFn = *const c_void;

#[doc(hidden)] pub const LOAD_STATUS_SUCCESS: i32 = 0;
#[doc(hidden)] pub const LOAD_STATUS_PENDING: i32 = 2;

const IID_TEH_COMP_CAPS_INSPECTABLE: Guid =
    Guid::from_u128(0x6e8cc6f4_6cf5_5994_9447_726171236ea8);

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
#[doc(hidden)] pub struct Vector2 {
    #[doc(hidden)] pub x: f32,
    #[doc(hidden)] pub y: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
#[doc(hidden)] pub struct Vector3 {
    #[doc(hidden)] pub x: f32,
    #[doc(hidden)] pub y: f32,
    #[doc(hidden)] pub z: f32,
}

// ── IClosable, Capabilities & DispatcherQueue ─────────────────────────────────────────────────────

#[repr(C)]
#[doc(hidden)] pub struct IClosableVtbl {
    pub base: IInspectableVtbl,
    pub Close: unsafe extern "system" fn(*mut c_void) -> HResult,
}
#[doc(hidden)] pub struct IClosable;
unsafe impl ComInterface for IClosable {
    type Vtbl = IClosableVtbl;
    const IID: Guid = Guid::from_u128(0x30d5a829_7fa4_4026_83bb_d75bae4ea99e);
}

#[doc(hidden)] pub fn close_closable<I: ComInterface>(obj: &ComPtr<I>) -> ComResult<()> {
    let closable: ComPtr<IClosable> = obj.cast()?;
    unsafe { (closable.vtbl().Close)(closable.as_raw()) }.ok()
}

#[repr(C)]
#[doc(hidden)] pub struct ICompositionCapabilitiesStaticsVtbl {
    pub base: IInspectableVtbl,
    pub GetForCurrentView: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
}
#[doc(hidden)] pub struct ICompositionCapabilitiesStatics;
unsafe impl ComInterface for ICompositionCapabilitiesStatics {
    type Vtbl = ICompositionCapabilitiesStaticsVtbl;
    const IID: Guid = Guid::from_u128(0xf7b7a86e_6416_49e5_8ddf_afe949e20562);
}

#[repr(C)]
#[doc(hidden)] pub struct ICompositionCapabilitiesVtbl {
    pub base: IInspectableVtbl,
    pub AreEffectsSupported: unsafe extern "system" fn(*mut c_void, *mut u8) -> HResult,
    pub AreEffectsFast: unsafe extern "system" fn(*mut c_void, *mut u8) -> HResult,
    pub Changed: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HResult,
    pub _remove_changed: RawFn,
}
#[doc(hidden)] pub struct ICompositionCapabilities;
unsafe impl ComInterface for ICompositionCapabilities {
    type Vtbl = ICompositionCapabilitiesVtbl;
    const IID: Guid = Guid::from_u128(0x8253353e_b517_48bc_b1e8_4b3561a2e181);
}
// SAFETY: `Windows.UI.Composition.CompositionCapabilities` is WinRT `[marshaling_behavior(agile)]`.
unsafe impl FreeThreaded for ICompositionCapabilities {}

#[doc(hidden)] pub fn composition_capabilities_for_current_view() -> ComResult<ComPtr<ICompositionCapabilities>> {
    let statics: ComPtr<ICompositionCapabilitiesStatics> =
        ro_get_activation_factory("Windows.UI.Composition.CompositionCapabilities")?;
    let mut out = ptr::null_mut();
    let hr = unsafe { (statics.vtbl().GetForCurrentView)(statics.as_raw(), &mut out) };
    unsafe { take_out_ptr(hr, out) }
}

#[doc(hidden)] pub fn caps_are_effects_supported(caps: &ComPtr<ICompositionCapabilities>) -> ComResult<bool> {
    let mut out = 0u8;
    unsafe { (caps.vtbl().AreEffectsSupported)(caps.as_raw(), &mut out) }.ok()?;
    Ok(out != 0)
}

#[doc(hidden)] pub fn caps_are_effects_fast(caps: &ComPtr<ICompositionCapabilities>) -> ComResult<bool> {
    let mut out = 0u8;
    unsafe { (caps.vtbl().AreEffectsFast)(caps.as_raw(), &mut out) }.ok()?;
    Ok(out != 0)
}

#[doc(hidden)] pub fn caps_changed<F>(caps: &ComPtr<ICompositionCapabilities>, f: F) -> ComResult<i64>
where
    F: Fn(Option<&ComPtr<ICompositionCapabilities>>) + Send + Sync + 'static,
{
    let handler = unsafe {
        AgileTypedEventHandler::create(IID_TEH_COMP_CAPS_INSPECTABLE, move |sender, _args| {
            let borrowed = ComPtr::<ICompositionCapabilities>::from_raw_borrowed(&sender);
            f(borrowed);
            Ok(())
        })
    };
    let mut token = 0i64;
    unsafe { (caps.vtbl().Changed)(caps.as_raw(), handler.as_raw(), &mut token) }.ok()?;
    Ok(token)
}

#[repr(C)]
#[doc(hidden)] pub struct IDispatcherQueueStaticsVtbl {
    pub base: IInspectableVtbl,
    pub GetForCurrentThread: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
}
#[doc(hidden)] pub struct IDispatcherQueueStatics;
unsafe impl ComInterface for IDispatcherQueueStatics {
    type Vtbl = IDispatcherQueueStaticsVtbl;
    const IID: Guid = Guid::from_u128(0xa96d83d7_9371_4517_9245_d0824ac12c74);
}

#[repr(C)]
#[doc(hidden)] pub struct IDispatcherQueueControllerVtbl {
    pub base: IInspectableVtbl,
    pub _rest: [RawFn; 2],
}
#[doc(hidden)] pub struct IDispatcherQueueController;
unsafe impl ComInterface for IDispatcherQueueController {
    type Vtbl = IDispatcherQueueControllerVtbl;
    const IID: Guid = Guid::from_u128(0x22f34e66_50db_4e36_a98d_61c01b384d20);
}

#[doc(hidden)] pub fn has_dispatcher_queue_for_current_thread() -> bool {
    let Ok(statics) = ro_get_activation_factory::<IDispatcherQueueStatics>(
        "Windows.System.DispatcherQueue",
    ) else {
        return false;
    };
    let mut out = ptr::null_mut();
    let hr = unsafe { (statics.vtbl().GetForCurrentThread)(statics.as_raw(), &mut out) };
    // `GetForCurrentThread` returns `S_OK` with `null` when absent; drop any owned ref immediately.
    unsafe { take_out_ptr::<IInspectable>(hr, out) }.is_ok()
}

// ── Compositor & Desktop Interop ──────────────────────────────────────────────────────────────────

#[repr(C)]
#[doc(hidden)] pub struct ICompositorVtbl {
    pub base: IInspectableVtbl,
    pub _before_color_brush: [RawFn; 2],
    pub CreateColorBrushWithColor:
        unsafe extern "system" fn(*mut c_void, WinColor, *mut *mut c_void) -> HResult,
    pub CreateContainerVisual: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub _cubic_bezier: RawFn,
    pub CreateEffectFactory:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HResult,
    pub _before_sprite: [RawFn; 10],
    pub CreateSpriteVisual: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub _tail: [RawFn; 7],
}
#[doc(hidden)] pub struct ICompositor;
unsafe impl ComInterface for ICompositor {
    type Vtbl = ICompositorVtbl;
    const IID: Guid = Guid::from_u128(0xb403ca50_7f8c_4e83_985f_cc45060036d8);
}

#[repr(C)]
#[doc(hidden)] pub struct ICompositor3Vtbl {
    pub base: IInspectableVtbl,
    pub CreateHostBackdropBrush: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
}
#[doc(hidden)] pub struct ICompositor3;
unsafe impl ComInterface for ICompositor3 {
    type Vtbl = ICompositor3Vtbl;
    const IID: Guid = Guid::from_u128(0xc9dd8ef0_6eb1_4e3c_a658_675d9c64d4ab);
}

#[repr(C)]
#[doc(hidden)] pub struct ICompositor5Vtbl {
    pub base: IInspectableVtbl,
    pub _before_rrg: [RawFn; 14],
    pub CreateRoundedRectangleGeometry:
        unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub _before_commit: [RawFn; 4],
    pub RequestCommitAsync: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
}
#[doc(hidden)] pub struct ICompositor5;
unsafe impl ComInterface for ICompositor5 {
    type Vtbl = ICompositor5Vtbl;
    const IID: Guid = Guid::from_u128(0x48ea31ad_7fcd_4076_a79c_90cc4b852c9b);
}

#[repr(C)]
#[doc(hidden)] pub struct ICompositor6Vtbl {
    pub base: IInspectableVtbl,
    pub _create_gc: RawFn,
    pub CreateGeometricClipWithGeometry:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HResult,
    pub _tail: [RawFn; 3],
}
#[doc(hidden)] pub struct ICompositor6;
unsafe impl ComInterface for ICompositor6 {
    type Vtbl = ICompositor6Vtbl;
    const IID: Guid = Guid::from_u128(0x7a38b2bd_cec8_4eeb_830f_d8d07aedebc3);
}

#[repr(C)]
#[doc(hidden)] pub struct ICompositor7Vtbl {
    pub base: IInspectableVtbl,
    pub _before_rc: [RawFn; 4],
    pub CreateRectangleClipWithSidesAndRadius: unsafe extern "system" fn(
        *mut c_void,
        f32,
        f32,
        f32,
        f32,
        Vector2,
        Vector2,
        Vector2,
        Vector2,
        *mut *mut c_void,
    ) -> HResult,
}
#[doc(hidden)] pub struct ICompositor7;
unsafe impl ComInterface for ICompositor7 {
    type Vtbl = ICompositor7Vtbl;
    const IID: Guid = Guid::from_u128(0xd3483fad_9a12_53ba_bfc8_88b7ff7977c6);
}

#[repr(C)]
#[doc(hidden)] pub struct ICompositorDesktopInteropVtbl {
    pub base: IUnknownVtbl,
    pub CreateDesktopWindowTarget:
        unsafe extern "system" fn(*mut c_void, HWND, BOOL, *mut *mut c_void) -> HResult,
    pub _ensure_on_thread: RawFn,
}
#[doc(hidden)] pub struct ICompositorDesktopInterop;
unsafe impl ComInterface for ICompositorDesktopInterop {
    type Vtbl = ICompositorDesktopInteropVtbl;
    const IID: Guid = Guid::from_u128(0x29e691fa_4567_4dca_b319_d0f207eb6807);
}

#[repr(C)]
#[doc(hidden)] pub struct IDesktopWindowTargetVtbl {
    pub base: IInspectableVtbl,
    pub _is_topmost: RawFn,
}
#[doc(hidden)] pub struct IDesktopWindowTarget;
unsafe impl ComInterface for IDesktopWindowTarget {
    type Vtbl = IDesktopWindowTargetVtbl;
    const IID: Guid = Guid::from_u128(0x6329d6ca_3366_490e_9db3_25312929ac51);
}

#[repr(C)]
#[doc(hidden)] pub struct ICompositionTargetVtbl {
    pub base: IInspectableVtbl,
    pub _root: RawFn,
    pub SetRoot: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
}
#[doc(hidden)] pub struct ICompositionTarget;
unsafe impl ComInterface for ICompositionTarget {
    type Vtbl = ICompositionTargetVtbl;
    const IID: Guid = Guid::from_u128(0xa1bea8ba_d726_4663_8129_6b5e7927ffa6);
}

// ── Visuals, Brushes & Clips ──────────────────────────────────────────────────────────────────────

#[repr(C)]
#[doc(hidden)] pub struct IVisualVtbl {
    pub base: IInspectableVtbl,
    pub _before_clip: [RawFn; 9],
    pub SetClip: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub _before_vis: [RawFn; 3],
    pub SetIsVisible: unsafe extern "system" fn(*mut c_void, u8) -> HResult,
    pub _offset: RawFn,
    pub SetOffset: unsafe extern "system" fn(*mut c_void, Vector3) -> HResult,
    pub _opacity: RawFn,
    pub SetOpacity: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
    pub _before_size: [RawFn; 12],
    pub SetSize: unsafe extern "system" fn(*mut c_void, Vector2) -> HResult,
    pub _tail: [RawFn; 2],
}
#[doc(hidden)] pub struct IVisual;
unsafe impl ComInterface for IVisual {
    type Vtbl = IVisualVtbl;
    const IID: Guid = Guid::from_u128(0x117e202d_a859_4c89_873b_c2aa566788e3);
}

#[repr(C)]
#[doc(hidden)] pub struct IVisual2Vtbl {
    pub base: IInspectableVtbl,
    pub _before_rel: [RawFn; 5],
    pub SetRelativeSizeAdjustment: unsafe extern "system" fn(*mut c_void, Vector2) -> HResult,
}
#[doc(hidden)] pub struct IVisual2;
unsafe impl ComInterface for IVisual2 {
    type Vtbl = IVisual2Vtbl;
    const IID: Guid = Guid::from_u128(0x3052b611_56c3_4c3e_8bf3_f6e1ad473f06);
}

#[repr(C)]
#[doc(hidden)] pub struct IContainerVisualVtbl {
    pub base: IInspectableVtbl,
    pub Children: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
}
#[doc(hidden)] pub struct IContainerVisual;
unsafe impl ComInterface for IContainerVisual {
    type Vtbl = IContainerVisualVtbl;
    const IID: Guid = Guid::from_u128(0x02f6bc74_ed20_4773_afe6_d49b4a93db32);
}

#[repr(C)]
#[doc(hidden)] pub struct ISpriteVisualVtbl {
    pub base: IInspectableVtbl,
    pub _brush: RawFn,
    pub SetBrush: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
}
#[doc(hidden)] pub struct ISpriteVisual;
unsafe impl ComInterface for ISpriteVisual {
    type Vtbl = ISpriteVisualVtbl;
    const IID: Guid = Guid::from_u128(0x08e05581_1ad1_4f97_9757_402d76e4233b);
}

#[repr(C)]
#[doc(hidden)] pub struct IVisualCollectionVtbl {
    pub base: IInspectableVtbl,
    pub _count: RawFn,
    pub _insert_above: RawFn,
    pub _insert_at_bottom: RawFn,
    pub InsertAtTop: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub _insert_below: RawFn,
    pub Remove: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub _remove_all: RawFn,
}
#[doc(hidden)] pub struct IVisualCollection;
unsafe impl ComInterface for IVisualCollection {
    type Vtbl = IVisualCollectionVtbl;
    const IID: Guid = Guid::from_u128(0x8b745505_fd3e_4a98_84a8_e949468c6bcb);
}

#[doc(hidden)] pub struct ICompositionBrush;
unsafe impl ComInterface for ICompositionBrush {
    type Vtbl = IInspectableVtbl;
    const IID: Guid = Guid::from_u128(0xab0d7608_30c0_40e9_b568_b60a6bd1fb46);
}

#[repr(C)]
#[doc(hidden)] pub struct ICompositionColorBrushVtbl {
    pub base: IInspectableVtbl,
    pub _color: RawFn,
    pub SetColor: unsafe extern "system" fn(*mut c_void, WinColor) -> HResult,
}
#[doc(hidden)] pub struct ICompositionColorBrush;
unsafe impl ComInterface for ICompositionColorBrush {
    type Vtbl = ICompositionColorBrushVtbl;
    const IID: Guid = Guid::from_u128(0x2b264c5e_bf35_4831_8642_cf70c20fff2f);
}

#[doc(hidden)] pub struct ICompositionBackdropBrush;
unsafe impl ComInterface for ICompositionBackdropBrush {
    type Vtbl = IInspectableVtbl;
    const IID: Guid = Guid::from_u128(0xc5acae58_3898_499e_8d7f_224e91286a5d);
}

#[repr(C)]
#[doc(hidden)] pub struct ICompositionEffectBrushVtbl {
    pub base: IInspectableVtbl,
    pub _get: RawFn,
    pub SetSourceParameter:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HResult,
}
#[doc(hidden)] pub struct ICompositionEffectBrush;
unsafe impl ComInterface for ICompositionEffectBrush {
    type Vtbl = ICompositionEffectBrushVtbl;
    const IID: Guid = Guid::from_u128(0xbf7f795e_83cc_44bf_a447_3e3c071789ec);
}

#[repr(C)]
#[doc(hidden)] pub struct ICompositionEffectFactoryVtbl {
    pub base: IInspectableVtbl,
    pub CreateBrush: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub ExtendedError: unsafe extern "system" fn(*mut c_void, *mut HResult) -> HResult,
    pub LoadStatus: unsafe extern "system" fn(*mut c_void, *mut i32) -> HResult,
}
#[doc(hidden)] pub struct ICompositionEffectFactory;
unsafe impl ComInterface for ICompositionEffectFactory {
    type Vtbl = ICompositionEffectFactoryVtbl;
    const IID: Guid = Guid::from_u128(0xbe5624af_ba7e_4510_9850_41c0b4ff74df);
}

#[repr(C)]
#[doc(hidden)] pub struct ICompositionEffectSourceParameterFactoryVtbl {
    pub base: IInspectableVtbl,
    pub Create: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HResult,
}
#[doc(hidden)] pub struct ICompositionEffectSourceParameterFactory;
unsafe impl ComInterface for ICompositionEffectSourceParameterFactory {
    type Vtbl = ICompositionEffectSourceParameterFactoryVtbl;
    const IID: Guid = Guid::from_u128(0xb3d9f276_aba3_4724_acf3_d0397464db1c);
}

#[doc(hidden)] pub struct ICompositionClip;
unsafe impl ComInterface for ICompositionClip {
    type Vtbl = IInspectableVtbl;
    const IID: Guid = Guid::from_u128(0x1ccd2a52_cfc7_4ace_9983_146bb8eb6a3c);
}

#[repr(C)]
#[doc(hidden)] pub struct IRectangleClipVtbl {
    pub base: IInspectableVtbl,
    pub _bottom: RawFn,
    pub SetBottom: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
    pub _blr: RawFn,
    pub SetBottomLeftRadius: unsafe extern "system" fn(*mut c_void, Vector2) -> HResult,
    pub _brr: RawFn,
    pub SetBottomRightRadius: unsafe extern "system" fn(*mut c_void, Vector2) -> HResult,
    pub _left: RawFn,
    pub SetLeft: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
    pub _right: RawFn,
    pub SetRight: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
    pub _top: RawFn,
    pub SetTop: unsafe extern "system" fn(*mut c_void, f32) -> HResult,
    pub _tlr: RawFn,
    pub SetTopLeftRadius: unsafe extern "system" fn(*mut c_void, Vector2) -> HResult,
    pub _trr: RawFn,
    pub SetTopRightRadius: unsafe extern "system" fn(*mut c_void, Vector2) -> HResult,
}
#[doc(hidden)] pub struct IRectangleClip;
unsafe impl ComInterface for IRectangleClip {
    type Vtbl = IRectangleClipVtbl;
    const IID: Guid = Guid::from_u128(0xb3e7549e_00b4_5b53_8be8_353f6c433101);
}

#[repr(C)]
#[doc(hidden)] pub struct ICompositionGeometricClipVtbl {
    pub base: IInspectableVtbl,
    pub _rest: [RawFn; 4],
}
#[doc(hidden)] pub struct ICompositionGeometricClip;
unsafe impl ComInterface for ICompositionGeometricClip {
    type Vtbl = ICompositionGeometricClipVtbl;
    const IID: Guid = Guid::from_u128(0xc840b581_81c9_4444_a2c1_ccaece3a50e5);
}

#[repr(C)]
#[doc(hidden)] pub struct ICompositionGeometryVtbl {
    pub base: IInspectableVtbl,
    pub _rest: [RawFn; 6],
}
#[doc(hidden)] pub struct ICompositionGeometry;
unsafe impl ComInterface for ICompositionGeometry {
    type Vtbl = ICompositionGeometryVtbl;
    const IID: Guid = Guid::from_u128(0xe985217c_6a17_4207_abd8_5fd3dd612a9d);
}

#[repr(C)]
#[doc(hidden)] pub struct ICompositionRoundedRectangleGeometryVtbl {
    pub base: IInspectableVtbl,
    pub _corner_radius: RawFn,
    pub SetCornerRadius: unsafe extern "system" fn(*mut c_void, Vector2) -> HResult,
    pub _offset: RawFn,
    pub SetOffset: unsafe extern "system" fn(*mut c_void, Vector2) -> HResult,
    pub _size: RawFn,
    pub SetSize: unsafe extern "system" fn(*mut c_void, Vector2) -> HResult,
}
#[doc(hidden)] pub struct ICompositionRoundedRectangleGeometry;
unsafe impl ComInterface for ICompositionRoundedRectangleGeometry {
    type Vtbl = ICompositionRoundedRectangleGeometryVtbl;
    const IID: Guid = Guid::from_u128(0x8770c822_1d50_4b8b_b013_7c9a0e46935f);
}

// ── Compositor Helpers ────────────────────────────────────────────────────────────────────────────

#[doc(hidden)] pub fn new_compositor() -> ComResult<ComPtr<ICompositor>> {
    ro_activate_instance("Windows.UI.Composition.Compositor")
}

#[doc(hidden)] pub fn create_host_backdrop_brush(
    c: &ComPtr<ICompositor>,
) -> ComResult<ComPtr<ICompositionBackdropBrush>> {
    let c3: ComPtr<ICompositor3> = c.cast()?;
    let mut out = ptr::null_mut();
    unsafe { take_out_ptr((c3.vtbl().CreateHostBackdropBrush)(c3.as_raw(), &mut out), out) }
}

#[doc(hidden)] pub fn create_effect_source_param(name: &str) -> ComResult<ComPtr<IInspectable>> {
    let f: ComPtr<ICompositionEffectSourceParameterFactory> =
        ro_get_activation_factory("Windows.UI.Composition.CompositionEffectSourceParameter")?;
    with_hstring_ref(name, |h| {
        let mut out = ptr::null_mut();
        unsafe { take_out_ptr((f.vtbl().Create)(f.as_raw(), h, &mut out), out) }
    })
}

#[doc(hidden)] pub fn set_effect_source_param<B: ComInterface>(
    brush: &ComPtr<ICompositionEffectBrush>,
    name: &str,
    source: &ComPtr<B>,
) -> ComResult<()> {
    let base: ComPtr<ICompositionBrush> = source.cast()?;
    with_hstring_ref(name, |h| {
        unsafe { (brush.vtbl().SetSourceParameter)(brush.as_raw(), h, base.as_raw()) }.ok()
    })
}

#[doc(hidden)] pub fn request_commit_async(c: &ComPtr<ICompositor>) -> ComResult<()> {
    let c5: ComPtr<ICompositor5> = c.cast()?;
    let mut out = ptr::null_mut();
    let _action = unsafe {
        take_out_ptr::<IInspectable>((c5.vtbl().RequestCommitAsync)(c5.as_raw(), &mut out), out)?
    };
    Ok(())
}

const _: () = {
    const P: usize = size_of::<usize>();
    assert!(size_of::<Vector2>() == 8 && offset_of!(Vector2, y) == 4);
    assert!(size_of::<Vector3>() == 12 && offset_of!(Vector3, y) == 4 && offset_of!(Vector3, z) == 8);
    assert!(size_of::<IClosableVtbl>() == 7 * P);
    assert!(size_of::<ICompositionCapabilitiesStaticsVtbl>() == 7 * P);
    assert!(size_of::<ICompositionCapabilitiesVtbl>() == 10 * P);
    assert!(size_of::<IDispatcherQueueStaticsVtbl>() == 7 * P);
    assert!(size_of::<IDispatcherQueueControllerVtbl>() == 8 * P);
    assert!(size_of::<ICompositorVtbl>() == 30 * P);
    assert!(offset_of!(ICompositorVtbl, CreateColorBrushWithColor) == 8 * P);
    assert!(offset_of!(ICompositorVtbl, CreateContainerVisual) == 9 * P);
    assert!(offset_of!(ICompositorVtbl, CreateEffectFactory) == 11 * P);
    assert!(offset_of!(ICompositorVtbl, CreateSpriteVisual) == 22 * P);
    assert!(size_of::<ICompositor3Vtbl>() == 7 * P);
    assert!(size_of::<ICompositor5Vtbl>() == 26 * P);
    assert!(offset_of!(ICompositor5Vtbl, CreateRoundedRectangleGeometry) == 20 * P);
    assert!(offset_of!(ICompositor5Vtbl, RequestCommitAsync) == 25 * P);
    assert!(size_of::<ICompositor6Vtbl>() == 11 * P);
    assert!(offset_of!(ICompositor6Vtbl, CreateGeometricClipWithGeometry) == 7 * P);
    assert!(size_of::<ICompositor7Vtbl>() == 11 * P);
    assert!(offset_of!(ICompositor7Vtbl, CreateRectangleClipWithSidesAndRadius) == 10 * P);
    assert!(size_of::<ICompositorDesktopInteropVtbl>() == 5 * P);
    assert!(size_of::<IDesktopWindowTargetVtbl>() == 7 * P);
    assert!(size_of::<ICompositionTargetVtbl>() == 8 * P);
    assert!(offset_of!(ICompositionTargetVtbl, SetRoot) == 7 * P);
    assert!(size_of::<IVisualVtbl>() == 39 * P);
    assert!(offset_of!(IVisualVtbl, SetClip) == 15 * P);
    assert!(offset_of!(IVisualVtbl, SetIsVisible) == 19 * P);
    assert!(offset_of!(IVisualVtbl, SetOffset) == 21 * P);
    assert!(offset_of!(IVisualVtbl, SetOpacity) == 23 * P);
    assert!(offset_of!(IVisualVtbl, SetSize) == 36 * P);
    assert!(size_of::<IVisual2Vtbl>() == 12 * P);
    assert!(offset_of!(IVisual2Vtbl, SetRelativeSizeAdjustment) == 11 * P);
    assert!(size_of::<IContainerVisualVtbl>() == 7 * P);
    assert!(size_of::<ISpriteVisualVtbl>() == 8 * P);
    assert!(offset_of!(ISpriteVisualVtbl, SetBrush) == 7 * P);
    assert!(size_of::<IVisualCollectionVtbl>() == 13 * P);
    assert!(offset_of!(IVisualCollectionVtbl, InsertAtTop) == 9 * P);
    assert!(offset_of!(IVisualCollectionVtbl, Remove) == 11 * P);
    assert!(size_of::<ICompositionColorBrushVtbl>() == 8 * P);
    assert!(size_of::<ICompositionEffectBrushVtbl>() == 8 * P);
    assert!(size_of::<ICompositionEffectFactoryVtbl>() == 9 * P);
    assert!(size_of::<ICompositionEffectSourceParameterFactoryVtbl>() == 7 * P);
    assert!(size_of::<IRectangleClipVtbl>() == 22 * P);
    assert!(offset_of!(IRectangleClipVtbl, SetLeft) == 13 * P);
    assert!(offset_of!(IRectangleClipVtbl, SetRight) == 15 * P);
    assert!(offset_of!(IRectangleClipVtbl, SetTop) == 17 * P);
    assert!(offset_of!(IRectangleClipVtbl, SetTopLeftRadius) == 19 * P);
    assert!(offset_of!(IRectangleClipVtbl, SetTopRightRadius) == 21 * P);
    assert!(size_of::<ICompositionGeometricClipVtbl>() == 10 * P);
    assert!(size_of::<ICompositionGeometryVtbl>() == 12 * P);
    assert!(size_of::<ICompositionRoundedRectangleGeometryVtbl>() == 12 * P);
    assert!(offset_of!(ICompositionRoundedRectangleGeometryVtbl, SetCornerRadius) == 7 * P);
    assert!(offset_of!(ICompositionRoundedRectangleGeometryVtbl, SetOffset) == 9 * P);
    assert!(offset_of!(ICompositionRoundedRectangleGeometryVtbl, SetSize) == 11 * P);
};
