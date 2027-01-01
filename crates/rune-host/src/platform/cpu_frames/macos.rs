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
#[doc(hidden)] pub const MAX_FRAME_BYTES: usize = 256 * 1024 * 1024;

/// Maximum side length accepted for a macOS CPU frame buffer (matches `CPU_MAX_SURFACE_DIM`).
#[doc(hidden)] pub const MAX_FRAME_DIM: u32 = 16_384;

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
#[doc(hidden)] pub const fn bitmap_info_bits(alpha: bool) -> u32 {
    BYTE_ORDER_32_LITTLE | if alpha { ALPHA_PREMULTIPLIED_FIRST } else { ALPHA_NONE_SKIP_FIRST }
}

/// Checked byte length for a tightly packed BGRA8 frame of `size`, or `None` on overflow or past
/// [`MAX_FRAME_BYTES`].
#[doc(hidden)] pub fn frame_len(size: (u32, u32)) -> Option<usize> {
    let stride = (size.0 as usize).checked_mul(4)?;
    let len = stride.checked_mul(size.1 as usize)?;
    (len <= MAX_FRAME_BYTES).then_some(len)
}

/// Filters out non-finite or non-positive backing scales.
#[doc(hidden)] pub fn sanitize_scale(scale: f64) -> Option<f64> {
    (scale.is_finite() && scale > 0.0).then_some(scale)
}

/// Descriptor of one BGRA8 frame handed to a macOS layer sink.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct FrameUpload<'a> {
    #[doc(hidden)] pub bytes: &'a [u8],
    #[doc(hidden)] pub width: u32,
    #[doc(hidden)] pub height: u32,
    #[doc(hidden)] pub stride: usize,
    #[doc(hidden)] pub scale: f64,
    #[doc(hidden)] pub alpha: bool,
    #[doc(hidden)] pub bitmap_info: u32,
}

/// Seam between [`MacFrames`]'s buffer/damage state and Core Animation presentation.
#[doc(hidden)] pub trait LayerSink {
    fn set_scale(&mut self, scale: f64);
    fn set_anchor(&mut self, anchor: crate::ResizeAnchor);
    fn set_alpha(&mut self, alpha: bool);
    fn present(&mut self, upload: FrameUpload<'_>) -> bool;
    fn teardown(&mut self);
}

/// Stateful macOS CPU frame buffer backed by `S` (`CoreAnimationSink` on macOS, recording fake in
/// unit tests).
#[doc(hidden)] pub struct MacFrames<S: LayerSink> {
    #[doc(hidden)] pub sink: S,
    #[doc(hidden)] pub buffer: Vec<u8>,
    #[doc(hidden)] pub size: (u32, u32),
    #[doc(hidden)] pub scale: f64,
    #[doc(hidden)] pub alpha: bool,
    #[doc(hidden)] pub anchor: crate::ResizeAnchor,
    /// Whether `buffer` holds the frame painted last.
    #[doc(hidden)] pub painted: bool,
}

impl<S: LayerSink> MacFrames<S> {
    #[doc(hidden)] pub fn with_sink(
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

    #[doc(hidden)] pub fn has_alpha(&self) -> bool { self.alpha }

    #[doc(hidden)] pub fn set_scale(&mut self, scale: f64) {
        let Some(scale) = sanitize_scale(scale) else { return };
        if (scale - self.scale).abs() > f64::EPSILON {
            self.scale = scale;
            self.sink.set_scale(scale);
        }
    }

    #[doc(hidden)] pub fn set_anchor(&mut self, anchor: crate::ResizeAnchor) {
        if self.anchor != anchor {
            self.anchor = anchor;
            self.sink.set_anchor(anchor);
        }
    }

    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
    #[doc(hidden)] pub fn set_alpha(&mut self, alpha: bool) -> bool {
        if self.alpha == alpha {
            return false;
        }
        self.alpha = alpha;
        self.sink.set_alpha(alpha);
        true
    }

    #[doc(hidden)] pub fn begin(&mut self, size: (u32, u32)) -> Option<Canvas<'_>> {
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
    #[doc(hidden)] pub fn stride(&self) -> usize { self.size.0 as usize * 4 }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub fn painted_size(&self) -> Option<(u32, u32)> { self.painted.then_some(self.size) }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub fn scale(&self) -> f64 { self.scale }

    #[doc(hidden)] pub fn present(&mut self, put: Put<'_>) -> bool {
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

    #[doc(hidden)] pub fn forget(&mut self) { self.painted = false; }

    #[doc(hidden)] pub fn last(&self) -> Option<(Vec<u8>, (u32, u32))> {
        self.painted.then(|| (self.buffer.clone(), self.size))
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn sink(&self) -> &S { &self.sink }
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

    #[doc(hidden)] pub struct CoreAnimationSink {
        #[doc(hidden)] pub root_layer: Retained<AnyObject>,
        #[doc(hidden)] pub layer: Retained<AnyObject>,
        #[doc(hidden)] pub color_space: CfRef<CGColorSpace>,
    }

    impl CoreAnimationSink {
        #[doc(hidden)] pub fn from_root_layer(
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
                    crate::platform::macos::disable_layer_actions(&layer);
                    let (): () = msg_send![&*layer, setOpaque: objc_bool(!alpha)];
                    let (): () = msg_send![&*layer, setNeedsDisplayOnBoundsChange: NO];
                    let (): () = msg_send![&*layer, setZPosition: crate::app::shell_hooks::CONTENT_LAYER_Z_POSITION];
                    let bounds: CGRect = msg_send![&*root_layer, bounds];
                    let (): () = msg_send![&*layer, setFrame: bounds];
                    let (): () = msg_send![&*root_layer, addSublayer: &*layer];
                    crate::platform::macos::set_layer_contents_gravity(&layer, anchor);
                    let (): () = msg_send![&*layer, setContentsScale: scale];
                });
            }
            Some(Self { root_layer, layer, color_space })
        }

        #[doc(hidden)] pub fn for_view(
            view: &rune_objc::app_kit::NSView,
            alpha: bool,
            scale: f64,
            color_space: crate::MacColorSpace,
            anchor: crate::ResizeAnchor,
        ) -> Option<Self> {
            view.set_wants_layer(true);
            let root_layer = view.layer().map(|layer| {
                // SAFETY: `CALayer` is an Objective-C object; `cast` preserves the `+1` retain count.
                unsafe { layer.cast::<AnyObject>() }
            });
            Self::from_root_layer(root_layer?, alpha, scale, color_space, anchor)
        }

        #[doc(hidden)] pub fn for_window(
            window: &winit::window::Window,
            alpha: bool,
            scale: f64,
            color_space: crate::MacColorSpace,
            anchor: crate::ResizeAnchor,
        ) -> Option<Self> {
            let view = crate::platform::macos::content_view(window)?;
            Self::for_view(&view, alpha, scale, color_space, anchor)
        }

        #[doc(hidden)] pub fn retained_layer(&self) -> &Retained<AnyObject> { &self.layer }

        #[cfg(any(test, feature = "test-hooks"))]
        #[doc(hidden)] pub fn layer(&self) -> &AnyObject { &self.layer }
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
                    crate::platform::macos::set_layer_contents_gravity(&self.layer, anchor);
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

    #[doc(hidden)] pub type Frames = MacFrames<CoreAnimationSink>;

    impl Frames {
        #[doc(hidden)] pub fn new(
            window: &winit::window::Window,
            alpha: bool,
            scale: f64,
            color_space: crate::MacColorSpace,
            anchor: crate::ResizeAnchor,
        ) -> Option<Self> {
            let sink = CoreAnimationSink::for_window(window, alpha, scale, color_space, anchor)?;
            Some(Self::with_sink(sink, alpha, scale, anchor))
        }

        /// Attaches a dedicated `CALayer` sublayer directly to a live `NSView` (such as a native
        /// popup `NSPanel`'s content view) on the AppKit main thread.
        #[doc(hidden)] pub fn new_for_view(
            view: &rune_objc::app_kit::NSView,
            alpha: bool,
            scale: f64,
            color_space: crate::MacColorSpace,
            anchor: crate::ResizeAnchor,
        ) -> Option<Self> {
            let sink = CoreAnimationSink::for_view(view, alpha, scale, color_space, anchor)?;
            Some(Self::with_sink(sink, alpha, scale, anchor))
        }

        #[doc(hidden)] pub fn layer(&self) -> &Retained<AnyObject> {
            self.sink.retained_layer()
        }

        #[cfg(any(test, feature = "test-hooks"))]
        #[doc(hidden)] pub fn for_root_layer_test(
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
#[doc(hidden)] pub use core_animation::Frames;
