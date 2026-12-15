//! Per-device Android `AHardwareBuffer` importer, direct-sample / YCbCr source caches, 3-slot
//! copy/blit target pools, and batched submission.

use super::abi::{CacheLookup, ExternalQueueFamily};
use super::acquire::{self, InFlightFrame};
use super::vulkan::{self, AlphaFill, ImportedAhbImage};
use super::ycbcr_blit::YcbcrBlitCache;
use super::{DirectSampleState, HardwareBuffer, HardwareBufferState, ImportCapabilities};
use crate::native_surface::fence;
use crate::native_surface::pipeline::completion::{OnRead, ReadWorker};
use std::sync::Arc;
use std::time::Duration;
use rune_gpu::hal::api::Vulkan;

mod pools;
mod submit;

use self::pools::{BlitPool, BlitSourceEntry, BlitSourcePool, CopyPool, DirectAhbEntry, DirectAhbPool};

/// How long the read worker waits for a copy/blit submission before giving up.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

struct PendingFrame {
    state: Arc<HardwareBufferState>,
    textures: [rune_gpu::Texture; 2],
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
    reads: ReadWorker<(rune_gpu::SubmissionIndex, OnRead)>,
    direct_cache: Vec<DirectAhbPool>,
    blit_sources: Vec<BlitSourcePool>,
    copies: Vec<CopyPool>,
    blits: Vec<BlitPool>,
    alpha_fill: AlphaFill,
    ycbcr: YcbcrBlitCache,
    device: rune_gpu::Device,
    queue_family_index: u32,
    external_queue_family: ExternalQueueFamily,
    caps: ImportCapabilities,
    pending_copy: Option<rune_gpu::CommandEncoder>,
    pending_copy_sources: Vec<(rune_gpu::Texture, ash::vk::Image)>,
    unique_copy_images: Vec<ash::vk::Image>,
    pending_blit_cbs: Vec<rune_gpu::CommandBuffer>,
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
    pub(super) fn new(device: &rune_gpu::Device) -> Result<Self, String> {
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
                rune_gpu::PollType::Wait { submission_index: None, timeout: Some(READ_TIMEOUT) },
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
        let tex_bytes = |t: &rune_gpu::Texture| {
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


    pub(super) fn import(
        &mut self,
        queue: &rune_gpu::Queue,
        surface: usize,
        frame: &HardwareBuffer,
        batch: bool,
    ) -> Result<fence::ImportStep<([rune_gpu::Texture; 2], Option<Arc<()>>)>, String> {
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
                    self.device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
                        label: Some("ahb copy"),
                    })
                });
                let full = rune_gpu::Extent3d {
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
}
