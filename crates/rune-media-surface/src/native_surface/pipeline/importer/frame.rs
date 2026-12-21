//! Per-source frame import for [`SurfaceImporter`]: pooled CPU byte-frame rings with optional
//! dirty-rect sub-uploads, browser video copies, and platform imports that may defer on a producer
//! fence.

use super::super::byte_ring::{
    ByteRingPool, byte_plane_formats, create_byte_textures, write_byte_frame_rect,
};
use super::super::supports_16bit_unorm;
use super::*;

impl SurfaceImporter {
    /// Trims idle platform copy pools (Windows `CopyRing` / Linux `CopyPool` down to 1 slot).
    pub fn trim_unused(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut evicted = Vec::new();
            self.trim_unused_with(|_| false, None, &mut evicted);
            if self.cache.is_empty() && !self.has_pending_submit() {
                self.completion.retire_when_idle();
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::native_surface::pipeline) fn trim_unused_with(
        &mut self,
        is_shown: impl Fn(usize) -> bool,
        completion: Option<&CompletionSlot>,
        evicted_out: &mut Vec<rune_gpu::Texture>,
    ) {
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let current_gen = self.frame_gen.load(Ordering::Acquire);
        #[cfg(target_os = "windows")]
        if let Some(shared) = &mut self.windows
            && shared.trim_idle_copies_with(current_gen, is_shown, evicted_out)
        {
            self.wake_completion(completion);
        }
        #[cfg(target_os = "linux")]
        if let Some(dmabuf) = &mut self.linux
            && dmabuf.trim_idle_copies_with(current_gen, is_shown, evicted_out)
        {
            self.wake_completion(completion);
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        let _ = (is_shown, completion, evicted_out);
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows", test))]
        {
            self.deferred.retire_when_idle();
        }
        #[cfg(target_os = "linux")]
        if !self.cache.values().any(|e| matches!(e.imported.frame.source, Source::Dmabuf(_)))
            && self.linux.as_mut().is_some_and(linux::Importer::retire_when_idle)
        {
            self.linux = None;
        }
        if self.cache.is_empty() {
            self.cache.shrink_to_fit();
        }
        let mut pending = self.pending_submit.lock().unwrap_or_else(|e| e.into_inner());
        if pending.is_empty() {
            pending.shrink_to_fit();
        }
    }

    #[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface"))]
    pub(in crate::native_surface::pipeline) fn current_frame_gen(&self) -> u64 {
        self.frame_gen.load(Ordering::Acquire)
    }

    #[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface"))]
    pub(in crate::native_surface::pipeline) fn has_cached_key(&self, key: usize) -> bool {
        self.cache.contains_key(&key)
    }

    #[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface"))]
    pub(in crate::native_surface::pipeline) fn is_cached_texture(
        &self,
        tex: &rune_gpu::Texture,
    ) -> bool {
        self.cache.values().any(|e| &e.imported.textures[0] == tex)
    }

    /// Imports `frame` for an internal `SurfaceRenderer` draw, returning `(imported, actual_rev,
    /// retired_texture)` where `actual_rev` is the revision of the frame **actually imported**
    /// (preserving a cached fallback's earlier revision while a newer fenced GPU frame is deferred).
    #[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface"))]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::native_surface::pipeline) fn import_for_draw_with_pool(
        &mut self,
        queue: &rune_gpu::Queue,
        staging: Option<&rune_staging::Staging>,
        byte_rings: &mut ByteRingPool,
        surface: &NativeSurface,
        frame: Arc<Frame>,
        revision: u64,
        byte_delta: Option<&ByteFrameDelta>,
    ) -> Result<Option<(Arc<Imported>, u64, Option<rune_gpu::Texture>)>, String> {
        let key = surface.key();
        if !matches!(frame.source, Source::Bytes(_)) {
            byte_rings.remove(key);
            let Some(imported) = self.import_for_draw(queue, surface, frame.clone())? else {
                return Ok(None);
            };
            let actual_rev = if Arc::ptr_eq(&imported.frame, &frame) {
                #[cfg(any(
                    target_os = "macos",
                    target_os = "ios",
                    target_os = "linux",
                    target_os = "android",
                    target_os = "windows"
                ))]
                if let Some(entry) = self.cache.get_mut(&key) {
                    entry.revision = revision;
                }
                revision
            } else {
                #[cfg(any(
                    target_os = "macos",
                    target_os = "ios",
                    target_os = "linux",
                    target_os = "android",
                    target_os = "windows"
                ))]
                {
                    self.cache.get(&key).map_or(revision, |e| e.revision)
                }
                #[cfg(not(any(
                    target_os = "macos",
                    target_os = "ios",
                    target_os = "linux",
                    target_os = "android",
                    target_os = "windows"
                )))]
                {
                    revision
                }
            };
            return Ok(Some((imported, actual_rev, None)));
        }

        let staging_lost = staging.map_or(0, rune_staging::Staging::lost);
        #[allow(irrefutable_let_patterns)]
        let staging_coherent = if let Source::Bytes(b) = &frame.source {
            if byte_rings.contains(key) {
                byte_rings.is_frame_valid(key, &frame, b, staging_lost)
            } else {
                staging_lost == 0
            }
        } else {
            true
        };
        if staging_coherent
            && let Some(entry) = self.cache.get_mut(&key)
            && Arc::ptr_eq(&entry.imported.frame, &frame)
        {
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "linux",
                target_os = "android",
                target_os = "windows"
            ))]
            {
                entry.revision = revision;
            }
            return Ok(Some((entry.imported.clone(), revision, None)));
        }
        let prev = self.cache.get(&key).map(|e| (e.direct, e.last_direct_gen));
        let mut retired = None;
        match self.import_frame_inner(
            queue,
            staging,
            Some(byte_rings),
            &mut retired,
            key,
            frame.clone(),
            byte_delta,
            true,
            false,
        ) {
            Ok(ImportResult::Ready(imported)) => {
                #[cfg(all(
                    not(target_arch = "wasm32"),
                    any(
                        target_os = "macos",
                        target_os = "ios",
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
                            target_os = "ios",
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
                surface.set_error(None);
                Ok(Some((imported, revision, retired)))
            }
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "linux",
                target_os = "android",
                target_os = "windows"
            ))]
            Ok(ImportResult::Deferred(step)) => {
                self.deferred.watch(key, surface.clone(), &frame, step);
                Ok(self
                    .cache
                    .get(&key)
                    .map(|e| (e.imported.clone(), e.revision, retired)))
            }
            Err(e) => {
                #[cfg(all(
                    not(target_arch = "wasm32"),
                    any(
                        target_os = "macos",
                        target_os = "ios",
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

    #[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface"))]
    pub(in crate::native_surface::pipeline) fn import_with_pool(
        &mut self,
        queue: &rune_gpu::Queue,
        staging: Option<&rune_staging::Staging>,
        byte_rings: &mut ByteRingPool,
        retired_out: &mut Option<rune_gpu::Texture>,
        surface: &NativeSurface,
        #[cfg(not(target_arch = "wasm32"))] completion: Option<&CompletionSlot>,
    ) -> Result<Option<ImportedSurface>, String> {
        #[cfg(not(target_arch = "wasm32"))]
        self.prune_stale_with(completion);
        #[cfg(target_arch = "wasm32")]
        self.prune_stale_inner();

        let key = surface.key();
        let Some((frame, mirrored, revision, byte_delta)) = surface.latest_draw_snapshot() else {
            #[cfg(all(
                not(target_arch = "wasm32"),
                any(
                    target_os = "macos",
                    target_os = "ios",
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
        let staging_lost = staging.map_or(0, rune_staging::Staging::lost);
        #[allow(irrefutable_let_patterns)]
        let staging_coherent = if let Source::Bytes(b) = &frame.source {
            if byte_rings.contains(key) {
                byte_rings.is_frame_valid(key, &frame, b, staging_lost)
            } else {
                staging_lost == 0
            }
        } else {
            true
        };
        if staging_coherent
            && let Some(entry) = self.cache.get_mut(&key)
            && Arc::ptr_eq(&entry.imported.frame, &frame)
        {
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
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
            #[cfg(target_arch = "wasm32")]
            entry.imported.mark_exported();
            entry.last_direct_gen = current_gen;
            let imported = entry.imported.clone();
            byte_rings.mark_exported(key, &imported.textures[0]);
            self.record_pending(&imported);
            return Ok(Some(ImportedSurface {
                imported,
                mirrored,
                revision,
            }));
        }

        if !matches!(frame.source, Source::Bytes(_)) {
            byte_rings.remove(key);
        }
        match self.import_frame_inner(
            queue,
            staging,
            Some(byte_rings),
            retired_out,
            key,
            frame.clone(),
            byte_delta.as_ref(),
            false,
            true,
        ) {
            Ok(ImportResult::Ready(imported)) => {
                #[cfg(all(
                    not(target_arch = "wasm32"),
                    any(
                        target_os = "macos",
                        target_os = "ios",
                        target_os = "linux",
                        target_os = "android",
                        target_os = "windows",
                        test
                    )
                ))]
                self.deferred.cancel(key);
                #[cfg(target_arch = "wasm32")]
                imported.mark_exported();
                let imported = Arc::new(imported);
                self.replace_cached(
                    key,
                    CachedImport {
                        imported: imported.clone(),
                        #[cfg(any(
                            target_os = "macos",
                            target_os = "ios",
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
                target_os = "ios",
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
                    byte_rings.mark_exported(key, &imported.textures[0]);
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
                        target_os = "ios",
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
        queue: &rune_gpu::Queue,
        surface: usize,
        frame: Arc<Frame>,
        batch: bool,
    ) -> Result<ImportResult, String> {
        let mut retired = None;
        self.import_frame_inner(
            queue,
            None,
            None,
            &mut retired,
            surface,
            frame,
            None,
            batch,
            !batch,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn import_frame_inner(
        &mut self,
        queue: &rune_gpu::Queue,
        staging: Option<&rune_staging::Staging>,
        byte_rings: Option<&mut ByteRingPool>,
        retired_out: &mut Option<rune_gpu::Texture>,
        surface: usize,
        frame: Arc<Frame>,
        byte_delta: Option<&ByteFrameDelta>,
        batch: bool,
        for_export: bool,
    ) -> Result<ImportResult, String> {
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android")))]
        let _ = batch;
        let current_gen = *self.frame_gen.get_mut();
        let device = &self.device;
        let max_dim = self.max_texture_dimension_2d;
        #[cfg(target_arch = "wasm32")]
        let mut owned: Option<Arc<super::super::imported::OwnedPlanes>> = None;
        let (textures, reusable, lease) = match &frame.source {
            // Checks the size itself, so every failure reaches the producer.
            #[cfg(target_os = "linux")]
            Source::Dmabuf(d) => {
                match linux::import(&mut self.linux, device, queue, surface, d, max_dim, batch)? {
                    fence::ImportStep::Ready((textures, reusable)) => {
                        if let Some(dmabuf) = &mut self.linux { dmabuf.note_import_gen(current_gen); }
                        (textures, reusable, None)
                    }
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
                if let Some(pool) = byte_rings {
                    let uploaded = pool.upload_frame(
                        device,
                        queue,
                        staging,
                        current_gen,
                        surface,
                        &frame,
                        b,
                        byte_delta,
                        for_export,
                    )?;
                    *retired_out = uploaded.retired_texture;
                    #[cfg(target_arch = "wasm32")]
                    {
                        owned = uploaded.owned;
                    }
                    (uploaded.textures, uploaded.reusable, uploaded.lease)
                } else {
                    if matches!(b.format, Format::P010Video | Format::P010Full)
                        && !supports_16bit_unorm(device)
                    {
                        return Err(
                            "10-bit P010 upload requires rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM on wgpu devices"
                                .into(),
                        );
                    }
                    // Standalone `SurfaceImporter::import` exports `ImportedSurface` directly to
                    // callers who may retain cloned `rune_gpu::Texture` handles after dropping
                    // `ImportedSurface`: allocate a fresh texture per new frame.
                    let layout = byte_plane_formats(b.format);
                    let (textures, _) = create_byte_textures(
                        device, b.width, b.height, layout.formats, layout.biplanar,
                    );
                    let mut scratch = Vec::new();
                    write_byte_frame_rect(
                        queue,
                        staging,
                        &mut scratch,
                        &textures,
                        b,
                        frame.plane0_stride_bytes(),
                        layout.transform,
                        [0, 0, b.width, b.height],
                    );
                    #[cfg(target_arch = "wasm32")]
                    if !for_export {
                        owned = Some(super::super::imported::OwnedPlanes::new(textures.clone(), false));
                    }
                    (textures, false, None)
                }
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
                let reusable_slot = self.cache.get(&surface).and_then(|entry| {
                    (!entry.exported && matches!(entry.imported.frame.source, Source::WebVideo(_)))
                        .then(|| &entry.imported)
                        .filter(|imp| imp.textures[0].width() == width && imp.textures[0].height() == height)
                        .map(|imp| (imp.textures[0].clone(), imp.owned.clone()))
                });
                let tex = match reusable_slot {
                    Some((tex, prev_owned)) => {
                        if for_export && let Some(o) = &prev_owned {
                            o.mark_exported();
                        }
                        owned = prev_owned;
                        tex
                    }
                    None => {
                        let mut desc =
                            super::super::descriptor(width, height, rune_gpu::TextureFormat::Rgba8Unorm);
                        desc.usage |=
                            rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::RENDER_ATTACHMENT;
                        let tex = device.create_texture(&desc);
                        owned = Some(super::super::imported::OwnedPlanes::new(
                            [tex.clone(), tex.clone()],
                            for_export,
                        ));
                        tex
                    }
                };
                queue.copy_external_image_to_texture(
                    &rune_gpu::CopyExternalImageSourceInfo {
                        source: rune_gpu::ExternalImageSource::HTMLVideoElement(video.clone()),
                        origin: rune_gpu::Origin2d::ZERO,
                        flip_y: false,
                    },
                    rune_gpu::CopyExternalImageDestInfo {
                        texture: &tex,
                        mip_level: 0,
                        origin: rune_gpu::Origin3d::ZERO,
                        aspect: rune_gpu::TextureAspect::All,
                        color_space: rune_gpu::PredefinedColorSpace::Srgb,
                        premultiplied_alpha: false,
                    },
                    rune_gpu::Extent3d {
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
                        rune_gpu::ExternalImageSource::HTMLCanvasElement(canvas)
                    }
                };
                let tex = match action {
                    web::TextureSlotAction::Reuse { .. } => {
                        let imp = &self
                            .cache
                            .get(&surface)
                            .expect("planned reuse requires cached texture")
                            .imported;
                        if for_export && let Some(o) = &imp.owned {
                            o.mark_exported();
                        }
                        owned = imp.owned.clone();
                        imp.textures[0].clone()
                    }
                    web::TextureSlotAction::Allocate { .. } => {
                        let mut desc = super::super::descriptor(
                            width,
                            height,
                            rune_gpu::TextureFormat::Rgba8Unorm,
                        );
                        desc.usage |=
                            rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::RENDER_ATTACHMENT;
                        let tex = device.create_texture(&desc);
                        owned = Some(super::super::imported::OwnedPlanes::new(
                            [tex.clone(), tex.clone()],
                            for_export,
                        ));
                        tex
                    }
                };
                queue.copy_external_image_to_texture(
                    &rune_gpu::CopyExternalImageSourceInfo {
                        source,
                        origin: rune_gpu::Origin2d::ZERO,
                        flip_y: img.flip_y(),
                    },
                    rune_gpu::CopyExternalImageDestInfo {
                        texture: &tex,
                        mip_level: 0,
                        origin: rune_gpu::Origin3d::ZERO,
                        aspect: rune_gpu::TextureAspect::All,
                        color_space: rune_gpu::PredefinedColorSpace::Srgb,
                        premultiplied_alpha: img.premultiplied_alpha(),
                    },
                    rune_gpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                );
                ([tex.clone(), tex], true, None)
            }
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            Source::PixelBuffer(b) => {
                if self.macos.is_none() {
                    self.macos = Some(macos::Importer::new(device)?);
                }
                match rune_objc::autoreleasepool(|| {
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
            #[cfg(target_arch = "wasm32")]
            owned,
        }))
    }
}

pub(super) enum ImportResult {
    Ready(Imported),
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "linux",
        target_os = "android",
        target_os = "windows"
    ))]
    Deferred(fence::WaitStep),
}
