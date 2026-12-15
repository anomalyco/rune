//! Zero-vtable `Queue`, `Surface`, `SurfaceTexture`, `CurrentSurfaceTexture`, and `util`
//! helpers for `metal::exports`.

#![allow(unsafe_code)]

use core::fmt;
use std::sync::Arc;

use objc2::runtime::AnyObject;

use crate::types::{
    BufferAddress, BufferSize, DisplayHdrInfo, Extent3d, SubmissionIndex, SurfaceCapabilities,
    SurfaceConfiguration, SurfaceTarget, TexelCopyBufferLayout, TexelCopyTextureInfo,
};

use super::super::queue::MetalQueue;
use super::super::submit::Callback;
use super::super::surface::{MetalOutput, MetalSurface};
use super::command::CommandBuffer;
use super::convert;
use super::resources::{Buffer, QueueWriteBufferView, Texture};
use super::{Adapter, Device};

#[derive(Clone)]
pub struct Queue(pub(super) Arc<MetalQueue>);

impl fmt::Debug for Queue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MetalExportQueue")
    }
}

impl Queue {
    pub fn write_buffer(&self, buffer: &Buffer, offset: BufferAddress, data: &[u8]) {
        if buffer.is_mapped_or_pending() {
            self.0.0.report(
                wgpu::ErrorFilter::Validation,
                "Queue::write_buffer: cannot write to a mapped or pending-map buffer".into(),
            );
            return;
        }
        self.0.write_buffer_direct(&buffer.raw, offset, data);
    }

    #[must_use]
    pub fn write_buffer_with<'a>(
        &'a self,
        buffer: &'a Buffer,
        offset: BufferAddress,
        size: BufferSize,
    ) -> Option<QueueWriteBufferView<'a>> {
        let len = usize::try_from(size.get()).ok()?;
        if offset.checked_add(size.get())? > buffer.size() {
            return None;
        }
        Some(QueueWriteBufferView::new(self, buffer, offset, len))
    }

    pub fn write_texture(
        &self,
        texture: TexelCopyTextureInfo<&Texture>,
        data: &[u8],
        layout: TexelCopyBufferLayout,
        size: Extent3d,
    ) {
        self.0.write_texture_direct(
            texture.texture.raw.raw.clone(),
            convert::to_wgpu_aspect(texture.aspect),
            texture.mip_level,
            convert::to_wgpu_origin(texture.origin),
            data,
            convert::to_wgpu_texel_layout(layout),
            convert::to_wgpu_extent(size),
        );
    }

    pub fn submit<I: IntoIterator<Item = CommandBuffer>>(&self, command_buffers: I) -> SubmissionIndex {
        let mut last = 0u64;
        for cb in command_buffers {
            if cb.used_buffers.iter().any(Buffer::is_mapped_or_pending) {
                self.0.0.report(
                    wgpu::ErrorFilter::Validation,
                    "Queue::submit: command buffer references a mapped or pending-map buffer".into(),
                );
                continue;
            }
            last = self.0.submit_direct(cb.raw);
            for (buf, mode, range, map_cb) in cb.deferred_maps {
                buf.slice(range).map_async(mode, map_cb);
            }
            for done in cb.work_done {
                self.0.0.after(Callback::Done(done));
            }
        }
        SubmissionIndex::new(last)
    }

    pub fn present(&self, texture: SurfaceTexture) {
        texture.present();
    }

    #[must_use]
    pub fn get_timestamp_period(&self) -> f32 {
        self.0.0.timestamp_period
    }

    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + Send + 'static) {
        self.0.0.after(Callback::Done(Box::new(callback)));
    }
}

#[derive(Debug)]
pub enum CurrentSurfaceTexture {
    Success(SurfaceTexture),
    Suboptimal(SurfaceTexture),
    Timeout,
    Occluded,
    Outdated,
    Lost,
    Validation,
}

pub struct SurfaceTexture {
    pub texture: Texture,
    pub suboptimal: bool,
    queue: Option<Arc<MetalQueue>>,
    output: Option<MetalOutput>,
}

impl PartialEq for SurfaceTexture { fn eq(&self, o: &Self) -> bool { self.texture == o.texture && self.suboptimal == o.suboptimal } }
impl Eq for SurfaceTexture {}
impl fmt::Debug for SurfaceTexture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetalExportSurfaceTexture")
            .field("suboptimal", &self.suboptimal)
            .finish()
    }
}

impl SurfaceTexture {
    /// Presents this drawable via the native Metal queue (`MTLCommandBuffer::presentDrawable:`
    /// or synchronous Core Animation transaction).
    pub fn present(mut self) {
        if let (Some(queue), Some(output)) = (self.queue.take(), self.output.take()) {
            queue.present_direct(&output);
        }
    }
}

/// Concrete Metal presentation surface retaining any owned window target until AFTER
/// `MetalSurface` (and its KVO-synchronized `CAMetalLayer`) is dropped.
pub struct Surface<'window> {
    pub(crate) raw: MetalSurface,
    pub(super) bound: std::sync::Mutex<Option<Arc<MetalQueue>>>,
    pub(super) _target: Option<SurfaceTarget<'window>>,
}

impl fmt::Debug for Surface<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MetalExportSurface")
    }
}

impl Surface<'static> {
    /// Creates a concrete Metal surface directly from a non-null `CALayer` / `CAMetalLayer`
    /// pointer without going through `wgpu::SurfaceTargetUnsafe::CoreAnimationLayer`.
    ///
    /// # Safety
    /// `layer` must be a valid non-null `CALayer` / `CAMetalLayer` pointer outliving the surface.
    pub(crate) unsafe fn from_ca_layer(layer: *mut core::ffi::c_void) -> Result<Self, String> {
        let Some(ptr) = core::ptr::NonNull::new(layer) else {
            return Err("null CAMetalLayer pointer".into());
        };
        // SAFETY: caller guarantees `ptr` is a live `CALayer` / `CAMetalLayer`.
        let mtl_layer = unsafe { super::super::surface::from_ca_layer_direct(ptr) };
        Ok(Self {
            raw: super::super::surface::from_layer_direct(mtl_layer),
            bound: std::sync::Mutex::new(None),
            _target: None,
        })
    }
}

impl Surface<'_> {
    /// Direct borrow of the underlying `CAMetalLayer` without `as_hal` / `with_layer`.
    #[inline]
    #[must_use]
    pub fn layer(&self) -> &AnyObject {
        self.raw.layer()
    }

    #[must_use]
    pub fn get_capabilities(&self, _adapter: &Adapter) -> SurfaceCapabilities {
        convert::from_wgpu_surface_caps(super::super::surface::capabilities_direct())
    }

    #[must_use]
    pub fn get_default_config(
        &self,
        adapter: &Adapter,
        width: u32,
        height: u32,
    ) -> Option<SurfaceConfiguration> {
        let caps = self.get_capabilities(adapter);
        Some(SurfaceConfiguration {
            usage: crate::types::TextureUsages::RENDER_ATTACHMENT,
            format: *caps.formats.first()?,
            color_space: Default::default(),
            width,
            height,
            present_mode: *caps.present_modes.first()?,
            desired_maximum_frame_latency: 2,
            alpha_mode: *caps.alpha_modes.first()?,
            view_formats: Vec::new(),
        })
    }

    #[must_use]
    pub fn display_hdr_info(&self, _adapter: &Adapter) -> DisplayHdrInfo {
        convert::from_wgpu_hdr_info(super::super::surface::display_hdr_info_direct(self.raw.layer()))
    }

    pub fn configure(&self, device: &Device, config: &SurfaceConfiguration) {
        if device.0.shared.error_hub.is_destroyed_or_lost() {
            return;
        }
        let wgpu_cfg = convert::to_wgpu_surface_config(config);
        self.raw.configure_direct(&device.0, &wgpu_cfg);
        *self.bound.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Arc::new(MetalQueue(device.0.shared.clone())));
    }

    #[must_use]
    pub fn get_current_texture(&self) -> CurrentSurfaceTexture {
        let queue = self.bound.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let (tex, status, output) = self.raw.get_current_texture_direct();
        match (tex, status) {
            (Some(t), wgpu::SurfaceStatus::Good) => CurrentSurfaceTexture::Success(SurfaceTexture {
                texture: Texture::new(t),
                suboptimal: false,
                queue,
                output: Some(output),
            }),
            (Some(t), wgpu::SurfaceStatus::Suboptimal) => {
                CurrentSurfaceTexture::Suboptimal(SurfaceTexture {
                    texture: Texture::new(t),
                    suboptimal: true,
                    queue,
                    output: Some(output),
                })
            }
            (_, wgpu::SurfaceStatus::Timeout) => CurrentSurfaceTexture::Timeout,
            (_, wgpu::SurfaceStatus::Occluded) => CurrentSurfaceTexture::Occluded,
            (_, wgpu::SurfaceStatus::Outdated) => CurrentSurfaceTexture::Outdated,
            (_, wgpu::SurfaceStatus::Validation) => CurrentSurfaceTexture::Validation,
            (_, wgpu::SurfaceStatus::Lost) | (None, _) => CurrentSurfaceTexture::Lost,
        }
    }
}

/// Utility compatibility helpers matching `wgpu::util`.
pub mod util {
    use crate::types::{BufferDescriptor, BufferUsages, Label};

    use super::{Buffer, Device};

    #[derive(Clone, Debug)]
    pub struct BufferInitDescriptor<'a> {
        pub label: Label<'a>,
        pub contents: &'a [u8],
        pub usage: BufferUsages,
    }

    pub trait DeviceExt {
        fn create_buffer_init(&self, descriptor: &BufferInitDescriptor<'_>) -> Buffer;
    }

    impl DeviceExt for Device {
        fn create_buffer_init(&self, descriptor: &BufferInitDescriptor<'_>) -> Buffer {
            let len = descriptor.contents.len() as u64;
            let padded = (len + 3) & !3;
            let buffer = self.create_buffer(&BufferDescriptor {
                label: descriptor.label,
                size: padded,
                usage: descriptor.usage,
                mapped_at_creation: true,
            });
            if padded > 0 {
                if let Ok(mut view) = buffer.slice(..padded).get_mapped_range_mut() {
                    view[..descriptor.contents.len()].copy_from_slice(descriptor.contents);
                    view[descriptor.contents.len()..].fill(0);
                }
            }
            buffer.unmap();
            buffer
        }
    }
}