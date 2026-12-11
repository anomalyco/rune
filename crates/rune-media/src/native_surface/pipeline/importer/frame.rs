//! Per-source frame import for [`SurfaceImporter`]: CPU uploads, browser video copies, and
//! platform imports that may defer on a producer fence.

use super::super::{supports_16bit_unorm, upload};
use super::*;

impl SurfaceImporter {
    pub(super) fn import_frame(
        &mut self,
        queue: &wgpu::Queue,
        surface: usize,
        frame: Arc<Frame>,
        batch: bool,
    ) -> Result<ImportResult, String> {
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android", all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))))]
        let _ = surface;
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android")))]
        let _ = batch;
        let device = &self.device;
        let max_dim = self.max_texture_dimension_2d;
        let (textures, reusable, lease) = match &frame.source {
            // Checks the size itself, so every failure reaches the producer.
            #[cfg(target_os = "linux")]
            Source::Dmabuf(d) => match linux::import(&mut self.linux, device, queue, surface, d, max_dim, batch)? {
                fence::ImportStep::Ready((textures, reusable)) => (textures, reusable, None),
                fence::ImportStep::Deferred(step) => return Ok(ImportResult::Deferred(step)),
            },
            #[cfg(target_os = "android")]
            Source::HardwareBuffer(b) => match android::import(&mut self.android, device, queue, surface, b, max_dim, batch)? {
                fence::ImportStep::Ready((textures, lease)) => {
                    let reusable = lease.is_some();
                    (textures, reusable, lease)
                }
                fence::ImportStep::Deferred(step) => return Ok(ImportResult::Deferred(step)),
            },
            _ if frame.size.iter().any(|v| *v > max_dim) => {
                return Err("video dimensions exceed this GPU device's texture limit".into());
            }
            Source::Bytes(b) => match b.format {
                Format::Bgra => {
                    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
                    let a = {
                        // WebGL2 lacks GL_BGRA in texSubImage2D; swizzle into Rgba8Unorm so
                        // placeholders and ByteFrames work identically on WebGPU and WebGL2.
                        let mut rgba = b.planes[0].clone();
                        for px in rgba.as_chunks_mut::<4>().0 {
                            px.swap(0, 2);
                        }
                        upload(device, queue, b.width, b.height, wgpu::TextureFormat::Rgba8Unorm, &rgba)
                    };
                    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
                    let a = upload(device, queue, b.width, b.height, wgpu::TextureFormat::Bgra8Unorm, &b.planes[0]);
                    ([a.clone(), a], false, None)
                }
                Format::Rgba16Float => {
                    let a = upload(device, queue, b.width, b.height, wgpu::TextureFormat::Rgba16Float, &b.planes[0]);
                    ([a.clone(), a], false, None)
                }
                Format::Nv12Video | Format::Nv12Full => {
                    let a = upload(device, queue, b.width, b.height, wgpu::TextureFormat::R8Unorm, &b.planes[0]);
                    let c = upload(device, queue, b.width / 2, b.height / 2, wgpu::TextureFormat::Rg8Unorm, &b.planes[1]);
                    ([a, c], false, None)
                }
                Format::P010Video | Format::P010Full => {
                    if !supports_16bit_unorm(device) {
                        return Err(
                            "10-bit P010 upload requires wgpu::Features::TEXTURE_FORMAT_16BIT_NORM on wgpu devices"
                                .into(),
                        );
                    }
                    let a = upload(device, queue, b.width, b.height, wgpu::TextureFormat::R16Unorm, &b.planes[0]);
                    let c = upload(device, queue, b.width / 2, b.height / 2, wgpu::TextureFormat::Rg16Unorm, &b.planes[1]);
                    ([a, c], false, None)
                }
            },
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
            Source::WebVideo(wv) => {
                let video = wv.video();
                if video.ready_state() < 2 {
                    return Err("video frame is not yet decoded".into());
                }
                let [width, height] = frame.size;
                if [video.video_width(), video.video_height()] != frame.size {
                    return Err("video dimensions changed before upload".into());
                }
                let reusable_tex = self.cache.get(&surface).and_then(|entry| {
                    (!entry.exported && matches!(entry.imported.frame.source, Source::WebVideo(_)))
                        .then(|| &entry.imported.textures[0])
                        .filter(|tex| tex.width() == width && tex.height() == height)
                        .cloned()
                });
                let tex = reusable_tex.unwrap_or_else(|| {
                    let mut desc = super::super::descriptor(width, height, wgpu::TextureFormat::Rgba8Unorm);
                    // WebGPU requires RENDER_ATTACHMENT alongside COPY_DST for copyExternalImageToTexture.
                    desc.usage |= wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT;
                    device.create_texture(&desc)
                });
                queue.copy_external_image_to_texture(
                    &wgpu::CopyExternalImageSourceInfo {
                        source: wgpu::ExternalImageSource::HTMLVideoElement(video.clone()),
                        origin: wgpu::Origin2d::ZERO,
                        flip_y: false,
                    },
                    wgpu::CopyExternalImageDestInfo {
                        texture: &tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                        color_space: wgpu::PredefinedColorSpace::Srgb,
                        premultiplied_alpha: false,
                    },
                    wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                );
                ([tex.clone(), tex], true, None)
            }
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
            Source::WebExternal(img) => {
                let live_size = img.current_size()?;
                if live_size != frame.size {
                    return Err("web external image dimensions changed before upload".into());
                }
                let cached = self.cache.get(&surface);
                let existing_size = cached
                    .map(|entry| [entry.imported.textures[0].width(), entry.imported.textures[0].height()]);
                let existing_exported = cached.is_some_and(|entry| entry.exported);
                let existing_matches = cached.is_some_and(|entry| {
                    matches!(
                        entry.imported.frame.source,
                        Source::WebExternal(_) | Source::WebVideo(_)
                    )
                });
                let action = web::plan_texture_slot(
                    existing_size,
                    existing_exported,
                    existing_matches,
                    live_size,
                    max_dim,
                )?;
                let [width, height] = live_size;
                let source = match web::plan_gpu_upload_path(
                    img.kind(),
                    device.as_webgpu().is_some(),
                    img.flip_y(),
                    img.premultiplied_alpha(),
                ) {
                    web::WebGpuUploadPath::DirectCopy => img.to_wgpu_source()?,
                    web::WebGpuUploadPath::StageVia2dCanvas => {
                        let canvas = web::WebStagingCanvas::stage(&mut self.web_staging, img, live_size)?;
                        wgpu::ExternalImageSource::HTMLCanvasElement(canvas)
                    }
                };
                let tex = match action {
                    web::TextureSlotAction::Reuse { .. } => self
                        .cache
                        .get(&surface)
                        .expect("planned reuse requires cached texture")
                        .imported
                        .textures[0]
                        .clone(),
                    web::TextureSlotAction::Allocate { .. } => {
                        let mut desc =
                            super::super::descriptor(width, height, wgpu::TextureFormat::Rgba8Unorm);
                        // WebGPU requires RENDER_ATTACHMENT alongside COPY_DST for copyExternalImageToTexture.
                        desc.usage |=
                            wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT;
                        device.create_texture(&desc)
                    }
                };
                queue.copy_external_image_to_texture(
                    &wgpu::CopyExternalImageSourceInfo {
                        source,
                        origin: wgpu::Origin2d::ZERO,
                        flip_y: img.flip_y(),
                    },
                    wgpu::CopyExternalImageDestInfo {
                        texture: &tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                        color_space: wgpu::PredefinedColorSpace::Srgb,
                        premultiplied_alpha: img.premultiplied_alpha(),
                    },
                    wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                );
                ([tex.clone(), tex], true, None)
            }
            #[cfg(target_os = "macos")]
            Source::PixelBuffer(b) => {
                if self.macos.is_none() {
                    self.macos = Some(macos::Importer::new(device)?);
                }
                match objc2::rc::autoreleasepool(|_| self.macos.as_ref().unwrap().import(queue, b, frame.format, frame.size))? {
                    fence::ImportStep::Ready(textures) => (textures, false, None),
                    fence::ImportStep::Deferred(step) => return Ok(ImportResult::Deferred(step)),
                }
            }
            #[cfg(target_os = "windows")]
            Source::Shared(t) => {
                if self.windows.is_none() {
                    self.windows = Some(windows::Importer::new(device)?);
                }
                let importer = self.windows.as_mut().unwrap();
                let step = if batch { importer.import_batched(queue, surface, t)? } else { importer.import(queue, surface, t)? };
                match step {
                    fence::ImportStep::Ready((textures, lease)) => { let r = lease.is_some(); (textures, r, lease) }
                    fence::ImportStep::Deferred(step) => return Ok(ImportResult::Deferred(step)),
                }
            }
            #[cfg(target_os = "windows")]
            Source::Decoded(planes, value) => {
                if self.windows.is_none() {
                    self.windows = Some(windows::Importer::new(device)?);
                }
                (self.windows.as_mut().unwrap().import_decoded(queue, planes, *value)?, true, None)
            }
        };
        Ok(ImportResult::Ready(Imported { frame, textures, reusable, _lease: lease }))
    }
}

pub(super) enum ImportResult {
    Ready(Imported),
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "android", target_os = "windows"))]
    Deferred(fence::WaitStep),
}
