//! Dynamic CoreGraphics HDR/wide-gamut color-space symbol resolution and Core Animation
//! `CAEDRMetadata` opt-in tone-mapping plumbing for [`super::MetalSurface`].

#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::sync::LazyLock;

use rune_objc::core_graphics::{
    CGColorSpace, kCGColorSpaceDisplayP3, kCGColorSpaceExtendedLinearSRGB,
    kCGColorSpaceExtendedSRGB, kCGColorSpaceSRGB,
};
use rune_objc::quartz_core::{CAEDRMetadata, CAMetalLayer};
#[cfg(any(target_os = "macos", target_os = "ios"))]
use rune_objc::lookup_class;
use rune_objc::{CFData, CFString, CfRef, Retained, autoreleasepool, sel};

use crate::surface_hdr::{CgColorSpaceKey, ColorSpaceSupport, EdrMetadata};

/// CoreGraphics `kCGColorSpace*` globals resolved dynamically to avoid hard-linking newer symbols
/// on older macOS/iOS deployment targets.
struct DynamicColorSpaces {
    extended_display_p3: Option<&'static CFString>,
    itur_2100_pq: Option<&'static CFString>,
    itur_2100_hlg: Option<&'static CFString>,
}

// SAFETY: CoreGraphics `kCGColorSpace*` globals are immutable process-lifetime `CFString` constants.
unsafe impl Send for DynamicColorSpaces {}
// SAFETY: CoreGraphics `kCGColorSpace*` globals are immutable process-lifetime `CFString` constants.
unsafe impl Sync for DynamicColorSpaces {}

fn lookup_cg_color_space_symbol(
    handle: *mut c_void,
    name: &'static CStr,
) -> Option<&'static CFString> {
    // SAFETY: `handle` is `libc::RTLD_DEFAULT` or a retained CoreGraphics `dlopen` handle, and
    // `name` is a static NUL-terminated CoreGraphics color space constant name.
    let sym = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: `sym` points to a static `const CFStringRef` (`*const CFString`) global inside
    // CoreGraphics; reading the pointer is sound and non-mutating.
    let cf_ptr = unsafe { *sym.cast::<*const CFString>() };
    // SAFETY: a non-null `kCGColorSpace*` constant stays alive for the entire process lifetime
    // because CoreGraphics is linked and any `dlopen` handle is kept open until process exit.
    unsafe { cf_ptr.as_ref() }
}

static DYNAMIC_COLOR_SPACES: LazyLock<DynamicColorSpaces> = LazyLock::new(|| {
    const NAMES: [&CStr; 3] = [
        c"kCGColorSpaceExtendedDisplayP3",
        c"kCGColorSpaceITUR_2100_PQ",
        c"kCGColorSpaceITUR_2100_HLG",
    ];
    let mut syms = NAMES.map(|name| lookup_cg_color_space_symbol(libc::RTLD_DEFAULT, name));
    if syms.iter().any(Option::is_none) {
        // SAFETY: static NUL-terminated Apple system framework path; `RTLD_LAZY | RTLD_LOCAL`
        // keeps the framework loaded for the process lifetime if not already in the default scope.
        let handle = unsafe {
            libc::dlopen(
                c"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics".as_ptr(),
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            )
        };
        if !handle.is_null() {
            for (slot, name) in syms.iter_mut().zip(NAMES) {
                if slot.is_none() {
                    *slot = lookup_cg_color_space_symbol(handle, name);
                }
            }
        }
    }
    DynamicColorSpaces {
        extended_display_p3: syms[0],
        itur_2100_pq: syms[1],
        itur_2100_hlg: syms[2],
    }
});

pub(super) fn color_space_support() -> ColorSpaceSupport {
    let dyn_cs = &*DYNAMIC_COLOR_SPACES;
    let bt2100_os = super::super::os_at_least((11, 0, 0), (14, 0, 0), (14, 0, 0), (1, 0, 0));
    ColorSpaceSupport {
        bt2100: bt2100_os && dyn_cs.itur_2100_pq.is_some() && dyn_cs.itur_2100_hlg.is_some(),
        extended_display_p3: dyn_cs.extended_display_p3.is_some(),
    }
}

pub(super) fn resolve_cg_color_space(key: CgColorSpaceKey) -> Option<CfRef<CGColorSpace>> {
    let name: *const CFString = match key {
        CgColorSpaceKey::Srgb => {
            // SAFETY: `kCGColorSpaceSRGB` is an immutable CoreGraphics static constant.
            unsafe { kCGColorSpaceSRGB }
        }
        CgColorSpaceKey::DisplayP3 => {
            // SAFETY: `kCGColorSpaceDisplayP3` is an immutable CoreGraphics static constant.
            unsafe { kCGColorSpaceDisplayP3 }
        }
        CgColorSpaceKey::ExtendedSrgbLinear => {
            // SAFETY: `kCGColorSpaceExtendedLinearSRGB` is an immutable CoreGraphics static constant.
            unsafe { kCGColorSpaceExtendedLinearSRGB }
        }
        CgColorSpaceKey::ExtendedSrgb => {
            // SAFETY: `kCGColorSpaceExtendedSRGB` is an immutable CoreGraphics static constant.
            unsafe { kCGColorSpaceExtendedSRGB }
        }
        CgColorSpaceKey::ExtendedDisplayP3 => std::ptr::from_ref(DYNAMIC_COLOR_SPACES.extended_display_p3?),
        CgColorSpaceKey::Bt2100Pq => std::ptr::from_ref(DYNAMIC_COLOR_SPACES.itur_2100_pq?),
        CgColorSpaceKey::Bt2100Hlg => std::ptr::from_ref(DYNAMIC_COLOR_SPACES.itur_2100_hlg?),
    };
    // SAFETY: `name` is a static immutable CoreGraphics `CFStringRef`.
    unsafe { CGColorSpace::with_name(name) }
}

pub(super) fn set_wants_edr(layer: &CAMetalLayer, wants_edr: bool) {
    let obj = layer.as_any_object();
    if super::super::os_at_least((10, 11, 0), (16, 0, 0), (16, 0, 0), (1, 0, 0))
        && super::super::responds_to(obj, sel!(wantsExtendedDynamicRangeContent))
        && super::super::responds_to(obj, sel!(setWantsExtendedDynamicRangeContent:))
        && layer.wants_extended_dynamic_range_content() != wants_edr
    {
        layer.set_wants_extended_dynamic_range_content(wants_edr);
    }
}

pub(super) fn clear_edr_metadata_if_present(layer: &CAMetalLayer) {
    if !super::super::os_at_least((10, 15, 0), (16, 0, 0), (16, 0, 0), (1, 0, 0)) {
        return;
    }
    let obj = layer.as_any_object();
    if super::super::responds_to(obj, sel!(EDRMetadata))
        && super::super::responds_to(obj, sel!(setEDRMetadata:))
    {
        autoreleasepool(|| {
            if layer.edr_metadata().is_some() {
                layer.set_edr_metadata(None);
            }
        });
    }
}

/// Whether Core Animation reports `CAEDRMetadata.isAvailable == true` on this OS and device.
pub(in super::super) fn edr_metadata_available() -> bool {
    super::super::os_at_least((10, 15, 0), (16, 0, 0), (16, 0, 0), (1, 0, 0))
        && CAEDRMetadata::is_available()
}

fn build_ca_edr_metadata(metadata: &EdrMetadata) -> Option<Retained<CAEDRMetadata>> {
    if !metadata.is_valid() || !edr_metadata_available() {
        return None;
    }
    match metadata {
        EdrMetadata::Hdr10 {
            min_nits,
            max_nits,
            optical_output_scale,
        } => CAEDRMetadata::hdr10_with_min_max(*min_nits, *max_nits, *optical_output_scale),
        EdrMetadata::Hdr10Raw {
            display_info,
            content_info,
            optical_output_scale,
        } => {
            let display_data = display_info.as_deref().map(CFData::from_bytes);
            let content_data = content_info.as_deref().map(CFData::from_bytes);
            CAEDRMetadata::hdr10_with_display_info(
                display_data.as_deref(),
                content_data.as_deref(),
                *optical_output_scale,
            )
        }
        EdrMetadata::Hlg => CAEDRMetadata::hlg(),
        EdrMetadata::HlgWithAmbientViewingEnvironment(bytes) => {
            if !super::super::os_at_least((14, 0, 0), (17, 0, 0), (17, 0, 0), (1, 0, 0)) {
                return None;
            }
            let data = CFData::from_bytes(bytes);
            CAEDRMetadata::hlg_with_ambient_viewing_environment(&data)
        }
    }
}

fn apply_edr_metadata_to_layer(layer: &CAMetalLayer, metadata: Option<&EdrMetadata>) -> bool {
    if !super::super::os_at_least((10, 15, 0), (16, 0, 0), (16, 0, 0), (1, 0, 0)) {
        return false;
    }
    if !super::super::responds_to(layer.as_any_object(), sel!(setEDRMetadata:)) {
        return false;
    }
    autoreleasepool(|| match metadata {
        None => {
            layer.set_edr_metadata(None);
            true
        }
        Some(meta) => {
            let Some(ca_meta) = build_ca_edr_metadata(meta) else {
                return false;
            };
            layer.set_edr_metadata(Some(&ca_meta));
            true
        }
    })
}

/// Attaches or clears `CAMetalLayer.EDRMetadata` on `surface` (works on both Rune's native Metal
/// backend and wgpu's Metal backend).
pub(in super::super) fn set_edr_metadata(
    surface: &crate::Surface<'_>,
    metadata: Option<&EdrMetadata>,
) -> bool {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        crate::with_layer(surface, |layer| {
            let Some(cls) = lookup_class(c"CAMetalLayer") else {
                return false;
            };
            if !super::super::is_kind_of_class(layer, cls) {
                return false;
            }
            // SAFETY: verified above that `layer` is a `CAMetalLayer` instance.
            let metal_layer = unsafe { &*std::ptr::from_ref(layer).cast::<CAMetalLayer>() };
            apply_edr_metadata_to_layer(metal_layer, metadata)
        })
        .unwrap_or(false)
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        super::super::as_metal_surface(surface)
            .is_some_and(|s| apply_edr_metadata_to_layer(s.layer(), metadata))
    }
}
