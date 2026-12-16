//! First-party `#[repr(C)]` DirectWrite COM interfaces, structs, constants, and System32 loader.
//!
//! Replaces `windows` / `windows-core` across `rune-text` using `rune_core::com` and `windows-sys`.
//! Every IID, slot offset, and calling signature matches the Windows SDK `dwrite*.h` ABI with
//! compile-time vtable slot-count assertions.

#![allow(unsafe_code)]
#![allow(non_snake_case)]
#![allow(non_camel_case_types)]
#![allow(non_upper_case_globals)]
#![allow(dead_code)]

use core::ffi::c_void;
use core::mem::{self, size_of};
use core::ptr;
use std::sync::OnceLock;

use rune_core::com::{ComInterface, ComPtr, Guid, HResult, IUnknownVtbl};
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::HMONITOR;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::core::{BOOL, PCWSTR, PWSTR};

pub(crate) type DWRITE_FACTORY_TYPE = i32;
pub(crate) type DWRITE_FONT_FAMILY_MODEL = i32;
pub(crate) type DWRITE_FONT_WEIGHT = i32;
pub(crate) type DWRITE_FONT_STRETCH = i32;
pub(crate) type DWRITE_FONT_STYLE = i32;
pub(crate) type DWRITE_FONT_SIMULATIONS = i32;
pub(crate) type DWRITE_MEASURING_MODE = i32;
pub(crate) type DWRITE_GRID_FIT_MODE = i32;
pub(crate) type DWRITE_TEXT_ANTIALIAS_MODE = i32;
pub(crate) type DWRITE_TEXTURE_TYPE = i32;
pub(crate) type DWRITE_RENDERING_MODE = i32;
pub(crate) type DWRITE_READING_DIRECTION = i32;
pub(crate) type DWRITE_PIXEL_GEOMETRY = i32;
pub(crate) type DWRITE_FONT_AXIS_TAG = u32;

pub(crate) const DWRITE_FACTORY_TYPE_SHARED: DWRITE_FACTORY_TYPE = 0;
pub(crate) const DWRITE_FONT_FAMILY_MODEL_TYPOGRAPHIC: DWRITE_FONT_FAMILY_MODEL = 0;
pub(crate) const DWRITE_FONT_WEIGHT_NORMAL: DWRITE_FONT_WEIGHT = 400;
pub(crate) const DWRITE_FONT_STRETCH_NORMAL: DWRITE_FONT_STRETCH = 5;
pub(crate) const DWRITE_FONT_STYLE_NORMAL: DWRITE_FONT_STYLE = 0;
pub(crate) const DWRITE_FONT_STYLE_OBLIQUE: DWRITE_FONT_STYLE = 1;
pub(crate) const DWRITE_FONT_SIMULATIONS_NONE: DWRITE_FONT_SIMULATIONS = 0;
pub(crate) const DWRITE_FONT_AXIS_TAG_WEIGHT: DWRITE_FONT_AXIS_TAG = u32::from_le_bytes(*b"wght");
pub(crate) const DWRITE_MEASURING_MODE_NATURAL: DWRITE_MEASURING_MODE = 0;
pub(crate) const DWRITE_GRID_FIT_MODE_ENABLED: DWRITE_GRID_FIT_MODE = 2;
pub(crate) const DWRITE_TEXT_ANTIALIAS_MODE_CLEARTYPE: DWRITE_TEXT_ANTIALIAS_MODE = 0;
pub(crate) const DWRITE_TEXTURE_CLEARTYPE_3x1: DWRITE_TEXTURE_TYPE = 1;
pub(crate) const DWRITE_RENDERING_MODE_NATURAL: DWRITE_RENDERING_MODE = 4;
pub(crate) const DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC: DWRITE_RENDERING_MODE = 5;
pub(crate) const DWRITE_READING_DIRECTION_LEFT_TO_RIGHT: DWRITE_READING_DIRECTION = 0;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct DWRITE_FONT_AXIS_RANGE {
    pub axisTag: DWRITE_FONT_AXIS_TAG,
    pub minValue: f32,
    pub maxValue: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct DWRITE_FONT_AXIS_VALUE {
    pub axisTag: DWRITE_FONT_AXIS_TAG,
    pub value: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct DWRITE_GLYPH_OFFSET {
    pub advanceOffset: f32,
    pub ascenderOffset: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct DWRITE_GLYPH_RUN {
    pub fontFace: *mut c_void,
    pub fontEmSize: f32,
    pub glyphCount: u32,
    pub glyphIndices: *const u16,
    pub glyphAdvances: *const f32,
    pub glyphOffsets: *const DWRITE_GLYPH_OFFSET,
    pub isSideways: BOOL,
    pub bidiLevel: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct DWRITE_MATRIX {
    pub m11: f32,
    pub m12: f32,
    pub m21: f32,
    pub m22: f32,
    pub dx: f32,
    pub dy: f32,
}

macro_rules! com_iface {
    ($name:ident, $vtbl:ident, $iid:expr) => {
        pub(crate) struct $name;
        // SAFETY: `$vtbl` is `#[repr(C)]` with `IUnknownVtbl` at byte offset 0 and matches the
        // Windows SDK DirectWrite vtable layout for `$iid` (verified by slot-count assertions).
        unsafe impl ComInterface for $name {
            type Vtbl = $vtbl;
            const IID: Guid = Guid::from_u128($iid);
        }
    };
}

// --- Factory chain (IDWriteFactory .. IDWriteFactory6) ---

#[repr(C)]
pub(crate) struct IDWriteFactoryVtbl {
    pub base: IUnknownVtbl,
    pub _slots_3_9: [usize; 7],
    pub CreateRenderingParams: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub CreateMonitorRenderingParams:
        unsafe extern "system" fn(*mut c_void, HMONITOR, *mut *mut c_void) -> HResult,
    pub _create_custom_rendering_params: usize,
    pub RegisterFontFileLoader: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub UnregisterFontFileLoader: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub CreateTextFormat: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut c_void, DWRITE_FONT_WEIGHT, DWRITE_FONT_STYLE, DWRITE_FONT_STRETCH, f32, PCWSTR, *mut *mut c_void) -> HResult,
    pub _slots_16_17: [usize; 2],
    pub CreateTextLayout: unsafe extern "system" fn(*mut c_void, PCWSTR, u32, *mut c_void, f32, f32, *mut *mut c_void) -> HResult,
    pub _slots_19_23: [usize; 5],
}
com_iface!(IDWriteFactory, IDWriteFactoryVtbl, 0xb859ee5a_d838_4b5b_a2e8_1adc7d93db48);

#[repr(C)]
pub(crate) struct IDWriteFactory1Vtbl {
    pub base: IDWriteFactoryVtbl,
    pub _slots_24_25: [usize; 2],
}
com_iface!(IDWriteFactory1, IDWriteFactory1Vtbl, 0x30572f99_dac6_41db_a16e_0486307e606a);

#[repr(C)]
pub(crate) struct IDWriteFactory2Vtbl {
    pub base: IDWriteFactory1Vtbl,
    pub GetSystemFontFallback: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub _slots_27_29: [usize; 3],
    pub CreateGlyphRunAnalysis: unsafe extern "system" fn(
        *mut c_void,
        *const DWRITE_GLYPH_RUN,
        *const DWRITE_MATRIX,
        DWRITE_RENDERING_MODE,
        DWRITE_MEASURING_MODE,
        DWRITE_GRID_FIT_MODE,
        DWRITE_TEXT_ANTIALIAS_MODE,
        f32,
        f32,
        *mut *mut c_void,
    ) -> HResult,
}
com_iface!(IDWriteFactory2, IDWriteFactory2Vtbl, 0x0439fc60_ca44_4994_8dee_3a9af7b732ec);

#[repr(C)]
pub(crate) struct IDWriteFactory3Vtbl {
    pub base: IDWriteFactory2Vtbl,
    pub _slots_31_37: [usize; 7],
    pub GetSystemFontCollection:
        unsafe extern "system" fn(*mut c_void, BOOL, *mut *mut c_void, BOOL) -> HResult,
    pub _get_font_download_queue: usize,
}
com_iface!(IDWriteFactory3, IDWriteFactory3Vtbl, 0x9a1b41c3_d3bb_466a_87fc_fe67556a3b65);

#[repr(C)]
pub(crate) struct IDWriteFactory4Vtbl {
    pub base: IDWriteFactory3Vtbl,
    pub _slots_40_42: [usize; 3],
}
com_iface!(IDWriteFactory4, IDWriteFactory4Vtbl, 0x4b0b5bd3_0797_4549_8ac5_fe915cc53856);

#[repr(C)]
pub(crate) struct IDWriteFactory5Vtbl {
    pub base: IDWriteFactory4Vtbl,
    pub _create_font_set_builder5: usize,
    pub CreateInMemoryFontFileLoader:
        unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub _slots_45_47: [usize; 3],
}
com_iface!(IDWriteFactory5, IDWriteFactory5Vtbl, 0x958db99a_be2a_4f09_af7d_65189803d1d3);

#[repr(C)]
pub(crate) struct IDWriteFactory6Vtbl {
    pub base: IDWriteFactory5Vtbl,
    pub _create_font_face_reference6: usize,
    pub CreateFontResource:
        unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut *mut c_void) -> HResult,
    pub _get_system_font_set6: usize,
    pub GetSystemFontCollection: unsafe extern "system" fn(
        *mut c_void,
        BOOL,
        DWRITE_FONT_FAMILY_MODEL,
        *mut *mut c_void,
    ) -> HResult,
    pub _slots_52_54: [usize; 3],
}
com_iface!(IDWriteFactory6, IDWriteFactory6Vtbl, 0xf3744d80_21f7_42eb_b35d_995bc72fc223);

// --- Rendering params ---

#[repr(C)]
pub(crate) struct IDWriteRenderingParamsVtbl {
    pub base: IUnknownVtbl,
    pub _slots_3_5: [usize; 3],
    pub GetPixelGeometry: unsafe extern "system" fn(*mut c_void) -> DWRITE_PIXEL_GEOMETRY,
    pub _get_rendering_mode: usize,
}
com_iface!(IDWriteRenderingParams, IDWriteRenderingParamsVtbl, 0x2f0da53a_2add_47cd_82ee_d9ec34688e75);

// --- Font collections, lists, families ---

#[repr(C)]
pub(crate) struct IDWriteFontCollectionVtbl {
    pub base: IUnknownVtbl,
    pub GetFontFamilyCount: unsafe extern "system" fn(*mut c_void) -> u32,
    pub _get_font_family: usize,
    pub FindFamilyName:
        unsafe extern "system" fn(*mut c_void, PCWSTR, *mut u32, *mut BOOL) -> HResult,
    pub _get_font_from_font_face: usize,
}
com_iface!(IDWriteFontCollection, IDWriteFontCollectionVtbl, 0xa84cee02_3eea_4eee_a827_87c1a02a0fcc);

#[repr(C)]
pub(crate) struct IDWriteFontCollection1Vtbl {
    pub base: IDWriteFontCollectionVtbl,
    pub _get_font_set: usize,
    pub GetFontFamily: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
}
com_iface!(IDWriteFontCollection1, IDWriteFontCollection1Vtbl, 0x53585141_d9f8_4095_8321_d73cf6bd116c);

#[repr(C)]
pub(crate) struct IDWriteFontCollection2Vtbl {
    pub base: IDWriteFontCollection1Vtbl,
    pub _slots_9_12: [usize; 4],
}
com_iface!(IDWriteFontCollection2, IDWriteFontCollection2Vtbl, 0x514039c6_4617_4064_bf8b_92ea83e506e0);

#[repr(C)]
pub(crate) struct IDWriteFontListVtbl {
    pub base: IUnknownVtbl,
    pub _get_font_collection: usize,
    pub GetFontCount: unsafe extern "system" fn(*mut c_void) -> u32,
    pub _get_font: usize,
}
com_iface!(IDWriteFontList, IDWriteFontListVtbl, 0x1a0d8438_1d97_4ec1_aef9_a2fb86ed6acb);

#[repr(C)]
pub(crate) struct IDWriteFontFamilyVtbl {
    pub base: IDWriteFontListVtbl,
    pub GetFamilyNames: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub GetFirstMatchingFont: unsafe extern "system" fn(
        *mut c_void,
        DWRITE_FONT_WEIGHT,
        DWRITE_FONT_STRETCH,
        DWRITE_FONT_STYLE,
        *mut *mut c_void,
    ) -> HResult,
    pub _get_matching_fonts: usize,
}
com_iface!(IDWriteFontFamily, IDWriteFontFamilyVtbl, 0xda20d8ef_812a_4c43_9802_62ec4abd7add);

#[repr(C)]
pub(crate) struct IDWriteFontFamily1Vtbl {
    pub base: IDWriteFontFamilyVtbl,
    pub _get_font_locality: usize,
    pub GetFont: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
    pub GetFontFaceReference:
        unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
}
com_iface!(IDWriteFontFamily1, IDWriteFontFamily1Vtbl, 0xda20d8ef_812a_4c43_9802_62ec4abd7adf);

#[repr(C)]
pub(crate) struct IDWriteFontFamily2Vtbl {
    pub base: IDWriteFontFamily1Vtbl,
    pub _get_matching_fonts2: usize,
    pub GetFontSet: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
}
com_iface!(IDWriteFontFamily2, IDWriteFontFamily2Vtbl, 0x3ed49e77_a398_4261_b9cf_c126c2131ef3);

// --- Font, face, file, loaders, resource ---

#[repr(C)]
pub(crate) struct IDWriteFontVtbl {
    pub base: IUnknownVtbl,
    pub GetFontFamily: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub GetWeight: unsafe extern "system" fn(*mut c_void) -> DWRITE_FONT_WEIGHT,
    pub GetStretch: unsafe extern "system" fn(*mut c_void) -> DWRITE_FONT_STRETCH,
    pub GetStyle: unsafe extern "system" fn(*mut c_void) -> DWRITE_FONT_STYLE,
    pub _slots_7_9: [usize; 3],
    pub GetSimulations: unsafe extern "system" fn(*mut c_void) -> DWRITE_FONT_SIMULATIONS,
    pub _slots_11_13: [usize; 3],
}
com_iface!(IDWriteFont, IDWriteFontVtbl, 0xacd16696_8c14_4f5d_877e_fe3fc1d32737);

#[repr(C)]
pub(crate) struct IDWriteFont1Vtbl {
    pub base: IDWriteFontVtbl,
    pub _slots_14_16: [usize; 3],
    pub IsMonospacedFont: unsafe extern "system" fn(*mut c_void) -> BOOL,
}
com_iface!(IDWriteFont1, IDWriteFont1Vtbl, 0xacd16696_8c14_4f5d_877e_fe3fc1d32738);

#[repr(C)]
pub(crate) struct IDWriteFont2Vtbl {
    pub base: IDWriteFont1Vtbl,
    pub _is_color_font: usize,
}
com_iface!(IDWriteFont2, IDWriteFont2Vtbl, 0x29748ed6_8c9c_4a6a_be0b_d912e8538944);

#[repr(C)]
pub(crate) struct IDWriteFont3Vtbl {
    pub base: IDWriteFont2Vtbl,
    pub _slots_19_20: [usize; 2],
    pub GetFontFaceReference: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub _slots_22_23: [usize; 2],
}
// Note: Microsoft assigns `IDWriteFont2` and `IDWriteFont3` the same IID in `dwrite_3.h`.
com_iface!(IDWriteFont3, IDWriteFont3Vtbl, 0x29748ed6_8c9c_4a6a_be0b_d912e8538944);

#[repr(C)]
pub(crate) struct IDWriteFontFaceVtbl {
    pub base: IUnknownVtbl,
    pub _slots_3_17: [usize; 15],
}
com_iface!(IDWriteFontFace, IDWriteFontFaceVtbl, 0x5f49804d_7024_4d43_bfa9_d25984f53849);

#[repr(C)]
pub(crate) struct IDWriteFontFaceReferenceVtbl {
    pub base: IUnknownVtbl,
    pub _slots_3_5: [usize; 3],
    pub GetFontFaceIndex: unsafe extern "system" fn(*mut c_void) -> u32,
    pub _get_simulations: usize,
    pub GetFontFile: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub _slots_9_16: [usize; 8],
}
com_iface!(
    IDWriteFontFaceReference,
    IDWriteFontFaceReferenceVtbl,
    0x5e7fa7ca_dde3_424c_89f0_9fcd6fed58cd
);

#[repr(C)]
pub(crate) struct IDWriteFontFileVtbl {
    pub base: IUnknownVtbl,
    pub GetReferenceKey:
        unsafe extern "system" fn(*mut c_void, *mut *mut c_void, *mut u32) -> HResult,
    pub GetLoader: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub _analyze: usize,
}
com_iface!(IDWriteFontFile, IDWriteFontFileVtbl, 0x739d886a_cef5_47dc_8769_1a8b41bebbb0);

#[repr(C)]
pub(crate) struct IDWriteFontFileLoaderVtbl {
    pub base: IUnknownVtbl,
    pub _create_stream_from_key: usize,
}
com_iface!(IDWriteFontFileLoader, IDWriteFontFileLoaderVtbl, 0x727cad4e_d6af_4c9e_8a08_d695b11caa49);

#[repr(C)]
pub(crate) struct IDWriteLocalFontFileLoaderVtbl {
    pub base: IDWriteFontFileLoaderVtbl,
    pub GetFilePathLengthFromKey:
        unsafe extern "system" fn(*mut c_void, *const c_void, u32, *mut u32) -> HResult,
    pub GetFilePathFromKey:
        unsafe extern "system" fn(*mut c_void, *const c_void, u32, PWSTR, u32) -> HResult,
    pub _get_last_write_time_from_key: usize,
}
com_iface!(
    IDWriteLocalFontFileLoader,
    IDWriteLocalFontFileLoaderVtbl,
    0xb2d9f3ec_c9fe_4a11_a2ec_d86208f7c0a2
);

#[repr(C)]
pub(crate) struct IDWriteInMemoryFontFileLoaderVtbl {
    pub base: IDWriteFontFileLoaderVtbl,
    pub CreateInMemoryFontFileReference: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const c_void,
        u32,
        *mut c_void,
        *mut *mut c_void,
    ) -> HResult,
    pub GetFileCount: unsafe extern "system" fn(*mut c_void) -> u32,
}
com_iface!(
    IDWriteInMemoryFontFileLoader,
    IDWriteInMemoryFontFileLoaderVtbl,
    0xdc102f47_a12d_4b1c_822d_9e117e33043f
);

#[repr(C)]
pub(crate) struct IDWriteFontResourceVtbl {
    pub base: IUnknownVtbl,
    pub _slots_3_12: [usize; 10],
    pub CreateFontFace: unsafe extern "system" fn(
        *mut c_void,
        DWRITE_FONT_SIMULATIONS,
        *const DWRITE_FONT_AXIS_VALUE,
        u32,
        *mut *mut c_void,
    ) -> HResult,
    pub _create_font_face_reference: usize,
}
com_iface!(IDWriteFontResource, IDWriteFontResourceVtbl, 0x1f803a76_6871_48e8_987f_b975551c50f2);

// --- Font sets, strings, fallback, analysis, glyph run analysis ---

#[repr(C)]
pub(crate) struct IDWriteFontSetVtbl {
    pub base: IUnknownVtbl,
    pub GetFontCount: unsafe extern "system" fn(*mut c_void) -> u32,
    pub _slots_4_12: [usize; 9],
}
com_iface!(IDWriteFontSet, IDWriteFontSetVtbl, 0x53585141_d9f8_4095_8321_d73cf6bd116b);

#[repr(C)]
pub(crate) struct IDWriteFontSet1Vtbl {
    pub base: IDWriteFontSetVtbl,
    pub _slots_13_19: [usize; 7],
    /// Slot 20: per-face overload `(this, font_index, ranges, max, actual)` (MSVC reverse order).
    pub GetFontAxisRanges: unsafe extern "system" fn(
        *mut c_void,
        u32,
        *mut DWRITE_FONT_AXIS_RANGE,
        u32,
        *mut u32,
    ) -> HResult,
    pub _slots_21_25: [usize; 5],
}
com_iface!(IDWriteFontSet1, IDWriteFontSet1Vtbl, 0x7e9fda85_6c92_4053_bc47_7ae3530db4d3);

#[repr(C)]
pub(crate) struct IDWriteLocalizedStringsVtbl {
    pub base: IUnknownVtbl,
    pub GetCount: unsafe extern "system" fn(*mut c_void) -> u32,
    pub FindLocaleName:
        unsafe extern "system" fn(*mut c_void, PCWSTR, *mut u32, *mut BOOL) -> HResult,
    pub _slots_5_6: [usize; 2],
    pub GetStringLength: unsafe extern "system" fn(*mut c_void, u32, *mut u32) -> HResult,
    pub GetString: unsafe extern "system" fn(*mut c_void, u32, PWSTR, u32) -> HResult,
}
com_iface!(
    IDWriteLocalizedStrings,
    IDWriteLocalizedStringsVtbl,
    0x08256209_099a_4b34_b86d_c22b110e7771
);

#[repr(C)]
pub(crate) struct IDWriteFontFallbackVtbl {
    pub base: IUnknownVtbl,
    pub MapCharacters: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        u32,
        u32,
        *mut c_void,
        PCWSTR,
        DWRITE_FONT_WEIGHT,
        DWRITE_FONT_STYLE,
        DWRITE_FONT_STRETCH,
        *mut u32,
        *mut *mut c_void,
        *mut f32,
    ) -> HResult,
}
com_iface!(IDWriteFontFallback, IDWriteFontFallbackVtbl, 0xefa008f9_f7a1_48bf_b05c_f224713cc0ff);

#[repr(C)]
pub(crate) struct IDWriteTextAnalysisSourceVtbl {
    pub base: IUnknownVtbl,
    pub GetTextAtPosition:
        unsafe extern "system" fn(*mut c_void, u32, *mut *mut u16, *mut u32) -> HResult,
    pub GetTextBeforePosition:
        unsafe extern "system" fn(*mut c_void, u32, *mut *mut u16, *mut u32) -> HResult,
    pub GetParagraphReadingDirection:
        unsafe extern "system" fn(*mut c_void) -> DWRITE_READING_DIRECTION,
    pub GetLocaleName:
        unsafe extern "system" fn(*mut c_void, u32, *mut u32, *mut *mut u16) -> HResult,
    pub GetNumberSubstitution:
        unsafe extern "system" fn(*mut c_void, u32, *mut u32, *mut *mut c_void) -> HResult,
}
com_iface!(
    IDWriteTextAnalysisSource,
    IDWriteTextAnalysisSourceVtbl,
    0x688e1a58_5094_47c8_adc8_fbcea60ae92b
);

#[repr(C)]
pub(crate) struct IDWriteGlyphRunAnalysisVtbl {
    pub base: IUnknownVtbl,
    pub GetAlphaTextureBounds:
        unsafe extern "system" fn(*mut c_void, DWRITE_TEXTURE_TYPE, *mut RECT) -> HResult,
    pub CreateAlphaTexture: unsafe extern "system" fn(
        *mut c_void,
        DWRITE_TEXTURE_TYPE,
        *const RECT,
        *mut u8,
        u32,
    ) -> HResult,
    pub _get_alpha_blend_params: usize,
}
com_iface!(
    IDWriteGlyphRunAnalysis,
    IDWriteGlyphRunAnalysisVtbl,
    0x7d97dbf7_e085_42d4_81e3_6a883bded118
);

#[allow(clippy::manual_bits)]
const _: () = {
    assert!(size_of::<IDWriteFactoryVtbl>() == 24 * size_of::<usize>());
    assert!(size_of::<IDWriteFactory1Vtbl>() == 26 * size_of::<usize>());
    assert!(size_of::<IDWriteFactory2Vtbl>() == 31 * size_of::<usize>());
    assert!(size_of::<IDWriteFactory3Vtbl>() == 40 * size_of::<usize>());
    assert!(size_of::<IDWriteFactory4Vtbl>() == 43 * size_of::<usize>());
    assert!(size_of::<IDWriteFactory5Vtbl>() == 48 * size_of::<usize>());
    assert!(size_of::<IDWriteFactory6Vtbl>() == 55 * size_of::<usize>());
    assert!(size_of::<IDWriteRenderingParamsVtbl>() == 8 * size_of::<usize>());
    assert!(size_of::<IDWriteFontCollectionVtbl>() == 7 * size_of::<usize>());
    assert!(size_of::<IDWriteFontCollection1Vtbl>() == 9 * size_of::<usize>());
    assert!(size_of::<IDWriteFontCollection2Vtbl>() == 13 * size_of::<usize>());
    assert!(size_of::<IDWriteFontListVtbl>() == 6 * size_of::<usize>());
    assert!(size_of::<IDWriteFontFamilyVtbl>() == 9 * size_of::<usize>());
    assert!(size_of::<IDWriteFontFamily1Vtbl>() == 12 * size_of::<usize>());
    assert!(size_of::<IDWriteFontFamily2Vtbl>() == 14 * size_of::<usize>());
    assert!(size_of::<IDWriteFontVtbl>() == 14 * size_of::<usize>());
    assert!(size_of::<IDWriteFont1Vtbl>() == 18 * size_of::<usize>());
    assert!(size_of::<IDWriteFont2Vtbl>() == 19 * size_of::<usize>());
    assert!(size_of::<IDWriteFont3Vtbl>() == 24 * size_of::<usize>());
    assert!(size_of::<IDWriteFontFaceVtbl>() == 18 * size_of::<usize>());
    assert!(size_of::<IDWriteFontFaceReferenceVtbl>() == 17 * size_of::<usize>());
    assert!(size_of::<IDWriteFontFileVtbl>() == 6 * size_of::<usize>());
    assert!(size_of::<IDWriteFontFileLoaderVtbl>() == 4 * size_of::<usize>());
    assert!(size_of::<IDWriteLocalFontFileLoaderVtbl>() == 7 * size_of::<usize>());
    assert!(size_of::<IDWriteInMemoryFontFileLoaderVtbl>() == 6 * size_of::<usize>());
    assert!(size_of::<IDWriteFontResourceVtbl>() == 15 * size_of::<usize>());
    assert!(size_of::<IDWriteFontSetVtbl>() == 13 * size_of::<usize>());
    assert!(size_of::<IDWriteFontSet1Vtbl>() == 26 * size_of::<usize>());
    assert!(size_of::<IDWriteLocalizedStringsVtbl>() == 9 * size_of::<usize>());
    assert!(size_of::<IDWriteFontFallbackVtbl>() == 4 * size_of::<usize>());
    assert!(size_of::<IDWriteTextAnalysisSourceVtbl>() == 8 * size_of::<usize>());
    assert!(size_of::<IDWriteGlyphRunAnalysisVtbl>() == 6 * size_of::<usize>());
};

type DWriteCreateFactoryFn =
    unsafe extern "system" fn(DWRITE_FACTORY_TYPE, *const Guid, *mut *mut c_void) -> HResult;

fn dwrite_create_factory_fn() -> Option<DWriteCreateFactoryFn> {
    static PROC: OnceLock<Option<DWriteCreateFactoryFn>> = OnceLock::new();
    *PROC.get_or_init(|| {
        const DLL: [u16; 11] = [
            b'd' as u16, b'w' as u16, b'r' as u16, b'i' as u16, b't' as u16, b'e' as u16,
            b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0,
        ];
        // SAFETY: loads `dwrite.dll` strictly from System32 for the process lifetime and looks up
        // `DWriteCreateFactory` with its documented C ABI signature.
        unsafe {
            let module = LoadLibraryExW(DLL.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if module.is_null() {
                return None;
            }
            let proc = GetProcAddress(module, c"DWriteCreateFactory".as_ptr().cast())?;
            Some(mem::transmute_copy::<unsafe extern "system" fn() -> isize, DWriteCreateFactoryFn>(
                &proc,
            ))
        }
    })
}

/// Calls `DWriteCreateFactory` from System32's `dwrite.dll` for interface `I`.
pub(crate) fn create_factory<I: ComInterface>(
    factory_type: DWRITE_FACTORY_TYPE,
) -> Option<ComPtr<I>> {
    let f = dwrite_create_factory_fn()?;
    let mut out = ptr::null_mut();
    // SAFETY: `I::IID` and `out` are valid pointers; `DWriteCreateFactory` writes an owned ref.
    let hr = unsafe { f(factory_type, &I::IID, &mut out) };
    if hr.is_err() {
        return None;
    }
    // SAFETY: `DWriteCreateFactory` succeeded and transferred one owned reference for `I`.
    unsafe { ComPtr::from_raw(out) }
}

/// Encodes a Rust `&str` into a NUL-terminated UTF-16 buffer for DirectWrite calls.
pub(crate) fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}