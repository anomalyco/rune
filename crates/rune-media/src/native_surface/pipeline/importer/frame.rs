//! Per-source frame import for [`SurfaceImporter`]: pooled 2-slot CPU byte-frame rings with
//! optional dirty-rect sub-uploads, browser video copies, and platform imports that may defer on
//! a producer fence.

use super::super::byte_ring::{
    ByteRingPool, UploadPlan, byte_plane_formats, create_byte_textures, plan_subrect_upload,
    write_byte_frame_rect,
};
use super::super::supports_16bit_unorm;
use super::*;

impl SurfaceImporter {
    /// Trims idle platform copy pools (shrinking Windows `CopyRing`s from `COPY_SLOTS` down to 1).
    pub fn trim_unused(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.trim_unused_with(|_| false, None);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::native_surface::pipeline) fn trim_unused_with(
        &mut self,
        is_shown: impl Fn(usize) -> bool,
        completion: Option<&CompletionWorker>,
    ) {
        #[cfg(target_os = "windows")]
        {
            let current_gen = self.frame_gen.load(Ordering::Acquire);
            if let Some(shared) = &mut self.windows
                && shared.trim_idle_copies_with(current_gen, is_shown)
            {
                self.wake_completion(completion);
            }
        }
        #[cfg(not(target_os = "windows"))]
        let _ = (is_shown, completion);
    }

    #[cfg(any(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        feature = "web-video"
    ))]
    pub(in crate::native_surface::pipeline) fn current_frame_gen(&self) -> u64 {
        self.frame_gen.load(Ordering::Acquire)
    }

    #[cfg(any(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        feature = "web-video"
    ))]
    pub(in crate::native_surface::pipeline) fn has_cached_key(&self, key: usize) -> bool {
        self.cache.contains_key(&key)
    }

    #[cfg(any(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        feature = "web-video"
    ))]
    pub(in crate::native_surface::pipeline) fn is_cached_texture(
        &self,
        tex: &wgpu::Texture,
    ) -> bool {
        self.cache.values().any(|e| &e.imported.textures[0] == tex)
    }

    #[cfg(any(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        feature = "web-video"
    ))]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::native_surface::pipeline) fn import_for_draw_with_pool(
        &mut self,
        queue: &wgpu::Queue,
        staging: Option<&rune_staging::Staging>,
        byte_rings: &mut ByteRingPool,
        surface: &NativeSurface,
        frame: Arc<Frame>,
        revision: u64,
        byte_dirty: Option<&ByteFrameDirty>,
    ) -> Result<Option<Arc<Imported>>, String> {
        if !matches!(frame.source, Source::Bytes(_)) {
            return self.import_for_draw(queue, surface, frame);
        }
        let key = surface.key();
        if let Some(entry) = self.cache.get(&key)
            && Arc::ptr_eq(&entry.imported.frame, &frame)
        {
            return Ok(Some(entry.imported.clone()));
        }
        let prev = self.cache.get(&key).map(|e| (e.direct, e.last_direct_gen));
        match self.import_frame_inner(
            queue,
            staging,
            Some(byte_rings),
            key,
            frame.clone(),
            byte_dirty,
            true,
        ) {
            Ok(ImportResult::Ready(imported)) => {
                #[cfg(all(
                    not(target_arch = "wasm32"),
                    any(
                        target_os = "macos",
                        target_os = "linux",
                        target_os = "android",
                        target_os = "windows",
                        test
                    )
                ))]
                self.deferred.cancel(key);
                let imported = Arc::new(imported);
                let (direct, last_direct_gen) = prev.unwrap_or((false, 0));
                self.replace_cached(
                    key,
                    CachedImport {
                        imported: imported.clone(),
                        #[cfg(any(
                            target_os = "macos",
                            target_os = "linux",
                            target_os = "android",
                            target_os = "windows"
                        ))]
                        revision,
                        direct,
                        #[cfg(all(
                            target_arch = "wasm32",
                            target_os = "unknown",
                            feature = "web-video"
                        ))]
                        exported: false,
                        last_direct_gen,
                    },
                );
                #[cfg(not(any(
                    target_os = "macos",
                    target_os = "linux",
                    target_os = "android",
                    target_os = "windows"
                )))]
                let _ = revision;
                surface.set_error(None);
                Ok(Some(imported))
            }
            #[cfg(any(
                target_os = "macos",
                target_os = "linux",
                target_os = "android",
                target_os = "windows"
            ))]
            Ok(ImportResult::Deferred(step)) => {
                self.deferred.watch(key, surface.clone(), &frame, step);
                Ok(self.cache.get(&key).map(|e| e.imported.clone()))
            }
            Err(e) => {
                #[cfg(all(
                    not(target_arch = "wasm32"),
                    any(
                        target_os = "macos",
                        target_os = "linux",
                        target_os = "android",
                        target_os = "windows",
                        test
                    )
                ))]
                self.deferred.cancel(key);
                surface.set_error(Some(e.clone()));
                self.remove_cached(key);
                byte_rings.remove(key);
                Err(e)
            }
        }
    }

    #[cfg(any(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        feature = "web-video"
    ))]
    pub(in crate::native_surface::pipeline) fn import_with_pool(
        &mut self,
        queue: &wgpu::Queue,
        staging: Option<&rune_staging::Staging>,
        byte_rings: &mut ByteRingPool,
        surface: &NativeSurface,
        #[cfg(not(target_arch = "wasm32"))] completion: Option<&CompletionWorker>,
    ) -> Result<Option<ImportedSurface>, String> {
        #[cfg(not(target_arch = "wasm32"))]
        self.prune_stale_with(completion);
        #[cfg(target_arch = "wasm32")]
        self.prune_stale_inner();

        let key = surface.key();
        let Some((frame, mirrored, revision, byte_dirty)) = surface.latest_draw_snapshot() else {
            #[cfg(all(
                not(target_arch = "wasm32"),
                any(
                    target_os = "macos",
                    target_os = "linux",
                    target_os = "android",
                    target_os = "windows",
                    test
                )
            ))]
            self.deferred.cancel(key);
            byte_rings.remove(key);
            if self.remove_cached(key) {
                #[cfg(not(target_arch = "wasm32"))]
                drop(self.finish_prepare(Some(queue), completion));
            }
            return Ok(None);
        };

        let current_gen = *self.frame_gen.get_mut();
        if let Some(entry) = self.cache.get_mut(&key)
            && Arc::ptr_eq(&entry.imported.frame, &frame)
        {
            #[cfg(any(
                target_os = "macos",
                target_os = "linux",
                target_os = "android",
                target_os = "windows"
            ))]
            {
                entry.revision = revision;
            }
            entry.direct = true;
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
            {
                entry.exported = true;
            }
            entry.last_direct_gen = current_gen;
            let imported = entry.imported.clone();
            self.record_pending(&imported);
            return Ok(Some(ImportedSurface {
                imported,
                mirrored,
                revision,
            }));
        }

        match self.import_frame_inner(
            queue,
            staging,
            Some(byte_rings),
            key,
            frame.clone(),
            byte_dirty.as_ref(),
            false,
        ) {
            Ok(ImportResult::Ready(imported)) => {
                #[cfg(all(
                    not(target_arch = "wasm32"),
                    any(
                        target_os = "macos",
                        target_os = "linux",
                        target_os = "android",
                        target_os = "windows",
                        test
                    )
                ))]
                self.deferred.cancel(key);
                let imported = Arc::new(imported);
                self.replace_cached(
                    key,
                    CachedImport {
                        imported: imported.clone(),
                        #[cfg(any(
                            target_os = "macos",
                            target_os = "linux",
                            target_os = "android",
                            target_os = "windows"
                        ))]
                        revision,
                        direct: true,
                        #[cfg(all(
                            target_arch = "wasm32",
                            target_os = "unknown",
                            feature = "web-video"
                        ))]
                        exported: true,
                        last_direct_gen: current_gen,
                    },
                );
                surface.set_error(None);
                #[cfg(not(target_arch = "wasm32"))]
                if self.flush_platform() {
                    self.wake_completion(completion);
                }
                self.record_pending(&imported);
                Ok(Some(ImportedSurface {
                    imported,
                    mirrored,
                    revision,
                }))
            }
            #[cfg(any(
                target_os = "macos",
                target_os = "linux",
                target_os = "android",
                target_os = "windows"
            ))]
            Ok(ImportResult::Deferred(step)) => {
                self.deferred.watch(key, surface.clone(), &frame, step);
                if let Some(entry) = self.cache.get_mut(&key) {
                    entry.direct = true;
                    entry.last_direct_gen = current_gen;
                    let (imported, prev_rev) = (entry.imported.clone(), entry.revision);
                    self.record_pending(&imported);
                    Ok(Some(ImportedSurface {
                        imported,
                        mirrored,
                        revision: prev_rev,
                    }))
                } else {
                    Ok(None)
                }
            }
            Err(e) => {
                #[cfg(all(
                    not(target_arch = "wasm32"),
                    any(
                        target_os = "macos",
                        target_os = "linux",
                        target_os = "android",
                        target_os = "windows",
                        test
                    )
                ))]
                self.deferred.cancel(key);
                byte_rings.remove(key);
                surface.set_error(Some(e.clone()));
                if self.remove_cached(key) {
                    #[cfg(not(target_arch = "wasm32"))]
                    drop(self.finish_prepare(Some(queue), completion));
                }
                Err(e)
            }
        }
    }

    pub(super) fn import_frame(
        &mut self,
        queue: &wgpu::Queue,
        surface: usize,
        frame: Arc<Frame>,
        batch: bool,
    ) -> Result<ImportResult, String> {
        self.import_frame_inner(queue, None, None, surface, frame, None, batch)
    }

    #[allow(clippy::too_many_arguments)]
    fn import_frame_inner(
        &mut self,
        queue: &wgpu::Queue,
        staging: Option<&rune_staging::Staging>,
        byte_rings: Option<&mut ByteRingPool>,
        surface: usize,
        frame: Arc<Frame>,
        byte_dirty: Option<&ByteFrameDirty>,
        batch: bool,
    ) -> Result<ImportResult, String> {
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android")))]
        let _ = batch;
        let current_gen = *self.frame_gen.get_mut();
        let device = &self.device;
        let max_dim = self.max_texture_dimension_2d;
        let (textures, reusable, lease) = match &frame.source {
            // Checks the size itself, so every failure reaches the producer.
            #[cfg(target_os = "linux")]
            Source::Dmabuf(d) => {
                match linux::import(&mut self.linux, device, queue, surface, d, max_dim, batch)? {
                    fence::ImportStep::Ready((textures, reusable)) => (textures, reusable, None),
                    fence::ImportStep::Deferred(step) => return Ok(ImportResult::Deferred(step)),
                }
            }
            #[cfg(target_os = "android")]
            Source::HardwareBuffer(b) => {
                match android::import(&mut self.android, device, queue, surface, b, max_dim, batch)?
                {
                    fence::ImportStep::Ready((textures, lease)) => {
                        let reusable = lease.is_some();
                        (textures, reusable, lease)
                    }
                    fence::ImportStep::Deferred(step) => return Ok(ImportResult::Deferred(step)),
                }
            }
            _ if frame.size.iter().any(|v| *v > max_dim) => {
                return Err("video dimensions exceed this GPU device's texture limit".into());
            }
            Source::Bytes(b) => {
                let textures = if let Some(pool) = byte_rings {
                    pool.upload_frame(
                        device,
                        queue,
                        staging,
                        current_gen,
                        surface,
                        frame.id,
                        b,
                        byte_dirty,
                    )?
                } else {
                    if matches!(b.format, Format::P010Video | Format::P010Full)
                        && !supports_16bit_unorm(device)
                    {
                        return Err(
                            "10-bit P010 upload requires wgpu::Features::TEXTURE_FORMAT_16BIT_NORM on wgpu devices".into(),
                        );
                    }
                    let (formats, biplanar, swizzle_bgra) = byte_plane_formats(b.format);
                    let reused = self.cache.get(&surface).and_then(|entry| {
                        #[cfg(all(
                            target_arch = "wasm32",
                            target_os = "unknown",
                            feature = "web-video"
                        ))]
                        if entry.exported {
                            return None;
                        }
                        (Arc::strong_count(&entry.imported) == 1
                            && matches!(entry.imported.frame.source, Source::Bytes(_))
                            && entry.imported.frame.size == [b.width, b.height]
                            && entry.imported.frame.format == b.format)
                            .then(|| (entry.imported.textures.clone(), entry.imported.frame.id))
                    });
                    let mut scratch = Vec::new();
                    match reused {
                        Some((textures, prev_id)) => {
                            match plan_subrect_upload(
                                Some(prev_id),
                                None,
                                byte_dirty,
                                b.width,
                                b.height,
                            ) {
                                UploadPlan::None => {}
                                UploadPlan::Full => {
                                    write_byte_frame_rect(
                                        queue,
                                        staging,
                                        &mut scratch,
                                        &textures,
                                        b,
                                        swizzle_bgra,
                                        [0, 0, b.width, b.height],
                                    );
                                }
                                UploadPlan::SubRects { first, second } => {
                                    for &r in first.iter().chain(second.iter()) {
                                        write_byte_frame_rect(
                                            queue,
                                            staging,
                                            &mut scratch,
                                            &textures,
                                            b,
                                            swizzle_bgra,
                                            r,
                                        );
                                    }
                                }
                            }
                            textures
                        }
                        None => {
                            let (textures, _) =
                                create_byte_textures(device, b.width, b.height, formats, biplanar);
                            write_byte_frame_rect(
                                queue,
                                staging,
                                &mut scratch,
                                &textures,
                                b,
                                swizzle_bgra,
                                [0, 0, b.width, b.height],
                            );
                            textures
                        }
                    }
                };
                (textures, true, None)
            }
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
                    let mut desc =
                        super::super::descriptor(width, height, wgpu::TextureFormat::Rgba8Unorm);
                    // WebGPU requires RENDER_ATTACHMENT alongside COPY_DST for copyExternalImageToTexture.
                    desc.usage |=
                        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT;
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
                    wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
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
                let existing_size = cached.map(|entry| {
                    [
                        entry.imported.textures[0].width(),
                        entry.imported.textures[0].height(),
                    ]
                });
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
                        let canvas =
                            web::WebStagingCanvas::stage(&mut self.web_staging, img, live_size)?;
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
                        let mut desc = super::super::descriptor(
                            width,
                            height,
                            wgpu::TextureFormat::Rgba8Unorm,
                        );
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
                    wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                );
                ([tex.clone(), tex], true, None)
            }
            #[cfg(target_os = "macos")]
            Source::PixelBuffer(b) => {
                if self.macos.is_none() {
                    self.macos = Some(macos::Importer::new(device)?);
                }
                match objc2::rc::autoreleasepool(|_| {
                    self.macos
                        .as_ref()
                        .unwrap()
                        .import(queue, b, frame.format, frame.size)
                })? {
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
                let step = if batch {
                    importer.import_batched(queue, surface, t, current_gen)?
                } else {
                    importer.import(queue, surface, t)?
                };
                match step {
                    fence::ImportStep::Ready((textures, lease)) => {
                        let r = lease.is_some();
                        (textures, r, lease)
                    }
                    fence::ImportStep::Deferred(step) => return Ok(ImportResult::Deferred(step)),
                }
            }
            #[cfg(target_os = "windows")]
            Source::Decoded(planes, value) => {
                if self.windows.is_none() {
                    self.windows = Some(windows::Importer::new(device)?);
                }
                (
                    self.windows
                        .as_mut()
                        .unwrap()
                        .import_decoded(queue, planes, *value)?,
                    true,
                    None,
                )
            }
        };
        Ok(ImportResult::Ready(Imported {
            frame,
            textures,
            reusable,
            _lease: lease,
        }))
    }
}

pub(super) enum ImportResult {
    Ready(Imported),
    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "android",
        target_os = "windows"
    ))]
    Deferred(fence::WaitStep),
}
