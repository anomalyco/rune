use super::super::*;
pub(crate) use super::imported::Imported;
use super::imported::needs_submit_tracking;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use super::imported::stage_wgpu_waits;
pub use super::imported::{ImportResidency, ImportedSurface};
#[cfg(not(target_arch = "wasm32"))]
use super::completion::{CompletionSlot, Parked};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

mod frame;
mod residency;

use frame::ImportResult;

/// Maximum tracked frames queued in `pending_submit` when a standalone `SurfaceImporter` user
/// never calls `SurfaceImporter::submit`, preventing unbounded retention.
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows", target_os = "linux", target_os = "android"))]
const MAX_PENDING_SUBMIT: usize = 64;

struct CachedImport {
    imported: Arc<Imported>,
    /// Surface revision recorded when this frame was cached (returned while a newer fenced frame
    /// is deferred off the UI thread or a web external copy fails transiently so compositors only
    /// rebuild views once the new frame lands).
    revision: u64,
    /// True while direct [`SurfaceImporter::import`] calls are keeping this entry alive.
    direct: bool,
    // Once handed to a compositor, its pixels must stay intact if the caller keeps the frame.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    exported: bool,
    /// `frame_gen` when direct [`SurfaceImporter::import`] last touched this entry.
    last_direct_gen: u64,
}

/// Per-device importer and cache turning [`NativeSurface`] frames into `rune_gpu::Texture` planes.
///
/// One `SurfaceImporter` belongs to one `rune_gpu::Device` (`Frame::device_key()` in a compositor).
/// Drop and recreate it on device loss (`Compositor::release_gpu`). Inside a Rune compositor,
/// prefer `Frame::surface_texture` or `Renderer::surface_texture`, which reuse Rune's per-device
/// importer and automatically tie pooled copy leases and decoder fences to `Renderer::submit`.
pub struct SurfaceImporter {
    device: rune_gpu::Device,
    max_texture_dimension_2d: u32,
    cache: HashMap<usize, CachedImport>,
    frame_gen: AtomicU64,
    last_prune_gen: u64,
    pending_submit: Mutex<VecDeque<Arc<Imported>>>,
    #[cfg(not(target_arch = "wasm32"))]
    completion: CompletionSlot,
    #[cfg(all(not(target_arch = "wasm32"), any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows", test)))]
    deferred: fence::DeferredWaiter,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    macos: Option<macos::Importer>,
    #[cfg(target_os = "windows")]
    windows: Option<windows::Importer>,
    #[cfg(target_os = "linux")]
    linux: Option<linux::Importer>,
    #[cfg(target_os = "android")]
    android: Option<android::Importer>,
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    web_staging: Option<web::WebStagingCanvas>,
}

impl Drop for SurfaceImporter {
    fn drop(&mut self) {
        #[cfg(all(not(target_arch = "wasm32"), any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows", test)))]
        self.deferred.stop();
        #[cfg(not(target_arch = "wasm32"))]
        self.completion.stop();
        #[cfg(target_os = "android")]
        if let Some(ahb) = &mut self.android {
            ahb.stop();
        }
    }
}

impl SurfaceImporter {
    /// Creates a lazy per-device importer bound to `device`. No platform caches or GPU resources
    /// are allocated until the first frame is imported.
    pub fn new(device: &rune_gpu::Device) -> Self {
        Self {
            device: device.clone(),
            max_texture_dimension_2d: device.limits().max_texture_dimension_2d,
            cache: HashMap::new(),
            frame_gen: AtomicU64::new(0),
            last_prune_gen: 0,
            pending_submit: Mutex::new(VecDeque::new()),
            #[cfg(not(target_arch = "wasm32"))]
            completion: CompletionSlot::new(device.clone(), Arc::new(Parked::default())),
            #[cfg(all(not(target_arch = "wasm32"), any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows", test)))]
            deferred: fence::DeferredWaiter::default(),
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            macos: None,
            #[cfg(target_os = "windows")]
            windows: None,
            #[cfg(target_os = "linux")]
            linux: None,
            #[cfg(target_os = "android")]
            android: None,
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
            web_staging: None,
        }
    }

    pub(super) fn device(&self) -> &rune_gpu::Device { &self.device }

    /// Imports `surface`'s current frame onto this importer's device, reusing cached textures
    /// when the frame has not changed.
    ///
    /// Returns `Ok(None)` when `surface` has no frame, `Ok(Some(_))` with the imported plane
    /// texture(s) and metadata, or `Err` if importing failed (also stored on
    /// [`NativeSurface::last_error`]).
    ///
    /// Samples the surface's already-pushed frame mailbox; it does not pull a
    /// `Player`-backed surface.
    pub fn import(&mut self, queue: &rune_gpu::Queue, surface: &NativeSurface) -> Result<Option<ImportedSurface>, String> {
        #[cfg(not(target_arch = "wasm32"))]
        let res = self.import_with(queue, surface, None);
        #[cfg(target_arch = "wasm32")]
        let res = self.import_with(queue, surface);
        res
    }

    /// Drops all cached frame textures and releases cached platform handles and copy pools.
    pub fn clear(&mut self) {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if let Some(m) = &mut self.macos {
            for e in self.cache.values() { m.note_evicted(&e.imported.frame.source); }
            m.take_wake();
        }
        #[cfg(all(not(target_arch = "wasm32"), any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows", test)))]
        self.deferred.clear();
        self.cache.clear();
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            self.web_staging = None;
        }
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
    pub fn submit(&self, queue: &rune_gpu::Queue, encoder: rune_gpu::CommandEncoder) -> rune_gpu::SubmissionIndex {
        let enc_key = rune_staging::encoder_key(&encoder);
        self.advance_gen();
        let index = queue.submit([encoder.finish()]);
        rune_staging::flush_retired_for_encoder(enc_key);
        index
    }

    /// Submits `encoder` on `queue`, retaining any pooled copy leases until GPU completion,
    /// signaling Windows hardware-decoder release fences, and advancing the frame generation so
    /// surfaces that are no longer sampled are evicted on the next import.
    ///
    /// For macOS `PixelBuffer` and portable `ByteFrame` surfaces, textures are self-retaining and
    /// plain `Queue::submit` is also safe (for `PixelBuffer::on_release`, `submit` also wakes the
    /// completion worker so callbacks fire promptly without polling manually).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn submit(&self, queue: &rune_gpu::Queue, encoder: rune_gpu::CommandEncoder) -> rune_gpu::SubmissionIndex {
        let in_flight = self.take_pending_submit();
        self.submit_in_flight(queue, encoder, in_flight, None)
    }

    /// Encodes producer acquire-fence waits onto `encoder` for pending direct-imported frames
    /// on backends that wait per command buffer (Rune's native Metal backend on macOS).
    pub fn encode_waits(&self, encoder: &mut rune_gpu::CommandEncoder) {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            let pending = self.pending_submit.lock().unwrap_or_else(|e| e.into_inner());
            for imp in pending.iter() {
                if let Source::PixelBuffer(b) = &imp.frame.source {
                    let _ = b.encode_native_wait(encoder);
                }
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        let _ = encoder;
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
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if self.macos.as_ref().is_some_and(macos::Importer::has_pending_wake) { return true; }
        !self.pending_submit.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    pub(super) fn import_with(
        &mut self,
        queue: &rune_gpu::Queue,
        surface: &NativeSurface,
        #[cfg(not(target_arch = "wasm32"))] completion: Option<&CompletionSlot>,
    ) -> Result<Option<ImportedSurface>, String> {
        #[cfg(not(target_arch = "wasm32"))]
        self.prune_stale_with(completion);
        #[cfg(target_arch = "wasm32")]
        self.prune_stale_inner();

        let key = surface.key();
        let Some((frame, mirrored, revision)) = surface.latest_snapshot() else {
            #[cfg(all(not(target_arch = "wasm32"), any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows", test)))]
            self.deferred.cancel(key);
            if self.remove_cached(key) {
                #[cfg(not(target_arch = "wasm32"))]
                drop(self.finish_prepare(Some(queue), completion));
            }
            return Ok(None);
        };

        let current_gen = *self.frame_gen.get_mut();
        if let Some(entry) = self.cache.get_mut(&key)
            && Arc::ptr_eq(&entry.imported.frame, &frame)
            && !entry.imported.is_direct_ycbcr()
        {
            entry.revision = revision;
            entry.direct = true;
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
            { entry.exported = true; }
            #[cfg(target_arch = "wasm32")]
            entry.imported.mark_exported();
            entry.last_direct_gen = current_gen;
            let imported = entry.imported.clone();
            self.record_pending(&imported);
            return Ok(Some(ImportedSurface { imported, mirrored, revision }));
        }

        let result = self.import_frame(queue, key, frame.clone(), false, false);
        self.finish_import_direct(
            queue,
            key,
            surface,
            &frame,
            mirrored,
            revision,
            current_gen,
            result,
            #[cfg(not(target_arch = "wasm32"))]
            completion,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_import_direct(
        &mut self,
        queue: &rune_gpu::Queue,
        key: usize,
        surface: &NativeSurface,
        frame: &Arc<Frame>,
        mirrored: bool,
        revision: u64,
        current_gen: u64,
        result: Result<ImportResult, String>,
        #[cfg(not(target_arch = "wasm32"))] completion: Option<&CompletionSlot>,
    ) -> Result<Option<ImportedSurface>, String> {
        #[cfg(target_arch = "wasm32")]
        let _ = (queue, frame);
        match result {
            Ok(ImportResult::Ready(imported)) => {
                #[cfg(all(not(target_arch = "wasm32"), any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows", test)))]
                self.deferred.cancel(key);
                #[cfg(target_arch = "wasm32")]
                imported.mark_exported();
                let imported = Arc::new(imported);
                self.replace_cached(key, CachedImport {
                    imported: imported.clone(),
                    revision,
                    direct: true,
                    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
                    exported: true,
                    last_direct_gen: current_gen,
                });
                surface.set_import_path(Some(imported.import_path));
                surface.set_error(None);
                #[cfg(not(target_arch = "wasm32"))]
                if self.flush_platform() { self.wake_completion(completion); }
                self.record_pending(&imported);
                Ok(Some(ImportedSurface { imported, mirrored, revision }))
            }
            #[cfg(any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows"))]
            Ok(ImportResult::Deferred(step)) => {
                self.deferred.watch(key, surface.clone(), frame, step);
                if let Some(entry) = self.cache.get_mut(&key) {
                    entry.direct = true;
                    entry.last_direct_gen = current_gen;
                    let (imported, prev_rev) = (entry.imported.clone(), entry.revision);
                    self.record_pending(&imported);
                    Ok(Some(ImportedSurface { imported, mirrored, revision: prev_rev }))
                } else {
                    Ok(None)
                }
            }
            #[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test))]
            Ok(ImportResult::KeepPrevious(e)) => {
                surface.set_error(Some(e.clone()));
                Err(e)
            }
            Err(e) => {
                #[cfg(all(not(target_arch = "wasm32"), any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows", test)))]
                self.deferred.cancel(key);
                surface.set_error(Some(e.clone()));
                if self.remove_cached(key) {
                    #[cfg(not(target_arch = "wasm32"))]
                    drop(self.finish_prepare(Some(queue), completion));
                }
                Err(e)
            }
        }
    }

    #[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface"))]
    pub(super) fn prepare_retain(
        &mut self,
        draws: &[SurfaceDraw],
        live_keys: Option<&rune_core::FxHashSet<usize>>,
    ) {
        let current_gen = *self.frame_gen.get_mut();
        self.last_prune_gen = current_gen;
        self.retain_cached(|key, entry| {
            if entry.direct && entry.last_direct_gen.saturating_add(1) < current_gen {
                entry.direct = false;
            }
            entry.direct || super::key_in_draws(draws, live_keys, key)
        });
        #[cfg(all(not(target_arch = "wasm32"), any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows", test)))]
        self.deferred.retain_surfaces(|key| {
            super::key_in_draws(draws, live_keys, key) || self.cache.get(&key).is_some_and(|e| e.direct)
        });
    }

    #[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface"))]
    pub(super) fn import_for_draw(
        &mut self,
        queue: &rune_gpu::Queue,
        surface: &NativeSurface,
        frame: Arc<Frame>,
        revision: u64,
        allow_direct_ycbcr: bool,
    ) -> Result<Option<Arc<Imported>>, String> {
        let key = surface.key();
        if let Some(entry) = self.cache.get(&key)
            && Arc::ptr_eq(&entry.imported.frame, &frame)
            && (allow_direct_ycbcr || !entry.imported.is_direct_ycbcr())
        {
            return Ok(Some(entry.imported.clone()));
        }
        let prev = self.cache.get(&key).map(|e| (e.direct, e.last_direct_gen));
        let result = self.import_frame(queue, key, frame.clone(), true, allow_direct_ycbcr);
        self.finish_import_for_draw(key, surface, &frame, revision, prev, result)
    }

    #[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface"))]
    fn finish_import_for_draw(
        &mut self,
        key: usize,
        surface: &NativeSurface,
        frame: &Arc<Frame>,
        revision: u64,
        prev: Option<(bool, u64)>,
        result: Result<ImportResult, String>,
    ) -> Result<Option<Arc<Imported>>, String> {
        #[cfg(target_arch = "wasm32")]
        let _ = frame;
        match result {
            Ok(ImportResult::Ready(imported)) => {
                #[cfg(all(not(target_arch = "wasm32"), any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows", test)))]
                self.deferred.cancel(key);
                let imported = Arc::new(imported);
                let (direct, last_direct_gen) = prev.unwrap_or((false, 0));
                self.replace_cached(key, CachedImport {
                    imported: imported.clone(),
                    revision,
                    direct,
                    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
                    exported: false,
                    last_direct_gen,
                });
                surface.set_import_path(Some(imported.import_path));
                surface.set_error(None);
                Ok(Some(imported))
            }
            #[cfg(any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows"))]
            Ok(ImportResult::Deferred(step)) => {
                self.deferred.watch(key, surface.clone(), frame, step);
                Ok(self.cache.get(&key).map(|e| e.imported.clone()))
            }
            #[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test))]
            Ok(ImportResult::KeepPrevious(e)) => {
                surface.set_error(Some(e));
                Ok(self.cache.get(&key).map(|e| e.imported.clone()))
            }
            Err(e) => {
                #[cfg(all(not(target_arch = "wasm32"), any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows", test)))]
                self.deferred.cancel(key);
                surface.set_error(Some(e.clone()));
                self.remove_cached(key);
                Err(e)
            }
        }
    }

    #[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface"))]
    pub(super) fn remove_for_draw(&mut self, key: usize) {
        #[cfg(all(not(target_arch = "wasm32"), any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows", test)))]
        self.deferred.cancel(key);
        self.remove_cached(key);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn finish_prepare(
        &mut self,
        queue: Option<&rune_gpu::Queue>,
        completion: Option<&CompletionSlot>,
    ) -> Vec<(usize, String)> {
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android")))]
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
        #[cfg(target_os = "android")]
        if let Some(ahb) = &mut self.android {
            if let Some(queue) = queue {
                ahb.flush_batch(queue);
            }
            if ahb.forget_gone(|key| {
                self.cache
                    .get(&key)
                    .is_some_and(|v| matches!(v.imported.frame.source, Source::HardwareBuffer(_)))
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
    pub(super) fn take_pending_submit(&self) -> VecDeque<Arc<Imported>> {
        std::mem::take(&mut *self.pending_submit.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub(super) fn advance_gen(&self) {
        self.frame_gen.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub(super) fn clear_pending_wake(&self) {
        if let Some(m) = &self.macos { m.take_wake(); }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn submit_in_flight(
        &self,
        queue: &rune_gpu::Queue,
        encoder: rune_gpu::CommandEncoder,
        in_flight: VecDeque<Arc<Imported>>,
        completion: Option<&CompletionSlot>,
    ) -> rune_gpu::SubmissionIndex {
        self.advance_gen();
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let wake = self.macos.as_ref().is_some_and(macos::Importer::take_wake);
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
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
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        stage_wgpu_waits(queue, in_flight.iter());
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let (direct_barriers, direct_sems) =
            super::imported::prepare_direct_submit(&self.device, queue, in_flight.iter());
        encoder.on_submitted_work_done(move || {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            drop(direct_sems);
            drop(in_flight);
        });
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let index = super::imported::submit_with_direct_barriers(queue, encoder, direct_barriers);
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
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
        self.completion.stop();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn prune_stale_with(&mut self, completion: Option<&CompletionSlot>) {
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
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if let Some(m) = &mut self.macos { m.note_evicted(&old.imported.frame.source); }
        drop(old);
        true
    }

    fn replace_cached(&mut self, key: usize, next: CachedImport) {
        let old = self.cache.insert(key, next);
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if let (Some(m), Some(old)) = (&mut self.macos, &old) { m.note_evicted(&old.imported.frame.source); }
        drop(old);
    }

    #[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface"))]
    fn retain_cached(&mut self, mut keep: impl FnMut(usize, &mut CachedImport) -> bool) {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let macos = &mut self.macos;
        self.cache.retain(|key, entry| {
            let kept = keep(*key, entry);
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            if !kept && let Some(m) = macos.as_mut() { m.note_evicted(&entry.imported.frame.source); }
            kept
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn flush_platform(&mut self) -> bool {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        { self.macos.as_mut().is_some_and(macos::Importer::flush) }
        #[cfg(target_os = "windows")]
        { self.windows.as_mut().is_some_and(windows::Importer::take_needs_poll) }
        #[cfg(target_os = "linux")]
        { self.linux.as_mut().is_some_and(linux::Importer::take_needs_poll) }
        #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_os = "linux")))]
        { false }
    }

    fn record_pending(&self, imported: &Arc<Imported>) {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if let Source::PixelBuffer(b) = &imported.frame.source && b.has_release() && let Some(m) = &self.macos {
            m.mark_wake();
        }
        if !needs_submit_tracking(imported) { return; }
        let evicted = {
            let mut pending = self.pending_submit.lock().unwrap_or_else(|e| e.into_inner());
            if pending.iter().any(|existing| Arc::ptr_eq(&existing.frame, &imported.frame)) { return; }
            #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows", target_os = "linux", target_os = "android"))]
            let evicted = if pending.len() >= MAX_PENDING_SUBMIT { pending.pop_front() } else { None };
            #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_os = "linux", target_os = "android")))]
            let evicted: Option<Arc<Imported>> = None;
            pending.push_back(imported.clone());
            evicted
        };
        drop(evicted);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn wake_completion(&self, external: Option<&CompletionSlot>) {
        if let Some(slot) = external {
            slot.wake();
        } else {
            self.completion.wake();
        }
    }

    #[cfg(all(
        test,
        any(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            feature = "web-surface"
        )
    ))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn apply_keep_previous_for_draw(
        &mut self,
        surface: &NativeSurface,
        frame: &Arc<Frame>,
        revision: u64,
        err: String,
    ) -> Result<Option<(u64, u64)>, String> {
        let key = surface.key();
        let prev = self.cache.get(&key).map(|e| (e.direct, e.last_direct_gen));
        let Some(imported) = self.finish_import_for_draw(
            key,
            surface,
            frame,
            revision,
            prev,
            Ok(ImportResult::KeepPrevious(err)),
        )? else {
            return Ok(None);
        };
        let actual_rev = if Arc::ptr_eq(&imported.frame, frame) {
            revision
        } else {
            self.cache.get(&key).map_or(revision, |e| e.revision)
        };
        Ok(Some((imported.frame.id, actual_rev)))
    }

    #[cfg(test)]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn apply_keep_previous_direct(
        &mut self,
        queue: &rune_gpu::Queue,
        surface: &NativeSurface,
        frame: &Arc<Frame>,
        mirrored: bool,
        revision: u64,
        err: String,
    ) -> Result<Option<ImportedSurface>, String> {
        let key = surface.key();
        let current_gen = *self.frame_gen.get_mut();
        self.finish_import_direct(
            queue,
            key,
            surface,
            frame,
            mirrored,
            revision,
            current_gen,
            Ok(ImportResult::KeepPrevious(err)),
            #[cfg(not(target_arch = "wasm32"))]
            None,
        )
    }
}
