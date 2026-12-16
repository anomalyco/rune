//! macOS: CPU frames kept in one BGRA8 buffer and presented as a `CGImage` on a dedicated
//! `CALayer` sublayer of winit's content view (`NSView`).
//!
//! Used when no Metal device exists (for example, macOS virtual machines without GPU passthrough)
//! or when `CpuFirst::Only` / `RUNE_CPU_FIRST=only` selects the CPU renderer.
//!
//! Each `present` copies the current BGRA8 backbuffer into a Core Foundation-owned `CFData` ->
//! `CGDataProvider` -> `CGImage` so Core Animation / WindowServer can read the image
//! asynchronously across frames without aliasing `MacFrames::buffer` while `CpuPainter` repaints
//! dirty tiles, resizes, or drops. Implicit `CALayer` animations (the default 0.25 s `contents`
//! cross-fade) are disabled both on the sublayer's `actions` dictionary and inside a
//! `CATransaction`.

use super::{Canvas, Put, bounds};

/// The most one window's frame buffer may take (256 MiB: 8192x8192 at 32 bits per pixel).
pub(crate) const MAX_FRAME_BYTES: usize = 256 * 1024 * 1024;

/// Maximum side length accepted for a macOS CPU frame buffer (matches `CPU_MAX_SURFACE_DIM`).
pub(crate) const MAX_FRAME_DIM: u32 = 16_384;

/// `kCGBitmapByteOrder32Little` (`CGImageByteOrderInfo::Order32Little`).
const BYTE_ORDER_32_LITTLE: u32 = 2 << 12;
/// `kCGImageAlphaPremultipliedFirst` (`CGImageAlphaInfo::PremultipliedFirst`).
const ALPHA_PREMULTIPLIED_FIRST: u32 = 2;
/// `kCGImageAlphaNoneSkipFirst` (`CGImageAlphaInfo::NoneSkipFirst`).
const ALPHA_NONE_SKIP_FIRST: u32 = 6;

#[cfg(target_os = "macos")]
const _: () = {
    use rune_objc::core_graphics::{CGImageAlphaInfo, CGImageByteOrderInfo};
    assert!(CGImageByteOrderInfo::Order32Little.0 == BYTE_ORDER_32_LITTLE);
    assert!(CGImageAlphaInfo::PremultipliedFirst.0 == ALPHA_PREMULTIPLIED_FIRST);
    assert!(CGImageAlphaInfo::NoneSkipFirst.0 == ALPHA_NONE_SKIP_FIRST);
};

/// `CGBitmapInfo` bits for a 32-bit little-endian BGRA8 buffer (`[B, G, R, A]` in memory):
/// premultiplied-first for transparent windows (`alpha == true`), none-skip-first for opaque
/// windows (`alpha == false`).
pub(crate) const fn bitmap_info_bits(alpha: bool) -> u32 {
    BYTE_ORDER_32_LITTLE | if alpha { ALPHA_PREMULTIPLIED_FIRST } else { ALPHA_NONE_SKIP_FIRST }
}

/// Checked byte length for a tightly packed BGRA8 frame of `size`, or `None` on overflow or past
/// [`MAX_FRAME_BYTES`].
pub(crate) fn frame_len(size: (u32, u32)) -> Option<usize> {
    let stride = (size.0 as usize).checked_mul(4)?;
    let len = stride.checked_mul(size.1 as usize)?;
    (len <= MAX_FRAME_BYTES).then_some(len)
}

/// Filters out non-finite or non-positive backing scales.
pub(crate) fn sanitize_scale(scale: f64) -> Option<f64> {
    (scale.is_finite() && scale > 0.0).then_some(scale)
}

/// Descriptor of one BGRA8 frame handed to a macOS layer sink.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FrameUpload<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) stride: usize,
    pub(crate) scale: f64,
    pub(crate) alpha: bool,
    pub(crate) bitmap_info: u32,
}

/// Seam between [`MacFrames`]'s buffer/damage state and Core Animation presentation.
pub(crate) trait LayerSink {
    fn set_scale(&mut self, scale: f64);
    fn set_anchor(&mut self, anchor: crate::ResizeAnchor);
    fn set_alpha(&mut self, alpha: bool);
    fn present(&mut self, upload: FrameUpload<'_>) -> bool;
    fn teardown(&mut self);
}

/// Stateful macOS CPU frame buffer backed by `S` (`CoreAnimationSink` on macOS, recording fake in
/// unit tests).
pub(crate) struct MacFrames<S: LayerSink> {
    sink: S,
    buffer: Vec<u8>,
    size: (u32, u32),
    scale: f64,
    alpha: bool,
    anchor: crate::ResizeAnchor,
    /// Whether `buffer` holds the frame painted last.
    painted: bool,
}

impl<S: LayerSink> MacFrames<S> {
    pub(crate) fn with_sink(
        sink: S,
        alpha: bool,
        scale: f64,
        anchor: crate::ResizeAnchor,
    ) -> Self {
        Self {
            sink,
            buffer: Vec::new(),
            size: (0, 0),
            scale: sanitize_scale(scale).unwrap_or(1.0),
            alpha,
            anchor,
            painted: false,
        }
    }

    pub(crate) fn has_alpha(&self) -> bool { self.alpha }

    pub(crate) fn set_scale(&mut self, scale: f64) {
        let Some(scale) = sanitize_scale(scale) else { return };
        if (scale - self.scale).abs() > f64::EPSILON {
            self.scale = scale;
            self.sink.set_scale(scale);
        }
    }

    pub(crate) fn set_anchor(&mut self, anchor: crate::ResizeAnchor) {
        if self.anchor != anchor {
            self.anchor = anchor;
            self.sink.set_anchor(anchor);
        }
    }

    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub(crate) fn set_alpha(&mut self, alpha: bool) -> bool {
        if self.alpha == alpha {
            return false;
        }
        self.alpha = alpha;
        self.sink.set_alpha(alpha);
        true
    }

    pub(crate) fn begin(&mut self, size: (u32, u32)) -> Option<Canvas<'_>> {
        let size = (size.0.clamp(1, MAX_FRAME_DIM), size.1.clamp(1, MAX_FRAME_DIM));
        if self.size != size {
            let len = frame_len(size)?;
            let mut buffer = Vec::new();
            buffer.try_reserve_exact(len).ok()?;
            buffer.resize(len, 0);
            self.buffer = buffer;
            self.size = size;
            self.painted = false;
        }
        Some(Canvas {
            bytes: &mut self.buffer,
            stride: size.0 as usize * 4,
            kept: self.painted,
        })
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn stride(&self) -> usize { self.size.0 as usize * 4 }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn painted_size(&self) -> Option<(u32, u32)> { self.painted.then_some(self.size) }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn scale(&self) -> f64 { self.scale }

    pub(crate) fn present(&mut self, put: Put<'_>) -> bool {
        self.painted = true;
        if self.size.0 == 0 || self.size.1 == 0 {
            return false;
        }
        if let Some(rects) = put.present_rects()
            && bounds(rects, self.size).is_none()
        {
            return false;
        }
        let upload = FrameUpload {
            bytes: &self.buffer,
            width: self.size.0,
            height: self.size.1,
            stride: self.size.0 as usize * 4,
            scale: self.scale,
            alpha: self.alpha,
            bitmap_info: bitmap_info_bits(self.alpha),
        };
        self.sink.present(upload)
    }

    pub(crate) fn forget(&mut self) { self.painted = false; }

    pub(crate) fn last(&self) -> Option<(Vec<u8>, (u32, u32))> {
        self.painted.then(|| (self.buffer.clone(), self.size))
    }

    #[cfg(test)]
    pub(crate) fn sink(&self) -> &S { &self.sink }
}

impl<S: LayerSink> Drop for MacFrames<S> {
    fn drop(&mut self) {
        self.sink.teardown();
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod core_animation {
    use rune_objc::cf::{CFDataCreate, kCFAllocatorDefault};
    use rune_objc::core_graphics::{
        CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage,
    };
    use rune_objc::{
        AnyObject, CGRect, CfRef, NO, Retained, YES, lookup_class, msg_send, objc_bool,
    };

    use super::{FrameUpload, LayerSink, MacFrames, sanitize_scale};

    // TODO(rune-objc): remove once `platform::macos::{disable_layer_actions,
    // set_layer_contents_gravity}` accept `&rune_objc::AnyObject`.
    #[inline]
    fn as_objc2_object(obj: &AnyObject) -> &objc2::runtime::AnyObject {
        // SAFETY: both `rune_objc::AnyObject` and `objc2::runtime::AnyObject` are align-1
        // zero-sized opaque `#[repr(C)]` wrappers around a live Objective-C `objc_object`.
        unsafe { &*std::ptr::from_ref(obj).cast::<objc2::runtime::AnyObject>() }
    }

    /// Runs `f` inside a `CATransaction` with implicit animations disabled so frame swaps, scale
    /// changes, and resizes land immediately without Core Animation's 0.25 s cross-fade.
    unsafe fn with_disabled_actions(f: impl FnOnce()) {
        let tx = lookup_class(c"CATransaction");
        if let Some(tx) = tx {
            // SAFETY: `CATransaction` class methods called on the AppKit main thread.
            unsafe {
                let (): () = msg_send![tx, begin];
                let (): () = msg_send![tx, setDisableActions: YES];
            }
        }
        f();
        if let Some(tx) = tx {
            // SAFETY: paired with `begin` above.
            unsafe {
                let (): () = msg_send![tx, commit];
            }
        }
    }

    pub(crate) struct CoreAnimationSink {
        root_layer: Retained<AnyObject>,
        layer: Retained<AnyObject>,
        color_space: CfRef<CGColorSpace>,
    }

    impl CoreAnimationSink {
        pub(super) fn from_root_layer(
            root_layer: Retained<AnyObject>,
            alpha: bool,
            scale: f64,
            color_space: crate::MacColorSpace,
            anchor: crate::ResizeAnchor,
        ) -> Option<Self> {
            let layer_cls = lookup_class(c"CALayer")?;
            // SAFETY: `+[CALayer new]` returns a `+1` retained `CALayer` (or nil).
            let layer_raw: *mut AnyObject = unsafe { msg_send![layer_cls, new] };
            // SAFETY: `layer_raw` is null or `+1` retained per the `new` method family.
            let layer = unsafe { Retained::from_retained(layer_raw) }?;
            let color_space = match color_space {
                crate::MacColorSpace::Srgb => {
                    CGColorSpace::srgb().or_else(CGColorSpace::new_device_rgb)
                }
                crate::MacColorSpace::Unmanaged => CGColorSpace::new_device_rgb(),
            }?;
            let scale = sanitize_scale(scale).unwrap_or(1.0);
            // SAFETY: `root_layer` and `layer` are live `CALayer` instances on the main thread.
            unsafe {
                with_disabled_actions(|| {
                    crate::platform::macos::disable_layer_actions(as_objc2_object(&layer));
                    let (): () = msg_send![&*layer, setOpaque: objc_bool(!alpha)];
                    let (): () = msg_send![&*layer, setNeedsDisplayOnBoundsChange: NO];
                    let (): () = msg_send![&*layer, setZPosition: crate::system_material::CONTENT_LAYER_Z_POSITION];
                    let bounds: CGRect = msg_send![&*root_layer, bounds];
                    let (): () = msg_send![&*layer, setFrame: bounds];
                    let (): () = msg_send![&*root_layer, addSublayer: &*layer];
                    crate::platform::macos::set_layer_contents_gravity(
                        as_objc2_object(&layer),
                        anchor,
                    );
                    let (): () = msg_send![&*layer, setContentsScale: scale];
                });
            }
            Some(Self { root_layer, layer, color_space })
        }

        pub(super) fn for_window(
            window: &winit::window::Window,
            alpha: bool,
            scale: f64,
            color_space: crate::MacColorSpace,
            anchor: crate::ResizeAnchor,
        ) -> Option<Self> {
            let view = crate::platform::macos::content_view(window)?;
            view.setWantsLayer(true);
            // TODO(rune-objc): use `rune_objc::app_kit::NSView` directly once
            // `platform::macos::content_view` migrates off `objc2`.
            let view_ptr = objc2::rc::Retained::as_ptr(&view).cast::<AnyObject>();
            // SAFETY: `view_ptr` is a live layer-backed `NSView` on the main thread; `layer`
            // returns a borrowed/autoreleased `+0` `CALayer *` retained before returning.
            let root_layer = unsafe {
                let raw: *mut AnyObject = msg_send![view_ptr, layer];
                Retained::retain_raw(raw)
            };
            Self::from_root_layer(root_layer?, alpha, scale, color_space, anchor)
        }

        pub(super) fn retained_layer(&self) -> &Retained<AnyObject> { &self.layer }

        #[cfg(test)]
        pub(super) fn layer(&self) -> &AnyObject { &self.layer }
    }

    impl LayerSink for CoreAnimationSink {
        fn set_scale(&mut self, scale: f64) {
            // SAFETY: `self.layer` is a live `CALayer` on the main thread.
            unsafe {
                with_disabled_actions(|| {
                    let _: () = msg_send![&*self.layer, setContentsScale: scale];
                });
            }
        }

        fn set_anchor(&mut self, anchor: crate::ResizeAnchor) {
            // SAFETY: `self.layer` is a live `CALayer` on the main thread.
            unsafe {
                with_disabled_actions(|| {
                    crate::platform::macos::set_layer_contents_gravity(
                        as_objc2_object(&self.layer),
                        anchor,
                    );
                });
            }
        }

        fn set_alpha(&mut self, alpha: bool) {
            // SAFETY: `self.layer` is a live `CALayer` on the main thread.
            unsafe {
                with_disabled_actions(|| {
                    let (): () = msg_send![&*self.layer, setOpaque: objc_bool(!alpha)];
                });
            }
        }

        fn present(&mut self, upload: FrameUpload<'_>) -> bool {
            let Ok(len) = isize::try_from(upload.bytes.len()) else { return false };
            let data_ptr = if upload.bytes.is_empty() {
                std::ptr::null()
            } else {
                upload.bytes.as_ptr()
            };
            // SAFETY: `upload.bytes` is valid for `len` bytes (or null when empty); `CFDataCreate`
            // copies the pixels per the Create Rule so Core Animation owns an immutable snapshot
            // independent of `MacFrames::buffer`.
            let Some(cf_data) = (unsafe {
                CfRef::from_create_rule(CFDataCreate(kCFAllocatorDefault, data_ptr, len))
            }) else {
                return false;
            };
            let Some(provider) = CGDataProvider::with_cf_data(&cf_data) else {
                return false;
            };
            let bitmap_info = CGBitmapInfo(upload.bitmap_info);
            // SAFETY: `provider` wraps `cf_data` whose byte length is `stride * height`; `decode`
            // is null for default decoding.
            let Some(image) = (unsafe {
                CGImage::new(
                    upload.width as usize,
                    upload.height as usize,
                    8,
                    32,
                    upload.stride,
                    Some(&self.color_space),
                    bitmap_info,
                    Some(&provider),
                    std::ptr::null(),
                    false,
                    CGColorRenderingIntent::RenderingIntentDefault,
                )
            }) else {
                return false;
            };
            // SAFETY: `self.root_layer` and `self.layer` are live `CALayer` instances on the main
            // thread; `image` is a valid `CGImage` passed as `id` to `-[CALayer setContents:]`.
            unsafe {
                with_disabled_actions(|| {
                    let bounds: CGRect = msg_send![&*self.root_layer, bounds];
                    let frame: CGRect = msg_send![&*self.layer, frame];
                    if frame != bounds {
                        let _: () = msg_send![&*self.layer, setFrame: bounds];
                    }
                    let current_scale: f64 = msg_send![&*self.layer, contentsScale];
                    if (current_scale - upload.scale).abs() > f64::EPSILON {
                        let _: () = msg_send![&*self.layer, setContentsScale: upload.scale];
                    }
                    let ptr: *const AnyObject = (&*image as *const CGImage).cast();
                    let _: () = msg_send![&*self.layer, setContents: ptr];
                });
            }
            true
        }

        fn teardown(&mut self) {
            // SAFETY: `self.layer` is a live `CALayer` owned by this sink on the main thread.
            unsafe {
                with_disabled_actions(|| {
                    let nil: *const AnyObject = std::ptr::null();
                    let _: () = msg_send![&*self.layer, setContents: nil];
                    let _: () = msg_send![&*self.layer, removeFromSuperlayer];
                });
            }
        }
    }

    pub(crate) type Frames = MacFrames<CoreAnimationSink>;

    impl Frames {
        pub(crate) fn new(
            window: &winit::window::Window,
            alpha: bool,
            scale: f64,
            color_space: crate::MacColorSpace,
            anchor: crate::ResizeAnchor,
        ) -> Option<Self> {
            let sink = CoreAnimationSink::for_window(window, alpha, scale, color_space, anchor)?;
            Some(Self::with_sink(sink, alpha, scale, anchor))
        }

        pub(crate) fn layer(&self) -> &Retained<AnyObject> {
            self.sink.retained_layer()
        }

        #[cfg(test)]
        pub(super) fn for_root_layer_test(
            root_layer: Retained<AnyObject>,
            alpha: bool,
            scale: f64,
            color_space: crate::MacColorSpace,
            anchor: crate::ResizeAnchor,
        ) -> Option<Self> {
            let sink = CoreAnimationSink::from_root_layer(
                root_layer,
                alpha,
                scale,
                color_space,
                anchor,
            )?;
            Some(Self::with_sink(sink, alpha, scale, anchor))
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) use core_animation::Frames;

#[cfg(test)]
#[path = "macos_tests.rs"]
mod tests;
