use super::super::*;
#[cfg(not(target_arch = "wasm32"))]
use super::completion::{CompletionWorker, Parked};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

/// Maximum tracked frames queued in `pending_submit` when a standalone `SurfaceImporter` user
/// never calls `SurfaceImporter::submit`, preventing unbounded retention.
#[cfg(any(target_os = "windows", target_os = "linux"))]
const MAX_PENDING_SUBMIT: usize = 64;

pub(crate) struct Imported {
    pub(super) frame: Arc<Frame>,
    pub(super) textures: [wgpu::Texture; 2],
    /// Whether `textures` come from a bounded pool or decoder ring that may be returned again,
    /// so caching their bind group in `Prepared::binds` avoids per-frame reallocation without
    /// retaining one-shot textures.
    #[cfg_attr(all(target_arch = "wasm32", not(feature = "web-video")), allow(dead_code))]
    pub(super) reusable: bool,
    /// Keeps a pooled copy target reserved while this `Imported` is live (in `cache`,
    /// `Prepared`, `ImportedSurface`, or an in-flight submission callback).
    pub(super) _lease: Option<Arc<()>>,
}

/// A [`NativeSurface`]'s current frame imported onto a `wgpu::Device` as GPU texture plane(s).
///
/// Cloning is cheap (reference-counted). Holding an `ImportedSurface` keeps any underlying
/// platform mapping or pooled copy slot reserved; when obtained through Rune's compositor
/// (`Frame::surface_texture`, `Renderer::surface_texture`, or [`SurfaceRenderer::surface_texture`]),
/// Rune also retains pooled slots until the frame's GPU submission completes.
#[derive(Clone)]
pub struct ImportedSurface {
    imported: Arc<Imported>,
    mirrored: bool,
    revision: u64,
}

impl std::fmt::Debug for ImportedSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportedSurface")
            .field("frame_id", &self.frame_id())
            .field("revision", &self.revision)
            .field("size", &self.size())
            .field("format", &self.format())
            .field("color", &self.color())
            .field("orient", &self.orient())
            .field("mirrored", &self.mirrored)
            .field("planes", &self.planes().len())
            .finish()
    }
}

impl ImportedSurface {
    /// The imported GPU texture plane(s):
    /// - [`Format::Bgra`]: 1 RGB plane (`Bgra8Unorm` natively or `Rgba8Unorm` with `web-video`).
    /// - [`Format::Rgba16Float`]: 1 half-float RGBA plane (`Rgba16Float`).
    /// - [`Format::Nv12Video`] / [`Format::Nv12Full`]: 2 planes: plane 0 is luma (`R8Unorm`,
    ///   `size()`) and plane 1 is interleaved chroma (`Rg8Unorm`, half width and height).
    /// - [`Format::P010Video`] / [`Format::P010Full`]: 2 planes: plane 0 is 10-bit left-aligned
    ///   luma (`R16Unorm`, `size()`) and plane 1 is interleaved chroma (`Rg16Unorm`, half width
    ///   and height).
    pub fn planes(&self) -> &[wgpu::Texture] {
        match self.imported.frame.format {
            Format::Bgra | Format::Rgba16Float => &self.imported.textures[..1],
            Format::Nv12Video | Format::Nv12Full | Format::P010Video | Format::P010Full => {
                &self.imported.textures[..2]
            }
        }
    }

    /// Plane 0: the sole RGB texture for [`Format::Bgra`] / [`Format::Rgba16Float`], the
    /// `R8Unorm` luma (Y) plane for NV12 formats, or the `R16Unorm` luma plane for P010 formats.
    pub fn texture(&self) -> &wgpu::Texture {
        &self.imported.textures[0]
    }

    /// Plane 1: the interleaved chroma (CbCr) plane (`Rg8Unorm` for NV12, `Rg16Unorm` for P010),
    /// or `None` for single-plane RGB formats ([`Format::Bgra`], [`Format::Rgba16Float`]).
    pub fn chroma(&self) -> Option<&wgpu::Texture> {
        match self.imported.frame.format {
            Format::Bgra | Format::Rgba16Float => None,
            Format::Nv12Video | Format::Nv12Full | Format::P010Video | Format::P010Full => {
                Some(&self.imported.textures[1])
            }
        }
    }

    /// Buffer dimensions `[width, height]` in pixels, before applying [`Self::orient`].
    pub fn size(&self) -> [u32; 2] {
        self.imported.frame.size
    }

    /// Upright dimensions `[width, height]` in pixels after applying [`Self::orient`].
    pub fn upright_size(&self) -> [u32; 2] {
        self.imported.frame.orient.upright(self.imported.frame.size)
    }

    /// Pixel format and range of the imported plane(s).
    pub fn format(&self) -> Format {
        self.imported.frame.format
    }

    /// YCbCr matrix and transfer function for converting the plane(s) to RGB.
    pub fn color(&self) -> ColorInfo {
        self.imported.frame.color
    }

    /// Orientation matrix mapping centred upright coordinates to centred buffer coordinates.
    pub fn orient(&self) -> Orient {
        self.imported.frame.orient
    }

    /// Whether [`NativeSurface::set_mirrored`] requests a horizontal flip when sampling.
    pub fn mirrored(&self) -> bool {
        self.mirrored
    }

    /// Producer-supplied `frame_id` from the push call that published this frame.
    pub fn frame_id(&self) -> u64 {
        self.imported.frame.id
    }

    /// Monotonic revision of the surface's visible state (frame identity and mirror flag).
    /// Changes on every push, clear, or mirror toggle even if a producer reuses `frame_id`.
    pub fn revision(&self) -> u64 {
        self.revision
    }
}

struct CachedImport {
    imported: Arc<Imported>,
    /// True while direct [`SurfaceImporter::import`] calls are keeping this entry alive.
    direct: bool,
    // Once handed to a compositor, its pixels must stay intact if the caller keeps the frame.
    #[cfg(all(target_arch = "wasm32", feature = "web-video"))]
    exported: bool,
    /// `frame_gen` when direct [`SurfaceImporter::import`] last touched this entry.
    last_direct_gen: u64,
}

/// Per-device importer and cache turning [`NativeSurface`] frames into `wgpu::Texture` planes.
///
/// One `SurfaceImporter` belongs to one `wgpu::Device` (`Frame::device_key()` in a compositor).
/// Drop and recreate it on device loss (`Compositor::release_gpu`). Inside a Rune compositor,
/// prefer `Frame::surface_texture` or `Renderer::surface_texture`, which reuse Rune's per-device
/// importer and automatically tie pooled copy leases and decoder fences to `Renderer::submit`.
pub struct SurfaceImporter {
    device: wgpu::Device,
    max_texture_dimension_2d: u32,
    cache: HashMap<usize, CachedImport>,
    frame_gen: AtomicU64,
    last_prune_gen: u64,
    pending_submit: Mutex<Vec<Arc<Imported>>>,
    #[cfg(not(target_arch = "wasm32"))]
    completion: Mutex<Option<CompletionWorker>>,
    #[cfg(target_os = "macos")]
    macos: Option<macos::Importer>,
    #[cfg(target_os = "windows")]
    windows: Option<windows::Importer>,
    #[cfg(target_os = "linux")]
    linux: Option<linux::Importer>,
}

impl Drop for SurfaceImporter {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(worker) = self.completion.get_mut().unwrap_or_else(|e| e.into_inner()).as_mut() {
            worker.stop();
        }
        #[cfg(target_os = "linux")]
        if let Some(dmabuf) = &mut self.linux {
            dmabuf.stop();
        }
    }
}

impl SurfaceImporter {
    /// Creates a lazy per-device importer bound to `device`. No platform caches or GPU resources
    /// are allocated until the first frame is imported.
    pub fn new(device: &wgpu::Device) -> Self {
        Self {
            device: device.clone(),
            max_texture_dimension_2d: device.limits().max_texture_dimension_2d,
            cache: HashMap::new(),
            frame_gen: AtomicU64::new(0),
            last_prune_gen: 0,
            pending_submit: Mutex::new(Vec::new()),
            #[cfg(not(target_arch = "wasm32"))]
            completion: Mutex::new(None),
            #[cfg(target_os = "macos")]
            macos: None,
            #[cfg(target_os = "windows")]
            windows: None,
            #[cfg(target_os = "linux")]
            linux: None,
        }
    }

    pub(super) fn device(&self) -> &wgpu::Device { &self.device }

    /// Imports `surface`'s current frame onto this importer's device, reusing cached textures
    /// when the frame has not changed.
    ///
    /// Returns `Ok(None)` when `surface` has no frame, `Ok(Some(_))` with the imported plane
    /// texture(s) and metadata, or `Err` if importing failed (also stored on
    /// [`NativeSurface::last_error`]).
    ///
    /// Samples the surface's already-pushed frame mailbox; it does not pull a
    /// [`Player`](crate::Player)-backed surface.
    pub fn import(&mut self, queue: &wgpu::Queue, surface: &NativeSurface) -> Result<Option<ImportedSurface>, String> {
        #[cfg(not(target_arch = "wasm32"))]
        let res = self.import_with(queue, surface, None);
        #[cfg(target_arch = "wasm32")]
        let res = self.import_with(queue, surface);
        res
    }

    /// Drops all cached frame textures and releases cached platform handles and copy pools.
    pub fn clear(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(m) = &mut self.macos {
            for e in self.cache.values() { m.note_evicted(&e.imported.frame.source); }
            m.take_wake();
        }
        self.cache.clear();
        let pending = std::mem::take(&mut *self.pending_submit.lock().unwrap_or_else(|e| e.into_inner()));
        drop(pending);
        #[cfg(not(target_arch = "wasm32"))]
        drop(self.finish_prepare(None, None));
    }

    /// Submits `encoder` on `queue`, retaining any pooled copy leases until GPU completion,
    /// signaling Windows hardware-decoder release fences, and advancing the frame generation so
    /// surfaces that are no longer sampled are evicted on the next import.
    ///
    /// For macOS `PixelBuffer` and portable `ByteFrame` surfaces, textures are self-retaining and
    /// plain `Queue::submit` is also safe.
    #[cfg(target_arch = "wasm32")]
    pub fn submit(&self, queue: &wgpu::Queue, encoder: wgpu::CommandEncoder) -> wgpu::SubmissionIndex {
        self.advance_gen();
        queue.submit([encoder.finish()])
    }

    /// Submits `encoder` on `queue`, retaining any pooled copy leases until GPU completion,
    /// signaling Windows hardware-decoder release fences, and advancing the frame generation so
    /// surfaces that are no longer sampled are evicted on the next import.
    ///
    /// For macOS `PixelBuffer` and portable `ByteFrame` surfaces, textures are self-retaining and
    /// plain `Queue::submit` is also safe (for `PixelBuffer::on_release`, `submit` also wakes the
    /// completion worker so callbacks fire promptly without polling manually).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn submit(&self, queue: &wgpu::Queue, encoder: wgpu::CommandEncoder) -> wgpu::SubmissionIndex {
        let in_flight = self.take_pending_submit();
        self.submit_in_flight(queue, encoder, in_flight, None)
    }

    /// Evicts cached entries for surfaces that were not sampled during the last submitted frame.
    #[doc(hidden)]
    pub fn prune_stale(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.prune_stale_with(None);
        #[cfg(target_arch = "wasm32")]
        self.prune_stale_inner();
    }

    /// Advances the frame generation after a plain submission that bypassed [`Self::submit`].
    #[doc(hidden)]
    pub fn note_frame_submitted(&self) {
        self.advance_gen();
    }

    /// True when at least one direct-imported frame requires [`Self::submit`] to retain a pooled
    /// copy lease or release a hardware-decoder fence.
    #[doc(hidden)]
    pub fn has_pending_submit(&self) -> bool {
        #[cfg(target_os = "macos")]
        if self.macos.as_ref().is_some_and(macos::Importer::has_pending_wake) { return true; }
        !self.pending_submit.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    pub(super) fn import_with(
        &mut self,
        queue: &wgpu::Queue,
        surface: &NativeSurface,
        #[cfg(not(target_arch = "wasm32"))] completion: Option<&CompletionWorker>,
    ) -> Result<Option<ImportedSurface>, String> {
        #[cfg(not(target_arch = "wasm32"))]
        self.prune_stale_with(completion);
        #[cfg(target_arch = "wasm32")]
        self.prune_stale_inner();

        let key = surface.key();
        let Some((frame, mirrored, revision)) = surface.latest_snapshot() else {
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
            entry.direct = true;
            #[cfg(all(target_arch = "wasm32", feature = "web-video"))]
            { entry.exported = true; }
            entry.last_direct_gen = current_gen;
            let imported = entry.imported.clone();
            self.record_pending(&imported);
            return Ok(Some(ImportedSurface { imported, mirrored, revision }));
        }

        match self.import_frame(queue, key, frame, false) {
            Ok(imported) => {
                let imported = Arc::new(imported);
                self.replace_cached(
                    key,
                    CachedImport {
                        imported: imported.clone(),
                        direct: true,
                        #[cfg(all(target_arch = "wasm32", feature = "web-video"))]
                        exported: true,
                        last_direct_gen: current_gen,
                    },
                );
                surface.set_error(None);
                #[cfg(not(target_arch = "wasm32"))]
                if self.flush_platform() { self.wake_completion(completion); }
                self.record_pending(&imported);
                Ok(Some(ImportedSurface { imported, mirrored, revision }))
            }
            Err(e) => {
                surface.set_error(Some(e.clone()));
                if self.remove_cached(key) {
                    #[cfg(not(target_arch = "wasm32"))]
                    drop(self.finish_prepare(Some(queue), completion));
                }
                Err(e)
            }
        }
    }

    #[cfg(any(not(target_arch = "wasm32"), feature = "web-video"))]
    pub(super) fn prepare_retain(&mut self, draws: &[SurfaceDraw]) {
        let current_gen = *self.frame_gen.get_mut();
        self.last_prune_gen = current_gen;
        self.retain_cached(|key, entry| {
            if entry.direct && entry.last_direct_gen.saturating_add(1) < current_gen {
                entry.direct = false;
            }
            entry.direct || draws.iter().any(|d| d.surface.key() == key)
        });
    }

    #[cfg(any(not(target_arch = "wasm32"), feature = "web-video"))]
    pub(super) fn import_for_draw(
        &mut self,
        queue: &wgpu::Queue,
        surface: &NativeSurface,
        frame: Arc<Frame>,
    ) -> Result<Arc<Imported>, String> {
        let key = surface.key();
        if let Some(entry) = self.cache.get(&key)
            && Arc::ptr_eq(&entry.imported.frame, &frame)
        {
            return Ok(entry.imported.clone());
        }
        let prev = self.cache.get(&key).map(|e| (e.direct, e.last_direct_gen));
        match self.import_frame(queue, key, frame, true) {
            Ok(imported) => {
                let imported = Arc::new(imported);
                let (direct, last_direct_gen) = prev.unwrap_or((false, 0));
                self.replace_cached(key, CachedImport {
                    imported: imported.clone(),
                    direct,
                    #[cfg(all(target_arch = "wasm32", feature = "web-video"))]
                    exported: false,
                    last_direct_gen,
                });
                surface.set_error(None);
                Ok(imported)
            }
            Err(e) => {
                surface.set_error(Some(e.clone()));
                self.remove_cached(key);
                Err(e)
            }
        }
    }

    #[cfg(any(not(target_arch = "wasm32"), feature = "web-video"))]
    pub(super) fn remove_for_draw(&mut self, key: usize) {
        self.remove_cached(key);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn finish_prepare(
        &mut self,
        queue: Option<&wgpu::Queue>,
        completion: Option<&CompletionWorker>,
    ) -> Vec<(usize, String)> {
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        let _ = queue;
        let mut wake = false;
        #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
        let mut signal_errors = Vec::new();
        #[cfg(target_os = "windows")]
        if let Some(shared) = &mut self.windows {
            let is_live = |key| {
                self.cache.get(&key).is_some_and(|v| matches!(v.imported.frame.source, Source::Shared(_)))
            };
            match queue {
                Some(queue) => {
                    let (needs_wake, errors) = shared.finish_batch(Some(queue), is_live);
                    wake |= needs_wake;
                    signal_errors = errors;
                }
                None => {
                    wake |= shared.forget_gone(is_live);
                }
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(dmabuf) = &mut self.linux {
            if let Some(queue) = queue {
                dmabuf.flush_batch(queue);
            }
            if dmabuf.forget_gone(|key| {
                self.cache.get(&key).is_some_and(|v| matches!(v.imported.frame.source, Source::Dmabuf(_)))
            }) {
                wake = true;
            }
        }
        wake |= self.flush_platform();
        if wake {
            self.wake_completion(completion);
        }
        signal_errors
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn take_pending_submit(&self) -> Vec<Arc<Imported>> {
        std::mem::take(&mut *self.pending_submit.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub(super) fn advance_gen(&self) {
        self.frame_gen.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(target_os = "macos")]
    pub(super) fn clear_pending_wake(&self) {
        if let Some(m) = &self.macos { m.take_wake(); }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn submit_in_flight(
        &self,
        queue: &wgpu::Queue,
        encoder: wgpu::CommandEncoder,
        in_flight: Vec<Arc<Imported>>,
        completion: Option<&CompletionWorker>,
    ) -> wgpu::SubmissionIndex {
        self.advance_gen();
        #[cfg(target_os = "macos")]
        let wake = self.macos.as_ref().is_some_and(macos::Importer::take_wake);
        #[cfg(not(target_os = "macos"))]
        let wake = false;
        if in_flight.is_empty() {
            let index = queue.submit([encoder.finish()]);
            if wake { self.wake_completion(completion); }
            return index;
        }
        #[cfg(target_os = "windows")]
        let decoded: Vec<(Arc<windows::DecodedPlanes>, u64)> = in_flight
            .iter()
            .filter_map(|imp| match &imp.frame.source {
                Source::Decoded(planes, value) => Some((planes.clone(), *value)),
                _ => None,
            })
            .collect();
        encoder.on_submitted_work_done(move || drop(in_flight));
        let index = queue.submit([encoder.finish()]);
        #[cfg(target_os = "windows")]
        for (planes, value) in decoded {
            windows::release_decoded(queue, &planes, value);
        }
        self.wake_completion(completion);
        index
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn stop_own_completion(&mut self) {
        if let Some(mut worker) = self.completion.get_mut().unwrap_or_else(|e| e.into_inner()).take() {
            worker.stop();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn prune_stale_with(&mut self, completion: Option<&CompletionWorker>) {
        let current_gen = *self.frame_gen.get_mut();
        if current_gen == self.last_prune_gen {
            return;
        }
        self.last_prune_gen = current_gen;
        let before = self.cache.len();
        self.retain_cached(|_, entry| !entry.direct || entry.last_direct_gen.saturating_add(1) >= current_gen);
        if self.cache.len() < before {
            drop(self.finish_prepare(None, completion));
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn prune_stale_inner(&mut self) {
        let current_gen = *self.frame_gen.get_mut();
        if current_gen == self.last_prune_gen {
            return;
        }
        self.last_prune_gen = current_gen;
        self.cache.retain(|_, entry| {
            !entry.direct || entry.last_direct_gen.saturating_add(1) >= current_gen
        });
    }

    fn remove_cached(&mut self, key: usize) -> bool {
        let Some(old) = self.cache.remove(&key) else { return false };
        #[cfg(target_os = "macos")]
        if let Some(m) = &mut self.macos { m.note_evicted(&old.imported.frame.source); }
        drop(old);
        true
    }

    fn replace_cached(&mut self, key: usize, next: CachedImport) {
        let old = self.cache.insert(key, next);
        #[cfg(target_os = "macos")]
        if let (Some(m), Some(old)) = (&mut self.macos, &old) { m.note_evicted(&old.imported.frame.source); }
        drop(old);
    }

    #[cfg(any(not(target_arch = "wasm32"), feature = "web-video"))]
    fn retain_cached(&mut self, mut keep: impl FnMut(usize, &mut CachedImport) -> bool) {
        #[cfg(target_os = "macos")]
        let macos = &mut self.macos;
        self.cache.retain(|key, entry| {
            let kept = keep(*key, entry);
            #[cfg(target_os = "macos")]
            if !kept && let Some(m) = macos.as_mut() { m.note_evicted(&entry.imported.frame.source); }
            kept
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn flush_platform(&mut self) -> bool {
        #[cfg(target_os = "macos")]
        { self.macos.as_mut().is_some_and(macos::Importer::flush) }
        #[cfg(target_os = "windows")]
        { self.windows.as_mut().is_some_and(windows::Importer::take_needs_poll) }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        { false }
    }

    fn record_pending(&self, imported: &Arc<Imported>) {
        #[cfg(target_os = "macos")]
        if let Source::PixelBuffer(b) = &imported.frame.source && b.has_release() && let Some(m) = &self.macos {
            m.mark_wake();
        }
        if !needs_submit_tracking(imported) { return; }
        let evicted = {
            let mut pending = self.pending_submit.lock().unwrap_or_else(|e| e.into_inner());
            if pending.iter().any(|existing| Arc::ptr_eq(&existing.frame, &imported.frame)) { return; }
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            let evicted = (pending.len() >= MAX_PENDING_SUBMIT).then(|| pending.remove(0));
            #[cfg(not(any(target_os = "windows", target_os = "linux")))]
            let evicted: Option<Arc<Imported>> = None;
            pending.push(imported.clone());
            evicted
        };
        drop(evicted);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn wake_completion(&self, external: Option<&CompletionWorker>) {
        if let Some(worker) = external {
            worker.wake();
            return;
        }
        let mut slot = self.completion.lock().unwrap_or_else(|e| e.into_inner());
        let worker = slot.get_or_insert_with(|| {
            CompletionWorker::spawn(self.device.clone(), Arc::new(Parked::default()))
        });
        worker.wake();
    }

    fn import_frame(
        &mut self,
        queue: &wgpu::Queue,
        surface: usize,
        frame: Arc<Frame>,
        batch: bool,
    ) -> Result<Imported, String> {
        #[cfg(not(any(target_os = "windows", target_os = "linux", all(target_arch = "wasm32", feature = "web-video"))))]
        let _ = surface;
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        let _ = batch;
        let device = &self.device;
        let max_dim = self.max_texture_dimension_2d;
        let (textures, reusable, lease) = match &frame.source {
            // Checks the size itself, so every failure reaches the producer.
            #[cfg(target_os = "linux")]
            Source::Dmabuf(d) => {
                let (textures, reusable) = linux::import(&mut self.linux, device, queue, surface, d, max_dim, batch)?;
                (textures, reusable, None)
            }
            _ if frame.size.iter().any(|v| *v > max_dim) => {
                return Err("video dimensions exceed this GPU device's texture limit".into());
            }
            Source::Bytes(b) => match b.format {
                Format::Bgra => {
                    #[cfg(all(target_arch = "wasm32", feature = "web-video"))]
                    let a = {
                        // WebGL2 lacks GL_BGRA in texSubImage2D; swizzle into Rgba8Unorm so
                        // placeholders and ByteFrames work identically on WebGPU and WebGL2.
                        let mut rgba = b.planes[0].clone();
                        for px in rgba.as_chunks_mut::<4>().0 {
                            px.swap(0, 2);
                        }
                        upload(device, queue, b.width, b.height, wgpu::TextureFormat::Rgba8Unorm, &rgba)
                    };
                    #[cfg(not(all(target_arch = "wasm32", feature = "web-video")))]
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
            #[cfg(all(target_arch = "wasm32", feature = "web-video"))]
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
                    let mut desc = super::descriptor(width, height, wgpu::TextureFormat::Rgba8Unorm);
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
            #[cfg(target_os = "macos")]
            Source::PixelBuffer(b) => {
                if self.macos.is_none() {
                    self.macos = Some(macos::Importer::new(device)?);
                }
                let textures = objc2::rc::autoreleasepool(|_| {
                    self.macos.as_ref().unwrap().import(b, frame.format, frame.size)
                })?;
                (textures, false, None)
            }
            #[cfg(target_os = "windows")]
            Source::Shared(t) => {
                if self.windows.is_none() {
                    self.windows = Some(windows::Importer::new(device)?);
                }
                let importer = self.windows.as_mut().unwrap();
                let (textures, lease) = if batch {
                    importer.import_batched(queue, surface, t)?
                } else {
                    importer.import(queue, surface, t)?
                };
                let reusable = lease.is_some();
                (textures, reusable, lease)
            }
            #[cfg(target_os = "windows")]
            Source::Decoded(planes, value) => {
                if self.windows.is_none() {
                    self.windows = Some(windows::Importer::new(device)?);
                }
                (self.windows.as_mut().unwrap().import_decoded(queue, planes, *value)?, true, None)
            }
        };
        Ok(Imported { frame, textures, reusable, _lease: lease })
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn live_planes(&self) -> usize {
        self.macos.as_ref().map_or(0, |i| i.live_planes.load(Ordering::SeqCst))
    }

    #[cfg(all(test, target_os = "windows"))]
    pub(crate) fn windows_importer(&self) -> Option<&windows::Importer> {
        self.windows.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn cached_len(&self) -> usize {
        self.cache.len()
    }
}

fn needs_submit_tracking(imported: &Imported) -> bool {
    if imported._lease.is_some() {
        return true;
    }
    #[cfg(target_os = "windows")]
    if matches!(imported.frame.source, Source::Decoded(..)) {
        return true;
    }
    #[cfg(target_os = "linux")]
    if matches!(imported.frame.source, Source::Dmabuf(..)) {
        return true;
    }
    false
}

/// Whether `device` can allocate `R16Unorm` / `Rg16Unorm` textures for 10-bit P010 planes.
/// On Rune's native Apple Metal backend both formats are mapped directly without gating on
/// `TEXTURE_FORMAT_16BIT_NORM`; on `wgpu` devices the feature must be enabled.
fn supports_16bit_unorm(device: &wgpu::Device) -> bool {
    if device.features().contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM) {
        return true;
    }
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    if rune_gpu::metal::raw_device(device).is_some() {
        return true;
    }
    false
}

fn upload(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    bytes: &[u8],
) -> wgpu::Texture {
    let mut desc = super::descriptor(width, height, format);
    desc.usage |= wgpu::TextureUsages::COPY_DST;
    let texture = device.create_texture(&desc);
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * format.block_copy_size(None).unwrap()),
            rows_per_image: None,
        },
        desc.size,
    );
    texture
}
