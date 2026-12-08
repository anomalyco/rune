//! The CAMetalLayer a surface presents into, and its drawables. The layer comes from
//! raw-window-metal as wgpu-hal's does: a sublayer of the view's layer that follows the view's
//! bounds and the screen's scale as they change.

#![allow(unsafe_code)]

use std::sync::Arc;

use objc2_core_foundation::CGSize;
use objc2_quartz_core::{CALayer, CAMetalDrawable, CAMetalLayer};
use objc2::rc::{Retained, autoreleasepool};
use parking_lot::Mutex;
use raw_window_metal::Layer;
use wgpu::custom::*;

use super::format::try_pixel_format;
use super::resource::{MetalTexture, TextureRaw};
use super::{MetalDevice, Obj, Shared, send_sync};

#[derive(Debug)]
pub(crate) struct MetalSurface {
    layer: Retained<CAMetalLayer>,
    configured: Mutex<Option<(Arc<Shared>, wgpu::TextureFormat)>>,
}

#[derive(Debug)]
pub(crate) struct MetalOutput {
    pub(super) drawable: Option<Obj<dyn CAMetalDrawable>>,
    /// The layer's `presentsWithTransaction` when the drawable was acquired.
    pub(super) transaction: bool,
    shared: Option<Arc<Shared>>,
}

send_sync!(MetalSurface, MetalOutput);

/// A surface on a CAMetalLayer as given, or on one filling an AppKit or UIKit view (on the main thread).
pub(super) unsafe fn create(target: wgpu::SurfaceTargetUnsafe) -> DispatchSurface {
    // SAFETY: the caller hands a live layer or view.
    let layer = unsafe {
        match target {
            wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer) => Layer::from_ca_layer(std::ptr::NonNull::new(layer).expect("a CALayer")),
            wgpu::SurfaceTargetUnsafe::RawHandle { raw_window_handle: wgpu::rwh::RawWindowHandle::AppKit(handle), .. } => Layer::from_ns_view(handle.ns_view),
            wgpu::SurfaceTargetUnsafe::RawHandle { raw_window_handle: wgpu::rwh::RawWindowHandle::UiKit(handle), .. } => Layer::from_ui_view(handle.ui_view),
            _ => panic!("RUNE_GPU_BACKEND=metal needs an AppKit or UIKit view or a CALayer"),
        }
    };
    // SAFETY: `into_raw` hands over its retain of a CAMetalLayer.
    let layer = unsafe { Retained::from_raw(layer.into_raw().as_ptr().cast::<CAMetalLayer>()) }.expect("a CAMetalLayer");
    DispatchSurface::custom(MetalSurface { layer, configured: Mutex::new(None) })
}

impl MetalSurface {
    pub(super) fn layer(&self) -> &CAMetalLayer { &self.layer }
}

/// The `NSWindow` hosting `layer`: the first ancestor layer whose delegate answers `window` is
/// the backing `NSView`, and its window is the one. Other delegates are skipped.
#[cfg(target_os = "macos")]
pub(super) fn hosting_window(layer: &CALayer) -> Option<Retained<objc2::runtime::NSObject>> {
    use objc2::runtime::NSObjectProtocol;
    use objc2::{Message, msg_send, sel};
    let mut current = Some(layer.retain());
    while let Some(layer) = current {
        if let Some(delegate) = layer.delegate()
            && delegate.respondsToSelector(sel!(window))
        {
            // SAFETY: a layer's delegate that answers `window` is its NSView.
            return unsafe { msg_send![&*delegate, window] };
        }
        current = layer.superlayer();
    }
    None
}

/// Whether the window hosting `layer` is fully covered or hidden, where `nextDrawable` would
/// wait out its timeout for a vsync that never comes. On iOS the host stops its display link
/// while the app is in the background, so there is nothing to check.
#[cfg(target_os = "macos")]
fn occluded(layer: &CALayer) -> bool {
    const VISIBLE: usize = 1 << 1;
    let Some(window) = hosting_window(layer) else { return false };
    if !objc2::runtime::NSObjectProtocol::respondsToSelector(&*window, objc2::sel!(occlusionState)) { return false }
    // SAFETY: `occlusionState` is an NSWindow property returning NSWindowOcclusionState.
    let state: usize = unsafe { objc2::msg_send![&*window, occlusionState] };
    state & VISIBLE == 0
}

#[cfg(not(target_os = "macos"))]
fn occluded(_: &CALayer) -> bool { false }

impl SurfaceInterface for MetalSurface {
    fn get_capabilities(&self, _: &DispatchAdapter) -> wgpu::SurfaceCapabilities {
        use wgpu::TextureFormat as F;
        let formats = vec![F::Bgra8Unorm, F::Bgra8UnormSrgb, F::Rgba16Float, F::Rgb10a2Unorm];
        wgpu::SurfaceCapabilities {
            format_capabilities: formats
                .iter()
                .map(|&format| {
                    let mut color_spaces = wgpu::SurfaceColorSpaces::SRGB;
                    if format == F::Rgba16Float {
                        color_spaces |= wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR
                            | wgpu::SurfaceColorSpaces::EXTENDED_SRGB;
                    }
                    wgpu::SurfaceFormatCapabilities { format, color_spaces }
                })
                .collect(),
            formats,
            present_modes: vec![wgpu::PresentMode::Fifo, wgpu::PresentMode::Immediate],
            alpha_modes: vec![wgpu::CompositeAlphaMode::Opaque, wgpu::CompositeAlphaMode::PostMultiplied],
            usages: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        }
    }

    fn configure(&self, device: &DispatchDevice, config: &wgpu::SurfaceConfiguration) {
        let device = device.as_custom::<MetalDevice>().expect("a Metal device");
        if !matches!(
            config.color_space,
            wgpu::SurfaceColorSpace::Auto
                | wgpu::SurfaceColorSpace::Srgb
                | wgpu::SurfaceColorSpace::ExtendedSrgbLinear
                | wgpu::SurfaceColorSpace::ExtendedSrgb
        ) {
            device.shared.report(
                wgpu::ErrorFilter::Validation,
                format!("RUNE_GPU_BACKEND=metal: surface color space {:?}", config.color_space),
            );
            return;
        }
        let mtl_format = if config.format.is_compressed() {
            device.shared.report(
                wgpu::ErrorFilter::Validation,
                format!("compressed texture format {:?} cannot be used as a surface format", config.format),
            );
            return;
        } else if let Some(fmt) = try_pixel_format(config.format) {
            fmt
        } else {
            device.shared.report(
                wgpu::ErrorFilter::Validation,
                super::unsupported_message(format_args!("surface format {:?}", config.format)),
            );
            return;
        };
        *self.configured.lock() = Some((device.shared.clone(), config.format));
        let layer = &self.layer;
        layer.setDevice(Some(&device.shared.device));
        // Preserve the colour space the window gave the layer (`pin_contents_top_left`) for
        // default sRGB / Auto configurations: `setPixelFormat` resets `colorspace` to the
        // format's default (sRGB for 8-bit formats), which would otherwise silently re-tag an
        // `Unmanaged` layer on resize. Extended-range configurations explicitly tag the layer
        // and opt into EDR on macOS so Core Animation keeps wide-gamut values outside [0, 1].
        let colorspace = layer.colorspace();
        layer.setPixelFormat(mtl_format);
        match config.color_space {
            wgpu::SurfaceColorSpace::Auto | wgpu::SurfaceColorSpace::Srgb => {
                layer.setColorspace(colorspace.as_deref());
                #[cfg(target_os = "macos")]
                if layer.wantsExtendedDynamicRangeContent() {
                    layer.setWantsExtendedDynamicRangeContent(false);
                }
            }
            wgpu::SurfaceColorSpace::ExtendedSrgbLinear => {
                #[cfg(target_os = "macos")]
                if !layer.wantsExtendedDynamicRangeContent() {
                    layer.setWantsExtendedDynamicRangeContent(true);
                }
                // SAFETY: `kCGColorSpaceExtendedLinearSRGB` is a CoreGraphics static constant.
                let space = objc2_core_graphics::CGColorSpace::with_name(Some(unsafe {
                    objc2_core_graphics::kCGColorSpaceExtendedLinearSRGB
                }));
                layer.setColorspace(space.as_deref());
            }
            wgpu::SurfaceColorSpace::ExtendedSrgb => {
                #[cfg(target_os = "macos")]
                if !layer.wantsExtendedDynamicRangeContent() {
                    layer.setWantsExtendedDynamicRangeContent(true);
                }
                // SAFETY: `kCGColorSpaceExtendedSRGB` is a CoreGraphics static constant.
                let space = objc2_core_graphics::CGColorSpace::with_name(Some(unsafe {
                    objc2_core_graphics::kCGColorSpaceExtendedSRGB
                }));
                layer.setColorspace(space.as_deref());
            }
            _ => unreachable!(),
        }
        layer.setFramebufferOnly(config.usage == wgpu::TextureUsages::RENDER_ATTACHMENT);
        match config.alpha_mode {
            wgpu::CompositeAlphaMode::Opaque => layer.setOpaque(true),
            wgpu::CompositeAlphaMode::PostMultiplied => layer.setOpaque(false),
            _ => {}
        }
        layer.setMaximumDrawableCount(config.desired_maximum_frame_latency.clamp(1, 2) as usize + 1);
        layer.setDrawableSize(CGSize::new(f64::from(config.width), f64::from(config.height)));
        // iOS layers are always display-synced, and keep the drawable timeout as wgpu-hal does: with
        // no occlusion check, a host that misses a background transition gets a skipped frame
        // rather than a main thread waiting forever.
        #[cfg(target_os = "macos")]
        {
            layer.setAllowsNextDrawableTimeout(false);
            layer.setDisplaySyncEnabled(!matches!(config.present_mode, wgpu::PresentMode::Immediate | wgpu::PresentMode::AutoNoVsync));
        }
    }

    fn get_current_texture(&self) -> (Option<DispatchTexture>, wgpu::SurfaceStatus, DispatchSurfaceOutputDetail) {
        let (shared, format) = match self.configured.lock().clone() {
            Some((shared, format)) => (Some(shared), format),
            None => (None, wgpu::TextureFormat::Bgra8Unorm),
        };
        let none = |status, shared| (None, status, DispatchSurfaceOutputDetail::custom(MetalOutput { drawable: None, transaction: false, shared }));
        if occluded(&self.layer) { return none(wgpu::SurfaceStatus::Occluded, shared) }
        if let Some(shared) = &shared {
            // Drop completed `CAMetalDrawable`s before asking the layer for a new one.
            shared.reap();
            shared.pace();
        }
        let Some((drawable, raw_texture)) = autoreleasepool(|_| {
            let drawable = self.layer.nextDrawable()?;
            let texture = drawable.texture();
            Some((drawable, texture))
        }) else {
            return none(wgpu::SurfaceStatus::Timeout, shared);
        };
        let texture = MetalTexture { raw: Arc::new(TextureRaw::drawable(raw_texture, format)), shared: None };
        let output = MetalOutput { drawable: Some(drawable), transaction: self.layer.presentsWithTransaction(), shared };
        (Some(DispatchTexture::custom(texture)), wgpu::SurfaceStatus::Good, DispatchSurfaceOutputDetail::custom(output))
    }
}

impl SurfaceOutputDetailInterface for MetalOutput {
    fn texture_discard(&self) {
        if let Some(shared) = &self.shared { shared.flush(); }
    }
    fn texture_release(&self) {}
}
