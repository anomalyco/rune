//! Dynamic CoreGraphics HDR/wide-gamut color-space symbol resolution and Core Animation
//! `CAEDRMetadata` opt-in tone-mapping plumbing for [`super::MetalSurface`].

#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::sync::LazyLock;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, NSObjectProtocol};
use objc2::sel;
use objc2_core_foundation::{CFRetained, CFString};
use objc2_core_graphics::CGColorSpace;
use objc2_foundation::NSData;
use objc2_quartz_core::{CAEDRMetadata, CAMetalLayer};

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
    let bt2100_os = objc2::available!(macos = 11.0, ios = 14.0, tvos = 14.0, visionos = 1.0);
    ColorSpaceSupport {
        bt2100: bt2100_os && dyn_cs.itur_2100_pq.is_some() && dyn_cs.itur_2100_hlg.is_some(),
        extended_display_p3: dyn_cs.extended_display_p3.is_some(),
    }
}

pub(super) fn resolve_cg_color_space(key: CgColorSpaceKey) -> Option<CFRetained<CGColorSpace>> {
    let name: &'static CFString = match key {
        CgColorSpaceKey::Srgb => {
            // SAFETY: `kCGColorSpaceSRGB` is an immutable CoreGraphics static constant.
            unsafe { objc2_core_graphics::kCGColorSpaceSRGB }
        }
        CgColorSpaceKey::DisplayP3 => {
            // SAFETY: `kCGColorSpaceDisplayP3` is an immutable CoreGraphics static constant.
            unsafe { objc2_core_graphics::kCGColorSpaceDisplayP3 }
        }
        CgColorSpaceKey::ExtendedSrgbLinear => {
            // SAFETY: `kCGColorSpaceExtendedLinearSRGB` is an immutable CoreGraphics static constant.
            unsafe { objc2_core_graphics::kCGColorSpaceExtendedLinearSRGB }
        }
        CgColorSpaceKey::ExtendedSrgb => {
            // SAFETY: `kCGColorSpaceExtendedSRGB` is an immutable CoreGraphics static constant.
            unsafe { objc2_core_graphics::kCGColorSpaceExtendedSRGB }
        }
        CgColorSpaceKey::ExtendedDisplayP3 => DYNAMIC_COLOR_SPACES.extended_display_p3?,
        CgColorSpaceKey::Bt2100Pq => DYNAMIC_COLOR_SPACES.itur_2100_pq?,
        CgColorSpaceKey::Bt2100Hlg => DYNAMIC_COLOR_SPACES.itur_2100_hlg?,
    };
    CGColorSpace::with_name(Some(name))
}

pub(super) fn set_wants_edr(layer: &CAMetalLayer, wants_edr: bool) {
    if objc2::available!(macos = 10.11, ios = 16.0, tvos = 16.0, visionos = 1.0)
        && layer.respondsToSelector(sel!(wantsExtendedDynamicRangeContent))
        && layer.respondsToSelector(sel!(setWantsExtendedDynamicRangeContent:))
        && layer.wantsExtendedDynamicRangeContent() != wants_edr
    {
        layer.setWantsExtendedDynamicRangeContent(wants_edr);
    }
}

pub(super) fn clear_edr_metadata_if_present(layer: &CAMetalLayer) {
    if !objc2::available!(macos = 10.15, ios = 16.0, tvos = 16.0, visionos = 1.0) {
        return;
    }
    if layer.respondsToSelector(sel!(EDRMetadata))
        && layer.respondsToSelector(sel!(setEDRMetadata:))
    {
        autoreleasepool(|_| {
            if layer.EDRMetadata().is_some() {
                layer.setEDRMetadata(None);
            }
        });
    }
}

/// Returns the live `CAEDRMetadata` class when the OS version, runtime class table, and
/// `CAEDRMetadata.isAvailable` all report support.
///
/// Gating on `available!` and `AnyClass::get` before calling typed `CAEDRMetadata::*` methods
/// avoids panicking inside `objc2`'s dynamic class lookup on older deployment targets (for
/// example iOS 15, below `CAEDRMetadata`'s iOS 16.0 introduction).
fn available_ca_edr_metadata_class() -> Option<&'static AnyClass> {
    if !objc2::available!(macos = 10.15, ios = 16.0, tvos = 16.0, visionos = 1.0) {
        return None;
    }
    let cls = AnyClass::get(c"CAEDRMetadata")?;
    (cls.metaclass().responds_to(sel!(isAvailable)) && CAEDRMetadata::isAvailable()).then_some(cls)
}

/// Whether Core Animation reports `CAEDRMetadata.isAvailable == true` on this OS and device.
pub(in super::super) fn edr_metadata_available() -> bool {
    available_ca_edr_metadata_class().is_some()
}

fn build_ca_edr_metadata(metadata: &EdrMetadata) -> Option<Retained<CAEDRMetadata>> {
    if !metadata.is_valid() {
        return None;
    }
    let metaclass = available_ca_edr_metadata_class()?.metaclass();
    match metadata {
        EdrMetadata::Hdr10 {
            min_nits,
            max_nits,
            optical_output_scale,
        } => {
            let selector = sel!(HDR10MetadataWithMinLuminance:maxLuminance:opticalOutputScale:);
            if !metaclass.responds_to(selector) {
                return None;
            }
            Some(
                CAEDRMetadata::HDR10MetadataWithMinLuminance_maxLuminance_opticalOutputScale(
                    *min_nits,
                    *max_nits,
                    *optical_output_scale,
                ),
            )
        }
        EdrMetadata::Hdr10Raw {
            display_info,
            content_info,
            optical_output_scale,
        } => {
            let selector = sel!(HDR10MetadataWithDisplayInfo:contentInfo:opticalOutputScale:);
            if !metaclass.responds_to(selector) {
                return None;
            }
            let display_data = display_info.as_deref().map(NSData::with_bytes);
            let content_data = content_info.as_deref().map(NSData::with_bytes);
            Some(
                CAEDRMetadata::HDR10MetadataWithDisplayInfo_contentInfo_opticalOutputScale(
                    display_data.as_deref(),
                    content_data.as_deref(),
                    *optical_output_scale,
                ),
            )
        }
        EdrMetadata::Hlg => {
            if !metaclass.responds_to(sel!(HLGMetadata)) {
                return None;
            }
            Some(CAEDRMetadata::HLGMetadata())
        }
        EdrMetadata::HlgWithAmbientViewingEnvironment(bytes) => {
            let selector = sel!(HLGMetadataWithAmbientViewingEnvironment:);
            if !objc2::available!(macos = 14.0, ios = 17.0, tvos = 17.0, visionos = 1.0)
                || !metaclass.responds_to(selector)
            {
                return None;
            }
            let data = NSData::with_bytes(bytes);
            Some(CAEDRMetadata::HLGMetadataWithAmbientViewingEnvironment(
                &data,
            ))
        }
    }
}

fn apply_edr_metadata_to_layer(layer: &CAMetalLayer, metadata: Option<&EdrMetadata>) -> bool {
    if !objc2::available!(macos = 10.15, ios = 16.0, tvos = 16.0, visionos = 1.0) {
        return false;
    }
    if !layer.respondsToSelector(sel!(setEDRMetadata:)) {
        return false;
    }
    autoreleasepool(|_| match metadata {
        None => {
            layer.setEDRMetadata(None);
            true
        }
        Some(meta) => {
            let Some(ca_meta) = build_ca_edr_metadata(meta) else {
                return false;
            };
            layer.setEDRMetadata(Some(&ca_meta));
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
            layer
                .downcast_ref::<CAMetalLayer>()
                .is_some_and(|metal_layer| apply_edr_metadata_to_layer(metal_layer, metadata))
        })
        .unwrap_or(false)
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        surface
            .as_custom::<super::MetalSurface>()
            .is_some_and(|s| apply_edr_metadata_to_layer(s.layer(), metadata))
    }
}
