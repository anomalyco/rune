//! 16-bit `DeviceGray` `NSImage` fade masks for macOS `NSVisualEffectView.maskImage`.
//!
//! Each mask encodes a linear alpha ramp in premultiplied 16-bit `DeviceGray` + alpha
//! (`kCGImageAlphaPremultipliedLast | kCGImageByteOrder16Little`, `gray == alpha`, `4 KiB` for a
//! `1024 × 1` or `1 × 1024` 1D ramp, `64 KiB` for a `128 × 128` 2D ramp) wrapped in a stretchable
//! `NSImage`. Setting a tiny non-zero `capInsets` along the primary ramp axis ensures AppKit's
//! `NSVisualEffectView` sets a non-degenerate `contentsCenter` (~`(0, 0, 1, 1)`) so Core Animation
//! stretches the ramp across the view without banding while preserving `CALayer.cornerRadius` and
//! `cornerCurve`.

#![allow(unsafe_code)]

use crate::system_material::{BoundedMaskCache, FadeMaskKey, build_fade_mask_pixels};
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_app_kit::{NSImage, NSImageResizingMode};
use objc2_core_foundation::{CFData, CFRetained};
use objc2_core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage,
    CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_foundation::{NSEdgeInsets, NSSize};

/// AppKit's `NSImageResizingModeStretch` (`0` on macOS where `!TARGET_ABI_USES_IOS_VALUES`;
/// `objc2-app-kit 0.3.2` leaves the `NSImageResizingMode` constants empty because of the SDK
/// `#if !TARGET_ABI_USES_IOS_VALUES` guard in `AppKit/NSImage.h`).
const NS_IMAGE_RESIZING_MODE_STRETCH: NSImageResizingMode = NSImageResizingMode(0);

/// Tiny non-zero cap inset along the ramp's primary axis so AppKit computes `contentsCenter ≈
/// (0, 0, 1, 1)` instead of `(0, 0, 0, 0)` when updating `NSVisualEffectView`'s material mask.
const STRETCH_CAP_EPSILON: f64 = 1e-4;

/// Per-window bounded cache of stretchable 16-bit `NSImage` fade masks (`<= 8` entries and
/// `<= 256 KiB` of decoded mask pixels), reusing one cached `DeviceGray` `CGColorSpace`.
pub(in crate::system_material) struct MaskCache {
    color_space: Option<CFRetained<CGColorSpace>>,
    entries: BoundedMaskCache<Retained<NSImage>>,
}

impl MaskCache {
    pub(in crate::system_material) const fn new() -> Self {
        Self { color_space: None, entries: BoundedMaskCache::new() }
    }

    pub(in crate::system_material) fn get(&mut self, key: FadeMaskKey) -> Option<Retained<NSImage>> {
        if self.color_space.is_none() {
            self.color_space = CGColorSpace::new_device_gray();
        }
        let space = self.color_space.as_deref()?;
        self.entries
            .get_or_insert_with(key, |k| build_mask_image(k, space))
            .cloned()
    }

    #[cfg(test)]
    pub(in crate::system_material) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(in crate::system_material) fn total_bytes(&self) -> usize {
        self.entries.total_bytes()
    }

    #[cfg(test)]
    pub(in crate::system_material) fn has_color_space(&self) -> bool {
        self.color_space.is_some()
    }
}

fn build_mask_image(
    key: FadeMaskKey,
    space: &CGColorSpace,
) -> Option<(usize, Retained<NSImage>)> {
    let (width, height, pixels) = build_fade_mask_pixels(key);
    let byte_len = pixels.len();
    let cf_len = isize::try_from(byte_len).ok()?;
    // SAFETY: `pixels` is valid for `cf_len` bytes; `CFData::new` copies them into an owned
    // CoreFoundation buffer.
    let cf_data = unsafe { CFData::new(None, pixels.as_ptr(), cf_len) }?;
    let provider = CGDataProvider::with_cf_data(Some(&cf_data))?;
    // CoreGraphics rejects `kCGImageAlphaOnly` at 16 bpc; 16-bit premultiplied DeviceGray + alpha
    // (`gray == alpha`) is accepted across macOS releases and provides 16-bit alpha precision.
    let bitmap_info = CGBitmapInfo(
        CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order16Little.0,
    );
    let bytes_per_row = width.checked_mul(4)?;
    // SAFETY: `provider` wraps `cf_data` whose length equals `bytes_per_row * height`
    // (`width * height * 4` bytes for 16-bit premultiplied DeviceGray + alpha); `decode` is null
    // for default decoding.
    let cg_image = unsafe {
        CGImage::new(
            width,
            height,
            16,
            32,
            bytes_per_row,
            Some(space),
            bitmap_info,
            Some(&provider),
            std::ptr::null(),
            true,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }?;
    let size = NSSize::new(width as f64, height as f64);
    let ns_image = NSImage::initWithCGImage_size(NSImage::alloc(), &cg_image, size);
    ns_image.setResizingMode(NS_IMAGE_RESIZING_MODE_STRETCH);
    let insets = if width >= height {
        NSEdgeInsets { top: 0.0, left: STRETCH_CAP_EPSILON, bottom: 0.0, right: 0.0 }
    } else {
        NSEdgeInsets { top: STRETCH_CAP_EPSILON, left: 0.0, bottom: 0.0, right: 0.0 }
    };
    ns_image.setCapInsets(insets);
    Some((byte_len, ns_image))
}