//! First-party WinRT `Windows.UI.ViewManagement.UISettings` wrapper (`IUISettings`..`IUISettings5`).

#![allow(non_snake_case, dead_code)]

use core::ffi::c_void;
use core::mem::{offset_of, size_of};

use rune_core::com::winrt::ro_activate_instance;
use rune_core::com::{ComInterface, ComPtr, ComResult, FreeThreaded, Guid, HResult, IInspectableVtbl};

use super::{AgileTypedEventHandler, WinColor};

#[doc(hidden)] pub type RawFn = *const c_void;

#[doc(hidden)] pub const UI_COLOR_TYPE_ACCENT_DARK1: i32 = 4;
#[doc(hidden)] pub const UI_COLOR_TYPE_ACCENT_LIGHT2: i32 = 7;

const IID_TEH_UI_SETTINGS_INSPECTABLE: Guid =
    Guid::from_u128(0x2dbdba9d_20da_519d_9078_09f835bc5bc7);
const IID_TEH_UI_SETTINGS_AUTO_HIDE: Guid =
    Guid::from_u128(0x808aef30_2660_51b0_9c11_f75dd42006b4);

#[repr(C)]
#[doc(hidden)] pub struct IUISettingsVtbl {
    pub base: IInspectableVtbl,
    pub _rest: [RawFn; 13],
}
#[doc(hidden)] pub struct IUISettings;
unsafe impl ComInterface for IUISettings {
    type Vtbl = IUISettingsVtbl;
    const IID: Guid = Guid::from_u128(0x85361600_1c63_4627_bcb1_3a89e0bc9c55);
}
// SAFETY: `Windows.UI.ViewManagement.UISettings` is WinRT `[marshaling_behavior(agile)]`.
unsafe impl FreeThreaded for IUISettings {}

#[repr(C)]
#[doc(hidden)] pub struct IUISettings2Vtbl {
    base: IInspectableVtbl,
    TextScaleFactor: unsafe extern "system" fn(*mut c_void, *mut f64) -> HResult,
    TextScaleFactorChanged: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HResult,
    _remove: RawFn,
}
struct IUISettings2;
unsafe impl ComInterface for IUISettings2 {
    type Vtbl = IUISettings2Vtbl;
    const IID: Guid = Guid::from_u128(0xbad82401_2721_44f9_bb91_2bb228be442f);
}

#[repr(C)]
struct IUISettings3Vtbl {
    base: IInspectableVtbl,
    GetColorValue: unsafe extern "system" fn(*mut c_void, i32, *mut WinColor) -> HResult,
    ColorValuesChanged: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HResult,
    _remove: RawFn,
}
struct IUISettings3;
unsafe impl ComInterface for IUISettings3 {
    type Vtbl = IUISettings3Vtbl;
    const IID: Guid = Guid::from_u128(0x03021be4_5254_4781_8194_5168f7d06d7b);
}

#[cfg(feature = "windows-system-material")]
#[repr(C)]
struct IUISettings4Vtbl {
    base: IInspectableVtbl,
    AdvancedEffectsEnabled: unsafe extern "system" fn(*mut c_void, *mut u8) -> HResult,
    AdvancedEffectsEnabledChanged:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HResult,
    _remove: RawFn,
}
#[cfg(feature = "windows-system-material")]
struct IUISettings4;
#[cfg(feature = "windows-system-material")]
unsafe impl ComInterface for IUISettings4 {
    type Vtbl = IUISettings4Vtbl;
    const IID: Guid = Guid::from_u128(0x52bb3002_919b_4d6b_9b78_8dd66ff4b93b);
}

#[repr(C)]
struct IUISettings5Vtbl {
    base: IInspectableVtbl,
    AutoHideScrollBars: unsafe extern "system" fn(*mut c_void, *mut u8) -> HResult,
    AutoHideScrollBarsChanged:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HResult,
    _remove: RawFn,
}
struct IUISettings5;
unsafe impl ComInterface for IUISettings5 {
    type Vtbl = IUISettings5Vtbl;
    const IID: Guid = Guid::from_u128(0x5349d588_0cb5_5f05_bd34_706b3231f0bd);
}

/// Owned agile WinRT `Windows.UI.ViewManagement.UISettings` instance.
#[repr(transparent)]
#[derive(Clone)]
#[doc(hidden)] pub struct UISettings(ComPtr<IUISettings>);

impl UISettings {
    #[doc(hidden)] pub fn new() -> ComResult<Self> {
        ro_activate_instance::<IUISettings>("Windows.UI.ViewManagement.UISettings").map(Self)
    }

    fn with_sender<F>(iid: Guid, f: F) -> rune_core::com::ComPtr<rune_core::com::IUnknown>
    where
        F: Fn(Option<&UISettings>) + Send + Sync + 'static,
    {
        // SAFETY: Caller supplies the exact parameterized 4-slot `TypedEventHandler` IID for `UISettings`.
        unsafe {
            AgileTypedEventHandler::create(iid, move |sender, _args| {
                let borrowed = ComPtr::<IUISettings>::from_raw_borrowed(&sender)
                    .map(|p| &*(p as *const ComPtr<IUISettings>).cast::<UISettings>());
                f(borrowed);
                Ok(())
            })
        }
    }

    #[doc(hidden)] pub fn text_scale_factor(&self) -> ComResult<f64> {
        let s2: ComPtr<IUISettings2> = self.0.cast()?;
        let mut out = 0.0f64;
        unsafe { (s2.vtbl().TextScaleFactor)(s2.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    #[doc(hidden)] pub fn text_scale_factor_changed(
        &self,
        f: impl Fn(Option<&UISettings>) + Send + Sync + 'static,
    ) -> ComResult<i64> {
        let s2: ComPtr<IUISettings2> = self.0.cast()?;
        let handler = Self::with_sender(IID_TEH_UI_SETTINGS_INSPECTABLE, f);
        let mut token = 0i64;
        unsafe { (s2.vtbl().TextScaleFactorChanged)(s2.as_raw(), handler.as_raw(), &mut token) }.ok()?;
        Ok(token)
    }

    #[doc(hidden)] pub fn get_color_value(&self, color_type: i32) -> ComResult<WinColor> {
        let s3: ComPtr<IUISettings3> = self.0.cast()?;
        let mut out = WinColor::default();
        unsafe { (s3.vtbl().GetColorValue)(s3.as_raw(), color_type, &mut out) }.ok()?;
        Ok(out)
    }

    #[doc(hidden)] pub fn color_values_changed(
        &self,
        f: impl Fn(Option<&UISettings>) + Send + Sync + 'static,
    ) -> ComResult<i64> {
        let s3: ComPtr<IUISettings3> = self.0.cast()?;
        let handler = Self::with_sender(IID_TEH_UI_SETTINGS_INSPECTABLE, f);
        let mut token = 0i64;
        unsafe { (s3.vtbl().ColorValuesChanged)(s3.as_raw(), handler.as_raw(), &mut token) }.ok()?;
        Ok(token)
    }

    #[cfg(feature = "windows-system-material")]
    #[doc(hidden)] pub fn advanced_effects_enabled(&self) -> ComResult<bool> {
        let s4: ComPtr<IUISettings4> = self.0.cast()?;
        let mut out = 0u8;
        unsafe { (s4.vtbl().AdvancedEffectsEnabled)(s4.as_raw(), &mut out) }.ok()?;
        Ok(out != 0)
    }

    #[cfg(feature = "windows-system-material")]
    #[doc(hidden)] pub fn advanced_effects_enabled_changed(
        &self,
        f: impl Fn(Option<&UISettings>) + Send + Sync + 'static,
    ) -> ComResult<i64> {
        let s4: ComPtr<IUISettings4> = self.0.cast()?;
        let handler = Self::with_sender(IID_TEH_UI_SETTINGS_INSPECTABLE, f);
        let mut token = 0i64;
        unsafe { (s4.vtbl().AdvancedEffectsEnabledChanged)(s4.as_raw(), handler.as_raw(), &mut token) }
            .ok()?;
        Ok(token)
    }

    #[doc(hidden)] pub fn auto_hide_scroll_bars(&self) -> ComResult<bool> {
        let s5: ComPtr<IUISettings5> = self.0.cast()?;
        let mut out = 0u8;
        unsafe { (s5.vtbl().AutoHideScrollBars)(s5.as_raw(), &mut out) }.ok()?;
        Ok(out != 0)
    }

    #[doc(hidden)] pub fn auto_hide_scroll_bars_changed(
        &self,
        f: impl Fn(Option<&UISettings>) + Send + Sync + 'static,
    ) -> ComResult<i64> {
        let s5: ComPtr<IUISettings5> = self.0.cast()?;
        let handler = Self::with_sender(IID_TEH_UI_SETTINGS_AUTO_HIDE, f);
        let mut token = 0i64;
        unsafe { (s5.vtbl().AutoHideScrollBarsChanged)(s5.as_raw(), handler.as_raw(), &mut token) }
            .ok()?;
        Ok(token)
    }
}

const _: () = {
    const P: usize = size_of::<usize>();
    assert!(size_of::<IUISettingsVtbl>() == 19 * P);
    assert!(size_of::<IUISettings2Vtbl>() == 9 * P);
    assert!(offset_of!(IUISettings2Vtbl, TextScaleFactor) == 6 * P);
    assert!(size_of::<IUISettings3Vtbl>() == 9 * P);
    assert!(offset_of!(IUISettings3Vtbl, GetColorValue) == 6 * P);
    #[cfg(feature = "windows-system-material")]
    {
        assert!(size_of::<IUISettings4Vtbl>() == 9 * P);
        assert!(offset_of!(IUISettings4Vtbl, AdvancedEffectsEnabled) == 6 * P);
    }
    assert!(size_of::<IUISettings5Vtbl>() == 9 * P);
    assert!(offset_of!(IUISettings5Vtbl, AutoHideScrollBars) == 6 * P);
};
