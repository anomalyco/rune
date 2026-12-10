//! Per-device Android `AHardwareBuffer` importer, direct-sample / YCbCr source caches, 3-slot
//! copy/blit target pools, and batched submission.

use super::abi::{AhbCacheKey, AhbSlotRing, CacheLookup, ExternalQueueFamily, ReadTarget, TransferPhase};
use super::acquire::{self, InFlightFrame};
use super::blit_target::BlitTarget;
use super::vulkan::{self, AlphaFill, ImportedAhbImage};
use super::ycbcr_blit::{CachedBlitSource, YcbcrBlitCache};
use super::{DirectSampleState, HardwareBuffer, HardwareBufferState, ImportCapabilities};
use crate::native_surface::pipeline::completion::{OnRead, ReadWorker};
use crate::native_surface::{ColorInfo, fence, pipeline};
use std::sync::{Arc, Weak};
use std::time::Duration;
use wgpu::hal::api::Vulkan;

/// Owned copy/blit targets kept per active surface to avoid stalling against in-flight frames.
const COPY_SLOTS: usize = 3;
/// How long the read worker waits for a copy/blit submission before giving up.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
struct DirectAhbEntry {
    texture: wgpu::Texture,
    raw_image: ash::vk::Image,
}

struct DirectAhbPool {
    surface: usize,
    size: [u32; 2],
    ahb_format: u32,
    slots: AhbSlotRing<DirectAhbEntry>,
}

#[derive(Clone)]
struct BlitSourceEntry {
    explicit_color: Option<ColorInfo>,
    explicit_full_range: Option<bool>,
    source: Arc<CachedBlitSource>,
}

struct BlitSourcePool {
    surface: usize,
    size: [u32; 2],
    ahb_format: u32,
    slots: AhbSlotRing<BlitSourceEntry>,
}

struct CopySlot {
    texture: wgpu::Texture,
    in_use: Weak<()>,
}

struct CopyPool {
    surface: usize,
    size: [u32; 2],
    format: wgpu::TextureFormat,
    needs_render_target: bool,
    slots: Vec<CopySlot>,
}

struct BlitSlot {
    target: BlitTarget,
    in_use: Weak<()>,
}

struct BlitPool {
    surface: usize,
    size: [u32; 2],
    format: wgpu::TextureFormat,
    slots: Vec<BlitSlot>,
}

struct PendingFrame {
    state: Arc<HardwareBufferState>,
    textures: [wgpu::Texture; 2],
    lease: Option<Arc<()>>,
    in_flight: InFlightFrame,
}

pub(crate) struct Importer {
    // Field order matters:
    // 1. `reads` drops first (joining the worker thread and retiring all in-flight copy/blit work).
    // 2. `direct_cache`, `blit_sources`, `copies`, `blits`, `alpha_fill` drop next so cached
    //    `VkImageView`s and `VkFramebuffer`s are destroyed before `ycbcr` destroys cached
    //    `VkSamplerYcbcrConversion`s, pipelines, and render passes.
    // 3. `ycbcr` drops after all views and framebuffers.
    // 4. `device` drops last.
    reads: ReadWorker<(wgpu::SubmissionIndex, OnRead)>,
    direct_cache: Vec<DirectAhbPool>,
    blit_sources: Vec<BlitSourcePool>,
    copies: Vec<CopyPool>,
    blits: Vec<BlitPool>,
    alpha_fill: AlphaFill,
    ycbcr: YcbcrBlitCache,
    device: wgpu::Device,
    queue_family_index: u32,
    external_queue_family: ExternalQueueFamily,
    caps: ImportCapabilities,
    pending_copy: Option<wgpu::CommandEncoder>,
    pending_copy_sources: Vec<(wgpu::Texture, ash::vk::Image)>,
    unique_copy_images: Vec<ash::vk::Image>,
    pending_blit_cbs: Vec<wgpu::CommandBuffer>,
    pending_batch: Vec<PendingFrame>,
    pending_wait_sems: Vec<ash::vk::Semaphore>,
    has_submitted: bool,
}

impl Drop for Importer {
    fn drop(&mut self) {
        self.pending_copy = None;
        self.pending_copy_sources.clear();
        self.pending_blit_cbs.clear();
        for item in self.pending_batch.drain(..) {
            item.in_flight.retire(Some(&self.device));
        }
        acquire::destroy_semaphores(&self.device, std::mem::take(&mut self.pending_wait_sems));
        self.stop();
    }
}

impl Importer {
    #[allow(unsafe_code)]
    pub(super) fn new(device: &wgpu::Device) -> Result<Self, String> {
        let caps = vulkan::query_device_capabilities(device);
        if !caps.can_import() {
            return Err(
                "this GPU device doesn't support VK_ANDROID_external_memory_android_hardware_buffer"
                    .into(),
            );
        }
        // SAFETY: read-only query of Vulkan queue family index on live device.
        let queue_family_index = unsafe { device.as_hal::<Vulkan>() }
            .ok_or("AHardwareBuffer import needs wgpu's Vulkan backend")?
            .queue_family_index();
        let external_queue_family =
            ExternalQueueFamily::from_extension_support(caps.queue_family_foreign);
        let reads = ReadWorker::spawn_device("rune-ahb-read", device.clone(), READ_TIMEOUT)
            .map_err(|e| format!("start the AHardwareBuffer read thread: {e}"))?;
        Ok(Self {
            reads,
            direct_cache: Vec::new(),
            blit_sources: Vec::new(),
            copies: Vec::new(),
            blits: Vec::new(),
            alpha_fill: AlphaFill::default(),
            ycbcr: YcbcrBlitCache::new(device.clone()),
            device: device.clone(),
            queue_family_index,
            external_queue_family,
            caps,
            pending_copy: None,
            pending_copy_sources: Vec::new(),
            unique_copy_images: Vec::new(),
            pending_blit_cbs: Vec::new(),
            pending_batch: Vec::new(),
            pending_wait_sems: Vec::new(),
            has_submitted: false,
        })
    }

    pub(crate) fn stop(&mut self) {
        if std::mem::take(&mut self.has_submitted) {
            rune_gpu::health::poll(
                &self.device,
                wgpu::PollType::Wait { submission_index: None, timeout: Some(READ_TIMEOUT) },
            )
            .ok();
        }
        self.reads.stop();
    }

    pub(crate) fn forget_gone(&mut self, mut is_live_ahb: impl FnMut(usize) -> bool) -> bool {
        let before = self.direct_cache.len()
            + self.blit_sources.len()
            + self.copies.len()
            + self.blits.len();
        self.direct_cache.retain(|p| is_live_ahb(p.surface));
        self.blit_sources.retain(|p| is_live_ahb(p.surface));
        self.copies.retain(|p| is_live_ahb(p.surface));
        self.blits.retain(|p| is_live_ahb(p.surface));
        self.direct_cache.len() + self.blit_sources.len() + self.copies.len() + self.blits.len()
            < before
    }

    pub(crate) fn idle_pool_residency(&self) -> (u64, u32) {
        let tex_bytes = |t: &wgpu::Texture| {
            let bpp = u64::from(t.format().block_copy_size(None).unwrap_or(4));
            u64::from(t.width()).saturating_mul(u64::from(t.height())).saturating_mul(bpp)
        };
        let (mut bytes, mut slots) = (0u64, 0u32);
        for pool in &self.copies {
            for slot in &pool.slots {
                if slot.in_use.strong_count() == 0 {
                    bytes = bytes.saturating_add(tex_bytes(&slot.texture));
                    slots = slots.saturating_add(1);
                }
            }
        }
        for pool in &self.blits {
            for slot in &pool.slots {
                if slot.in_use.strong_count() == 0 {
                    bytes = bytes.saturating_add(tex_bytes(&slot.target.texture));
                    slots = slots.saturating_add(1);
                }
            }
        }
        (bytes, slots)
    }

    pub(crate) fn flush_batch(&mut self, queue: &wgpu::Queue) {
        let wait_sems = std::mem::take(&mut self.pending_wait_sems);
        let copy_encoder = self.pending_copy.take();
        let blit_cbs = std::mem::take(&mut self.pending_blit_cbs);
        if copy_encoder.is_none() && blit_cbs.is_empty() {
            acquire::destroy_semaphores(&self.device, wait_sems);
            self.pending_copy_sources.clear();
            for item in self.pending_batch.drain(..) {
                item.in_flight.retire(Some(&self.device));
            }
            return;
        }

        self.unique_copy_images.clear();
        for &(_, img) in &self.pending_copy_sources {
            if !self.unique_copy_images.contains(&img) {
                self.unique_copy_images.push(img);
            }
        }
        let mut cbs = Vec::with_capacity(blit_cbs.len() + 3);
        if let Some(encoder) = copy_encoder {
            if let Some(acq) = vulkan::encode_barrier_cb(
                &self.device,
                TransferPhase::Acquire,
                ReadTarget::TransferSrc,
                self.external_queue_family,
                self.queue_family_index,
                &self.unique_copy_images,
            ) {
                cbs.push(acq);
            }
            cbs.push(encoder.finish());
            if let Some(rel) = vulkan::encode_barrier_cb(
                &self.device,
                TransferPhase::Release,
                ReadTarget::TransferSrc,
                self.external_queue_family,
                self.queue_family_index,
                &self.unique_copy_images,
            ) {
                cbs.push(rel);
            }
        }
        cbs.extend(blit_cbs);

        acquire::stage_wait_semaphores(queue, &wait_sems);
        let submission = queue.submit(cbs);
        self.has_submitted = true;
        self.pending_copy_sources.clear();

        let mut in_flight = Vec::with_capacity(self.pending_batch.len());
        for item in self.pending_batch.drain(..) {
            crate::lock::lock(&item.state.copies).push((
                self.device.clone(),
                item.textures,
                item.lease,
            ));
            in_flight.push(item.in_flight);
        }
        acquire::finish_batch(
            &self.reads,
            &self.device,
            READ_TIMEOUT,
            submission,
            wait_sems,
            in_flight,
        );
    }

    pub(super) fn import(
        &mut self,
        queue: &wgpu::Queue,
        surface: usize,
        frame: &HardwareBuffer,
        batch: bool,
    ) -> Result<fence::ImportStep<([wgpu::Texture; 2], Option<Arc<()>>)>, String> {
        if let Some(ds) = crate::lock::lock(&frame.state.direct).as_ref() {
            if ds.device == self.device {
                return Ok(fence::ImportStep::Ready((ds.textures.clone(), ds.lease.clone())));
            }
            return Err(
                "the producer may be writing this AHardwareBuffer again; another GPU device read it first"
                    .into(),
            );
        }
        if let Some((_, copy, lease)) = crate::lock::lock(&frame.state.copies)
            .iter()
            .find(|(d, _, _)| *d == self.device)
        {
            return Ok(fence::ImportStep::Ready((copy.clone(), lease.clone())));
        }
        if let Some(pending) =
            self.pending_batch.iter().find(|p| Arc::ptr_eq(&p.state, &frame.state))
        {
            return Ok(fence::ImportStep::Ready((
                pending.textures.clone(),
                pending.lease.clone(),
            )));
        }

        let mut wait_sem = None;
        if let Some(acq) = &frame.acquire {
            let ready = acq.poll_ready()?;
            match fence::resolve_wait_strategy(
                true,
                ready,
                acq.wait_mode(),
                self.caps.external_semaphore_fd,
            ) {
                fence::WaitStrategy::ReadyNow => {}
                fence::WaitStrategy::GpuWait => {
                    wait_sem =
                        Some(acquire::import_sync_file_semaphore(&self.device, acq.dup_fd()?)?);
                }
                fence::WaitStrategy::DeferOffThread => {
                    return Ok(fence::ImportStep::Deferred(acquire::make_wait_step(acq.dup_fd()?)));
                }
            }
        }

        let Some(owned_ahb) = frame.state.borrow_ahb() else {
            if let Some(sem) = wait_sem {
                acquire::destroy_semaphores(&self.device, vec![sem]);
            }
            return Err(
                "the producer may be writing this AHardwareBuffer again; another GPU device read it first"
                    .into(),
            );
        };
        let cache_key = owned_ahb.cache_key(frame.desc());

        // Fast path 1: steady-state direct-sampled AHB cache hit (zero copy, zero Vulkan alloc).
        let direct_lookup =
            self.lookup_direct_cache(surface, frame.validated.size, frame.ahb_format(), cache_key);
        if let CacheLookup::Hit { value: entry, lease } = direct_lookup {
            let textures = [entry.texture.clone(), entry.texture];
            *crate::lock::lock(&frame.state.direct) = Some(DirectSampleState {
                device: self.device.clone(),
                textures: textures.clone(),
                raw_image: entry.raw_image,
                external_queue_family: self.external_queue_family,
                queue_family_index: self.queue_family_index,
                lease: Some(lease.clone()),
                wait_sem,
            });
            return Ok(fence::ImportStep::Ready((textures, Some(lease))));
        }
        let direct_in_use = matches!(direct_lookup, CacheLookup::InUse);

        // Fast path 2: steady-state YCbCr/external AHB source cache hit (zero image/memory/view
        // create/destroy per frame across ImageReader cycles).
        let blit_lookup = self.lookup_blit_source_cache(
            surface,
            frame.validated.size,
            frame.ahb_format(),
            cache_key,
            frame.explicit_color,
            frame.explicit_full_range,
        );
        if let CacheLookup::Hit { value: entry, lease: src_lease } = blit_lookup {
            drop(owned_ahb);
            return self.enqueue_ycbcr_blit(
                queue,
                surface,
                frame,
                batch,
                entry.source,
                Some(src_lease),
                wait_sem,
            );
        }
        let blit_in_use = matches!(blit_lookup, CacheLookup::InUse);

        // Cache miss (or concurrent InUse one-shot bypass): import AHB into Vulkan.
        let imported = match vulkan::import_ahb_image(
            &self.device,
            self.caps,
            owned_ahb.as_ptr(),
            frame.validated,
            frame.explicit_color,
            frame.explicit_full_range,
        ) {
            Ok(img) => img,
            Err(e) => {
                if let Some(sem) = wait_sem {
                    acquire::destroy_semaphores(&self.device, vec![sem]);
                }
                return Err(e);
            }
        };

        match imported {
            ImportedAhbImage::DirectSample { texture, raw_image } => {
                let lease = if direct_in_use {
                    None
                } else {
                    self.insert_direct_cache(
                        surface,
                        frame.validated.size,
                        frame.ahb_format(),
                        cache_key,
                        DirectAhbEntry { texture: texture.clone(), raw_image },
                    )
                };
                let textures = [texture.clone(), texture];
                *crate::lock::lock(&frame.state.direct) = Some(DirectSampleState {
                    device: self.device.clone(),
                    textures: textures.clone(),
                    raw_image,
                    external_queue_family: self.external_queue_family,
                    queue_family_index: self.queue_family_index,
                    lease: lease.clone(),
                    wait_sem,
                });
                Ok(fence::ImportStep::Ready((textures, lease)))
            }
            ImportedAhbImage::DirectCopy { texture, raw_image, wgpu_format, opaque_alpha } => {
                drop(owned_ahb);
                let (target, lease) =
                    self.acquire_copy(surface, frame.validated.size, wgpu_format, opaque_alpha);
                let mut encoder = self.pending_copy.take().unwrap_or_else(|| {
                    self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("ahb copy"),
                    })
                });
                let full = wgpu::Extent3d {
                    width: frame.validated.size[0],
                    height: frame.validated.size[1],
                    depth_or_array_layers: 1,
                };
                encoder.copy_texture_to_texture(
                    texture.as_image_copy(),
                    target.as_image_copy(),
                    full,
                );
                if opaque_alpha {
                    self.alpha_fill.fill_alpha_one(&self.device, &mut encoder, &target, wgpu_format);
                }
                self.pending_copy = Some(encoder);
                self.pending_copy_sources.push((texture, raw_image));
                if let Some(sem) = wait_sem {
                    self.pending_wait_sems.push(sem);
                }
                let textures = [target.clone(), target];
                self.pending_batch.push(PendingFrame {
                    state: frame.state.clone(),
                    textures: textures.clone(),
                    lease: lease.clone(),
                    in_flight: InFlightFrame {
                        blit: None,
                        src_lease: None,
                        target: Some(textures[0].clone()),
                        lease: lease.clone(),
                        ahb: frame.state.take_ahb(),
                        release: frame.state.take_release(),
                    },
                });
                if !batch {
                    self.flush_batch(queue);
                }
                Ok(fence::ImportStep::Ready((textures, lease)))
            }
            ImportedAhbImage::YcbcrBlit { image, memory, key } => {
                drop(owned_ahb);
                let cached_src = match self.ycbcr.create_source(image, memory, key) {
                    Ok(src) => src,
                    Err(e) => {
                        if let Some(sem) = wait_sem {
                            acquire::destroy_semaphores(&self.device, vec![sem]);
                        }
                        return Err(e);
                    }
                };
                let src_lease = if blit_in_use {
                    None
                } else {
                    self.insert_blit_source_cache(
                        surface,
                        frame.validated.size,
                        frame.ahb_format(),
                        cache_key,
                        BlitSourceEntry {
                            explicit_color: frame.explicit_color,
                            explicit_full_range: frame.explicit_full_range,
                            source: cached_src.clone(),
                        },
                    )
                };
                self.enqueue_ycbcr_blit(
                    queue,
                    surface,
                    frame,
                    batch,
                    cached_src,
                    src_lease,
                    wait_sem,
                )
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_ycbcr_blit(
        &mut self,
        queue: &wgpu::Queue,
        surface: usize,
        frame: &HardwareBuffer,
        batch: bool,
        source: Arc<CachedBlitSource>,
        src_lease: Option<Arc<()>>,
        wait_sem: Option<ash::vk::Semaphore>,
    ) -> Result<fence::ImportStep<([wgpu::Texture; 2], Option<Arc<()>>)>, String> {
        let (target_tex, framebuffer, lease) =
            match self.acquire_blit_target(surface, frame.validated.size, source.key.target_format)
            {
                Ok(t) => t,
                Err(e) => {
                    if let Some(sem) = wait_sem {
                        acquire::destroy_semaphores(&self.device, vec![sem]);
                    }
                    drop(src_lease);
                    return Err(e);
                }
            };
        let target_ref = BlitTarget { texture: target_tex.clone(), framebuffer };
        let (cb, blit_flight) = match self.ycbcr.record_blit(
            source,
            frame.validated.size,
            &target_ref,
            self.external_queue_family,
            self.queue_family_index,
        ) {
            Ok(ok) => ok,
            Err(e) => {
                if let Some(sem) = wait_sem {
                    acquire::destroy_semaphores(&self.device, vec![sem]);
                }
                drop(src_lease);
                return Err(e);
            }
        };
        self.pending_blit_cbs.push(cb);
        if let Some(sem) = wait_sem {
            self.pending_wait_sems.push(sem);
        }
        let textures = [target_tex.clone(), target_tex];
        self.pending_batch.push(PendingFrame {
            state: frame.state.clone(),
            textures: textures.clone(),
            lease: lease.clone(),
            in_flight: InFlightFrame {
                blit: Some(blit_flight),
                src_lease,
                target: Some(textures[0].clone()),
                lease: lease.clone(),
                ahb: frame.state.take_ahb(),
                release: frame.state.take_release(),
            },
        });
        if !batch {
            self.flush_batch(queue);
        }
        Ok(fence::ImportStep::Ready((textures, lease)))
    }

    fn lookup_direct_cache(
        &mut self,
        surface: usize,
        size: [u32; 2],
        ahb_format: u32,
        cache_key: AhbCacheKey,
    ) -> CacheLookup<DirectAhbEntry> {
        let Some(pool) = self.direct_cache.iter_mut().find(|p| p.surface == surface) else {
            return CacheLookup::Miss;
        };
        if pool.size != size || pool.ahb_format != ahb_format {
            pool.size = size;
            pool.ahb_format = ahb_format;
            pool.slots.clear();
            return CacheLookup::Miss;
        }
        pool.slots.lookup(cache_key, |_| true)
    }

    fn insert_direct_cache(
        &mut self,
        surface: usize,
        size: [u32; 2],
        ahb_format: u32,
        cache_key: AhbCacheKey,
        entry: DirectAhbEntry,
    ) -> Option<Arc<()>> {
        let i = match self.direct_cache.iter().position(|p| p.surface == surface) {
            Some(i) => i,
            None => {
                self.direct_cache.push(DirectAhbPool {
                    surface,
                    size,
                    ahb_format,
                    slots: AhbSlotRing::new(),
                });
                self.direct_cache.len() - 1
            }
        };
        let pool = &mut self.direct_cache[i];
        if pool.size != size || pool.ahb_format != ahb_format {
            pool.size = size;
            pool.ahb_format = ahb_format;
            pool.slots.clear();
        }
        pool.slots.insert(cache_key, entry)
    }

    fn lookup_blit_source_cache(
        &mut self,
        surface: usize,
        size: [u32; 2],
        ahb_format: u32,
        cache_key: AhbCacheKey,
        explicit_color: Option<ColorInfo>,
        explicit_full_range: Option<bool>,
    ) -> CacheLookup<BlitSourceEntry> {
        let Some(pool) = self.blit_sources.iter_mut().find(|p| p.surface == surface) else {
            return CacheLookup::Miss;
        };
        if pool.size != size || pool.ahb_format != ahb_format {
            pool.size = size;
            pool.ahb_format = ahb_format;
            pool.slots.clear();
            return CacheLookup::Miss;
        }
        pool.slots.lookup(cache_key, |e| {
            e.explicit_color == explicit_color && e.explicit_full_range == explicit_full_range
        })
    }

    fn insert_blit_source_cache(
        &mut self,
        surface: usize,
        size: [u32; 2],
        ahb_format: u32,
        cache_key: AhbCacheKey,
        entry: BlitSourceEntry,
    ) -> Option<Arc<()>> {
        let i = match self.blit_sources.iter().position(|p| p.surface == surface) {
            Some(i) => i,
            None => {
                self.blit_sources.push(BlitSourcePool {
                    surface,
                    size,
                    ahb_format,
                    slots: AhbSlotRing::new(),
                });
                self.blit_sources.len() - 1
            }
        };
        let pool = &mut self.blit_sources[i];
        if pool.size != size || pool.ahb_format != ahb_format {
            pool.size = size;
            pool.ahb_format = ahb_format;
            pool.slots.clear();
        }
        pool.slots.insert(cache_key, entry)
    }

    fn acquire_copy(
        &mut self,
        surface: usize,
        size: [u32; 2],
        format: wgpu::TextureFormat,
        needs_render_target: bool,
    ) -> (wgpu::Texture, Option<Arc<()>>) {
        let i = match self.copies.iter().position(|p| p.surface == surface) {
            Some(i) => i,
            None => {
                self.copies.push(CopyPool {
                    surface,
                    size,
                    format,
                    needs_render_target,
                    slots: Vec::new(),
                });
                self.copies.len() - 1
            }
        };
        let pool = &mut self.copies[i];
        if pool.size != size
            || pool.format != format
            || (needs_render_target && !pool.needs_render_target)
        {
            pool.size = size;
            pool.format = format;
            pool.needs_render_target = needs_render_target;
            pool.slots.clear();
        }
        if let Some(idx) = pool.slots.iter().position(|s| s.in_use.strong_count() == 0) {
            let mut slot = pool.slots.remove(idx);
            let lease = Arc::new(());
            slot.in_use = Arc::downgrade(&lease);
            let tex = slot.texture.clone();
            pool.slots.push(slot);
            return (tex, Some(lease));
        }
        let mut desc = pipeline::descriptor(size[0], size[1], format);
        desc.usage |= if needs_render_target {
            wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT
        } else {
            wgpu::TextureUsages::COPY_DST
        };
        let tex = self.device.create_texture(&desc);
        if pool.slots.len() < COPY_SLOTS {
            let lease = Arc::new(());
            pool.slots.push(CopySlot { texture: tex.clone(), in_use: Arc::downgrade(&lease) });
            (tex, Some(lease))
        } else {
            (tex, None)
        }
    }

    fn acquire_blit_target(
        &mut self,
        surface: usize,
        size: [u32; 2],
        format: wgpu::TextureFormat,
    ) -> Result<(wgpu::Texture, ash::vk::Framebuffer, Option<Arc<()>>), String> {
        let i = match self.blits.iter().position(|p| p.surface == surface) {
            Some(i) => i,
            None => {
                self.blits.push(BlitPool { surface, size, format, slots: Vec::new() });
                self.blits.len() - 1
            }
        };
        let pool = &mut self.blits[i];
        if pool.size != size || pool.format != format {
            pool.size = size;
            pool.format = format;
            pool.slots.clear();
        }
        if let Some(idx) = pool.slots.iter().position(|s| s.in_use.strong_count() == 0) {
            let mut slot = pool.slots.remove(idx);
            let lease = Arc::new(());
            slot.in_use = Arc::downgrade(&lease);
            let tex = slot.target.texture.clone();
            let fb = slot.target.framebuffer;
            pool.slots.push(slot);
            return Ok((tex, fb, Some(lease)));
        }
        let target = self.ycbcr.create_target(size, format)?;
        let tex = target.texture.clone();
        let fb = target.framebuffer;
        if self.blits[i].slots.len() < COPY_SLOTS {
            let lease = Arc::new(());
            self.blits[i].slots.push(BlitSlot { target, in_use: Arc::downgrade(&lease) });
            Ok((tex, fb, Some(lease)))
        } else {
            Ok((tex, fb, None))
        }
    }
}
