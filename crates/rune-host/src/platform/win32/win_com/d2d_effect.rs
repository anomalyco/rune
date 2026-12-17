//! First-party 3-vtable COM server (`IGraphicsEffect`, `IGraphicsEffectSource`,
//! `IGraphicsEffectD2D1Interop`) and `IPropertyValueStatics` helpers for Windows 11 Acrylic
//! effect graphs (`system_material/windows/acrylic.rs`).

#![allow(non_snake_case, dead_code)]

use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::AtomicU32;

use rune_core::com::winrt::{HString, hstring_as_wide, ro_get_activation_factory};
use rune_core::com::{
    ComInterface, ComPtr, ComResult, ComServer, Guid, HResult, IInspectable, IInspectableVtbl,
    IUnknownVtbl, base_from_slot, ffi_guard, iunknown_vtbl_for_slot,
};
use rune_win32::core::{GUID, PCWSTR};

use super::{take_out_ptr, wide_from_raw};

#[doc(hidden)] pub type RawFn = *const c_void;

#[doc(hidden)] pub const CLSID_D2D1_BLEND: Guid = Guid::from_u128(0x81c5b77b_13f8_4cdd_ad20_c890547ac65d);
#[doc(hidden)] pub const CLSID_D2D1_COLOR_MATRIX: Guid =
    Guid::from_u128(0x921f03d6_641c_47df_852d_b4bb6153ae11);
#[doc(hidden)] pub const CLSID_D2D1_FLOOD: Guid = Guid::from_u128(0x61c23c20_ae69_4d8e_94cf_50078df638f2);

#[doc(hidden)] pub const D2D1_FLOOD_PROP_COLOR: u32 = 0;
#[doc(hidden)] pub const D2D1_BLEND_PROP_MODE: u32 = 0;
#[doc(hidden)] pub const D2D1_COLORMATRIX_PROP_COLOR_MATRIX: u32 = 0;
#[doc(hidden)] pub const D2D1_COLORMATRIX_PROP_ALPHA_MODE: u32 = 1;
#[doc(hidden)] pub const D2D1_COLORMATRIX_PROP_CLAMP_OUTPUT: u32 = 2;
#[doc(hidden)] pub const D2D1_COLORMATRIX_ALPHA_MODE_PREMULTIPLIED: u32 = 1;

#[doc(hidden)] pub const GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT: i32 = 1;
#[doc(hidden)] pub const GRAPHICS_EFFECT_PROPERTY_MAPPING_COLORMATRIX_ALPHA_MODE: i32 = 8;
#[doc(hidden)] pub const GRAPHICS_EFFECT_PROPERTY_MAPPING_COLOR_TO_VECTOR4: i32 = 10;

#[repr(C)]
#[doc(hidden)] pub struct IGraphicsEffectVtbl {
    pub base: IInspectableVtbl,
    pub Name: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub SetName: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
}
#[doc(hidden)] pub struct IGraphicsEffect;
unsafe impl ComInterface for IGraphicsEffect {
    type Vtbl = IGraphicsEffectVtbl;
    const IID: Guid = Guid::from_u128(0xcb51c0ce_8fe6_4636_b202_861faa07d8f3);
}

#[doc(hidden)] pub struct IGraphicsEffectSource;
unsafe impl ComInterface for IGraphicsEffectSource {
    type Vtbl = IInspectableVtbl;
    const IID: Guid = Guid::from_u128(0x2d8f9ddc_4339_4eb9_9216_f9deb75658a2);
}

#[repr(C)]
#[doc(hidden)] pub struct IGraphicsEffectD2D1InteropVtbl {
    pub base: IUnknownVtbl,
    pub GetEffectId: unsafe extern "system" fn(*mut c_void, *mut GUID) -> HResult,
    pub GetNamedPropertyMapping:
        unsafe extern "system" fn(*mut c_void, PCWSTR, *mut u32, *mut i32) -> HResult,
    pub GetPropertyCount: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
    pub GetProperty: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
    pub GetSource: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
    pub GetSourceCount: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
}
#[doc(hidden)] pub struct IGraphicsEffectD2D1Interop;
unsafe impl ComInterface for IGraphicsEffectD2D1Interop {
    type Vtbl = IGraphicsEffectD2D1InteropVtbl;
    const IID: Guid = Guid::from_u128(0x2fc57384_a068_44d7_a331_30982fcf7177);
}

#[repr(C)]
#[doc(hidden)] pub struct IPropertyValueStaticsVtbl {
    base: IInspectableVtbl,
    _before_u32: [RawFn; 5],
    CreateUInt32: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
    _before_bool: [RawFn; 5],
    CreateBoolean: unsafe extern "system" fn(*mut c_void, u8, *mut *mut c_void) -> HResult,
    _before_f32_arr: [RawFn; 15],
    CreateSingleArray:
        unsafe extern "system" fn(*mut c_void, u32, *const f32, *mut *mut c_void) -> HResult,
    _after: [RawFn; 11],
}
#[doc(hidden)] pub struct IPropertyValueStatics;
unsafe impl ComInterface for IPropertyValueStatics {
    type Vtbl = IPropertyValueStaticsVtbl;
    const IID: Guid = Guid::from_u128(0x629bdbc8_d932_4ff4_96b9_8d96c5c1e858);
}

#[repr(C)]
#[doc(hidden)] pub struct IPropertyValueVtbl {
    pub base: IInspectableVtbl,
    pub _rest: [RawFn; 39],
}
#[doc(hidden)] pub struct IPropertyValue;
unsafe impl ComInterface for IPropertyValue {
    type Vtbl = IPropertyValueVtbl;
    const IID: Guid = Guid::from_u128(0x4bd682dd_7554_40e9_9a9b_82654ede7e62);
}

#[doc(hidden)] pub fn prop_value_u32(v: u32) -> ComResult<ComPtr<IPropertyValue>> {
    let s: ComPtr<IPropertyValueStatics> = ro_get_activation_factory("Windows.Foundation.PropertyValue")?;
    let mut out = ptr::null_mut();
    let boxed = unsafe { take_out_ptr::<IInspectable>((s.vtbl().CreateUInt32)(s.as_raw(), v, &mut out), out)? };
    boxed.cast()
}

#[doc(hidden)] pub fn prop_value_bool(v: bool) -> ComResult<ComPtr<IPropertyValue>> {
    let s: ComPtr<IPropertyValueStatics> = ro_get_activation_factory("Windows.Foundation.PropertyValue")?;
    let mut out = ptr::null_mut();
    let boxed = unsafe {
        take_out_ptr::<IInspectable>((s.vtbl().CreateBoolean)(s.as_raw(), u8::from(v), &mut out), out)?
    };
    boxed.cast()
}

#[doc(hidden)] pub fn prop_value_f32_array(values: &[f32]) -> ComResult<ComPtr<IPropertyValue>> {
    let s: ComPtr<IPropertyValueStatics> = ro_get_activation_factory("Windows.Foundation.PropertyValue")?;
    let len = u32::try_from(values.len()).map_err(|_| HResult::E_INVALIDARG)?;
    let data = if values.is_empty() { ptr::null() } else { values.as_ptr() };
    let mut out = ptr::null_mut();
    let boxed = unsafe {
        take_out_ptr::<IInspectable>((s.vtbl().CreateSingleArray)(s.as_raw(), len, data, &mut out), out)?
    };
    boxed.cast()
}

#[doc(hidden)] pub struct EffectProp {
    #[doc(hidden)] pub name: &'static str,
    #[doc(hidden)] pub d2d_index: u32,
    #[doc(hidden)] pub mapping: i32,
    #[doc(hidden)] pub value: ComPtr<IPropertyValue>,
}

const fn inspectable_vtbl<T: ComServer, const SLOT: usize>() -> IInspectableVtbl {
    unsafe extern "system" fn get_iids(
        _this: *mut c_void,
        count: *mut u32,
        iids: *mut *mut Guid,
    ) -> HResult {
        if count.is_null() || iids.is_null() {
            return HResult::E_POINTER;
        }
        unsafe {
            *count = 0;
            *iids = ptr::null_mut();
        }
        HResult::S_OK
    }
    unsafe extern "system" fn get_runtime_class_name(
        _this: *mut c_void,
        name: *mut *mut c_void,
    ) -> HResult {
        if name.is_null() {
            return HResult::E_POINTER;
        }
        unsafe { *name = ptr::null_mut() };
        HResult::S_OK
    }
    unsafe extern "system" fn get_trust_level(_this: *mut c_void, level: *mut i32) -> HResult {
        if level.is_null() {
            return HResult::E_POINTER;
        }
        unsafe { *level = 0 };
        HResult::S_OK
    }
    IInspectableVtbl {
        base: iunknown_vtbl_for_slot::<T, SLOT>(),
        GetIids: get_iids,
        GetRuntimeClassName: get_runtime_class_name,
        GetTrustLevel: get_trust_level,
    }
}

/// 3-vtable COM server implementing `IGraphicsEffect` (slot 0), `IGraphicsEffectSource` (slot 1),
/// and `IGraphicsEffectD2D1Interop` (slot 2) on the compositor's UI thread.
#[repr(C)]
#[doc(hidden)] pub struct D2dEffectCom {
    vtbl_effect: *const IGraphicsEffectVtbl,
    vtbl_source: *const IInspectableVtbl,
    vtbl_interop: *const IGraphicsEffectD2D1InteropVtbl,
    refs: AtomicU32,
    name: RefCell<Vec<u16>>,
    effect_id: Guid,
    properties: Vec<EffectProp>,
    sources: Vec<ComPtr<IGraphicsEffectSource>>,
}

// SAFETY: `#[repr(C)]` with 3 contiguous vtable pointers starting at offset 0; heap-allocated via
// `Box::into_raw` with initial refcount 1; `IUnknown` / `IInspectable` map to canonical slot 0.
unsafe impl ComServer for D2dEffectCom {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }
    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        let slots = this.cast::<*const c_void>();
        if *iid == IInspectable::IID || *iid == IGraphicsEffect::IID {
            Some(this.cast())
        } else if *iid == IGraphicsEffectSource::IID {
            Some(unsafe { slots.add(1) }.cast())
        } else if *iid == IGraphicsEffectD2D1Interop::IID {
            Some(unsafe { slots.add(2) }.cast())
        } else {
            None
        }
    }
}

impl D2dEffectCom {
    const VTBL_EFFECT: IGraphicsEffectVtbl = IGraphicsEffectVtbl {
        base: inspectable_vtbl::<Self, 0>(),
        Name: Self::name,
        SetName: Self::set_name,
    };
    const VTBL_SOURCE: IInspectableVtbl = inspectable_vtbl::<Self, 1>();
    const VTBL_INTEROP: IGraphicsEffectD2D1InteropVtbl = IGraphicsEffectD2D1InteropVtbl {
        base: iunknown_vtbl_for_slot::<Self, 2>(),
        GetEffectId: Self::get_effect_id,
        GetNamedPropertyMapping: Self::get_named_property_mapping,
        GetPropertyCount: Self::get_property_count,
        GetProperty: Self::get_property,
        GetSource: Self::get_source,
        GetSourceCount: Self::get_source_count,
    };

    fn alloc(
        name: &str,
        effect_id: Guid,
        properties: Vec<EffectProp>,
        sources: Vec<ComPtr<IGraphicsEffectSource>>,
    ) -> *mut Self {
        Box::into_raw(Box::new(Self {
            vtbl_effect: &Self::VTBL_EFFECT,
            vtbl_source: &Self::VTBL_SOURCE,
            vtbl_interop: &Self::VTBL_INTEROP,
            refs: AtomicU32::new(1),
            name: RefCell::new(name.encode_utf16().collect()),
            effect_id,
            properties,
            sources,
        }))
    }

    #[doc(hidden)] pub fn new_effect(
        name: &str,
        effect_id: Guid,
        properties: Vec<EffectProp>,
        sources: Vec<ComPtr<IGraphicsEffectSource>>,
    ) -> ComPtr<IGraphicsEffect> {
        let raw = Self::alloc(name, effect_id, properties, sources).cast::<c_void>();
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    #[doc(hidden)] pub fn new_source(
        name: &str,
        effect_id: Guid,
        properties: Vec<EffectProp>,
        sources: Vec<ComPtr<IGraphicsEffectSource>>,
    ) -> ComPtr<IGraphicsEffectSource> {
        let raw = unsafe { Self::alloc(name, effect_id, properties, sources).cast::<*const c_void>().add(1) }
            .cast::<c_void>();
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    unsafe extern "system" fn name(this: *mut c_void, out: *mut *mut c_void) -> HResult {
        if out.is_null() {
            return HResult::E_POINTER;
        }
        unsafe { *out = ptr::null_mut() };
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            let wide = base.name.try_borrow().map_err(|_| HResult::E_UNEXPECTED)?;
            let h = HString::from_wide(&wide)?;
            unsafe { *out = h.into_raw() };
            Ok(())
        })
    }

    unsafe extern "system" fn set_name(this: *mut c_void, name: *mut c_void) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            let mut slot = base.name.try_borrow_mut().map_err(|_| HResult::E_UNEXPECTED)?;
            *slot = unsafe { hstring_as_wide(name) }.to_vec();
            Ok(())
        })
    }

    unsafe extern "system" fn get_effect_id(this: *mut c_void, id: *mut GUID) -> HResult {
        if this.is_null() || id.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            let base = unsafe { &*base_from_slot::<Self, 2>(this) };
            unsafe { *id = base.effect_id.to_sys() };
            Ok(())
        })
    }

    unsafe extern "system" fn get_named_property_mapping(
        this: *mut c_void,
        name: PCWSTR,
        index: *mut u32,
        mapping: *mut i32,
    ) -> HResult {
        if this.is_null() || name.is_null() || index.is_null() || mapping.is_null() {
            return HResult::E_INVALIDARG;
        }
        ffi_guard(|| {
            let base = unsafe { &*base_from_slot::<Self, 2>(this) };
            let key = String::from_utf16(unsafe { wide_from_raw(name) })
                .map_err(|_| HResult::E_INVALIDARG)?;
            for prop in &base.properties {
                if prop.name == key {
                    unsafe {
                        *index = prop.d2d_index;
                        *mapping = prop.mapping;
                    }
                    return Ok(());
                }
            }
            Err(HResult::E_INVALIDARG)
        })
    }

    unsafe extern "system" fn get_property_count(this: *mut c_void, count: *mut u32) -> HResult {
        if this.is_null() || count.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            let base = unsafe { &*base_from_slot::<Self, 2>(this) };
            unsafe { *count = base.properties.len() as u32 };
            Ok(())
        })
    }

    unsafe extern "system" fn get_property(
        this: *mut c_void,
        index: u32,
        value: *mut *mut c_void,
    ) -> HResult {
        if value.is_null() {
            return HResult::E_POINTER;
        }
        unsafe { *value = ptr::null_mut() };
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            let base = unsafe { &*base_from_slot::<Self, 2>(this) };
            let prop = base
                .properties
                .iter()
                .find(|p| p.d2d_index == index)
                .ok_or(HResult::E_INVALIDARG)?;
            unsafe { *value = prop.value.clone().into_raw() };
            Ok(())
        })
    }

    unsafe extern "system" fn get_source(
        this: *mut c_void,
        index: u32,
        source: *mut *mut c_void,
    ) -> HResult {
        if source.is_null() {
            return HResult::E_POINTER;
        }
        unsafe { *source = ptr::null_mut() };
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            let base = unsafe { &*base_from_slot::<Self, 2>(this) };
            let src = base.sources.get(index as usize).ok_or(HResult::E_INVALIDARG)?;
            unsafe { *source = src.clone().into_raw() };
            Ok(())
        })
    }

    unsafe extern "system" fn get_source_count(this: *mut c_void, count: *mut u32) -> HResult {
        if this.is_null() || count.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            let base = unsafe { &*base_from_slot::<Self, 2>(this) };
            unsafe { *count = base.sources.len() as u32 };
            Ok(())
        })
    }
}

const _: () = {
    const P: usize = size_of::<usize>();
    assert!(size_of::<IGraphicsEffectVtbl>() == 8 * P);
    assert!(offset_of!(IGraphicsEffectVtbl, Name) == 6 * P);
    assert!(offset_of!(IGraphicsEffectVtbl, SetName) == 7 * P);
    assert!(size_of::<IGraphicsEffectD2D1InteropVtbl>() == 9 * P);
    assert!(offset_of!(IGraphicsEffectD2D1InteropVtbl, GetEffectId) == 3 * P);
    assert!(offset_of!(IGraphicsEffectD2D1InteropVtbl, GetNamedPropertyMapping) == 4 * P);
    assert!(offset_of!(IGraphicsEffectD2D1InteropVtbl, GetPropertyCount) == 5 * P);
    assert!(offset_of!(IGraphicsEffectD2D1InteropVtbl, GetProperty) == 6 * P);
    assert!(offset_of!(IGraphicsEffectD2D1InteropVtbl, GetSource) == 7 * P);
    assert!(offset_of!(IGraphicsEffectD2D1InteropVtbl, GetSourceCount) == 8 * P);
    assert!(size_of::<IPropertyValueStaticsVtbl>() == 45 * P);
    assert!(offset_of!(IPropertyValueStaticsVtbl, CreateUInt32) == 11 * P);
    assert!(offset_of!(IPropertyValueStaticsVtbl, CreateBoolean) == 17 * P);
    assert!(offset_of!(IPropertyValueStaticsVtbl, CreateSingleArray) == 33 * P);
    assert!(size_of::<IPropertyValueVtbl>() == 45 * P);
    assert!(offset_of!(D2dEffectCom, vtbl_effect) == 0);
    assert!(offset_of!(D2dEffectCom, vtbl_source) == P);
    assert!(offset_of!(D2dEffectCom, vtbl_interop) == 2 * P);
};
