//! Per-device Android `AHardwareBuffer` importer, 3-slot copy/blit pools, and batched submission.

use super::abi::{AhbBarrierSpec, ExternalQueueFamily, ReadTarget, TransferPhase};
use super::acquire::{self, InFlightFrame};
use super::blit_target::BlitTarget;
use super::vulkan::{self, AlphaFill, ImportedAhbImage};
use super::ycbcr_blit::YcbcrBlitCache;
use super::{HardwareBuffer, HardwareBufferState, ImportCapabilities};
use crate::native_surface::pipeline::completion::{OnRead, ReadWorker};
use crate::native_surface::{fence, pipeline};
use std::sync::{Arc, Weak};
use std::time::Duration;
use wgpu::hal::api::Vulkan;

/// Owned copy/blit targets kept per active surface to avoid stalling against in-flight frames.
const COPY_SLOTS: usize = 3;
/// How long the read worker waits for a copy/blit submission before giving up.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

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
    // Field order matters: `reads` drops first (joining the worker thread and running all pending
    // `BlitInFlight::destroy` callbacks) before `ycbcr` destroys cached pipelines & render passes.
    reads: ReadWorker<(wgpu::SubmissionIndex, OnRead)>,
    device: wgpu::Device,
    queue_family_index: u32,
    external_queue_family: ExternalQueueFamily,
    caps: ImportCapabilities,
    copies: Vec<CopyPool>,
    blits: Vec<BlitPool>,
    alpha_fill: AlphaFill,
    ycbcr: YcbcrBlitCache,
    pending_copy: Option<wgpu::CommandEncoder>,
    pending_copy_sources: Vec<(wgpu::Texture, ash::vk::Image)>,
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
        for mut item in self.pending_batch.drain(..) {
            if let Some(blit) = item.in_flight.blit.take() {
                blit.destroy(&self.device);
            }
            drop(item.in_flight.target.take());
            drop(item.in_flight.lease.take());
            drop(item.in_flight.ahb.take());
            drop(item.in_flight.release.take());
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
            device: device.clone(),
            queue_family_index,
            external_queue_family,
            caps,
            copies: Vec::new(),
            blits: Vec::new(),
            alpha_fill: AlphaFill::default(),
            ycbcr: YcbcrBlitCache::new(device.clone()),
            pending_copy: None,
            pending_copy_sources: Vec::new(),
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
        let before = self.copies.len() + self.blits.len();
        self.copies.retain(|p| is_live_ahb(p.surface));
        self.blits.retain(|p| is_live_ahb(p.surface));
        self.copies.len() + self.blits.len() < before
    }

    #[allow(unsafe_code)]
    fn encode_copy_barrier(
        &self,
        phase: TransferPhase,
        images: &[ash::vk::Image],
    ) -> Option<wgpu::CommandBuffer> {
        if images.is_empty() {
            return None;
        }
        let spec = AhbBarrierSpec::plan(
            phase,
            ReadTarget::TransferSrc,
            self.external_queue_family,
            self.queue_family_index,
        );
        let label = match phase {
            TransferPhase::Acquire => "ahb acquire barrier",
            TransferPhase::Release => "ahb release barrier",
        };
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
        // SAFETY: borrows raw Vulkan device only to record `vkCmdPipelineBarrier`.
        let hal_device = unsafe { self.device.as_hal::<Vulkan>() }?;
        let mut recorded = false;
        // SAFETY: `encoder` is fresh; `images` are live `TRANSFER_SRC` AHB images on `hal_device`.
        unsafe {
            encoder.as_hal_mut::<Vulkan, _, _>(|hal_enc| {
                if let Some(hal_enc) = hal_enc {
                    vulkan::encode_barrier_into(
                        hal_device.raw_device(),
                        hal_enc.raw_handle(),
                        spec,
                        images,
                    );
                    recorded = true;
                }
            });
        }
        drop(hal_device);
        recorded.then(|| encoder.finish())
    }

    pub(crate) fn flush_batch(&mut self, queue: &wgpu::Queue) {
        let wait_sems = std::mem::take(&mut self.pending_wait_sems);
        let copy_encoder = self.pending_copy.take();
        let blit_cbs = std::mem::take(&mut self.pending_blit_cbs);
        if copy_encoder.is_none() && blit_cbs.is_empty() {
            acquire::destroy_semaphores(&self.device, wait_sems);
            self.pending_copy_sources.clear();
            for mut item in self.pending_batch.drain(..) {
                if let Some(blit) = item.in_flight.blit.take() {
                    blit.destroy(&self.device);
                }
                drop(item.in_flight.target.take());
                drop(item.in_flight.lease.take());
                drop(item.in_flight.ahb.take());
                drop(item.in_flight.release.take());
            }
            return;
        }

        let mut unique_copy_images: Vec<ash::vk::Image> = Vec::new();
        for &(_, img) in &self.pending_copy_sources {
            if !unique_copy_images.contains(&img) {
                unique_copy_images.push(img);
            }
        }
        let mut cbs = Vec::with_capacity(blit_cbs.len() + 3);
        if let Some(encoder) = copy_encoder {
            if let Some(acq) = self.encode_copy_barrier(TransferPhase::Acquire, &unique_copy_images)
            {
                cbs.push(acq);
            }
            cbs.push(encoder.finish());
            if let Some(rel) = self.encode_copy_barrier(TransferPhase::Release, &unique_copy_images)
            {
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
        if let Some(acq) = &frame.acquire {
            let ready = acq.poll_ready()?;
            match fence::resolve_wait_strategy(
                true,
                ready,
                acq.wait_mode(),
                self.caps.external_semaphore_fd,
            ) {
                fence::WaitStrategy::ReadyNow | fence::WaitStrategy::GpuWait => {}
                fence::WaitStrategy::DeferOffThread => {
                    return Ok(fence::ImportStep::Deferred(acquire::make_wait_step(acq.dup_fd()?)));
                }
            }
        }

        let Some(owned_ahb) = frame.state.take_ahb() else {
            return Err(
                "the producer may be writing this AHardwareBuffer again; another GPU device read it first"
                    .into(),
            );
        };
        let release_guard = frame.state.take_release();

        let mut wait_sem = None;
        if let Some(acq) = &frame.acquire {
            let ready = acq.poll_ready()?;
            if fence::resolve_wait_strategy(
                true,
                ready,
                acq.wait_mode(),
                self.caps.external_semaphore_fd,
            ) == fence::WaitStrategy::GpuWait
            {
                match acquire::import_sync_file_semaphore(&self.device, acq.dup_fd()?) {
                    Ok(sem) => wait_sem = Some(sem),
                    Err(e) => {
                        drop(owned_ahb);
                        drop(release_guard);
                        return Err(e);
                    }
                }
            }
        }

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
                drop(owned_ahb);
                drop(release_guard);
                return Err(e);
            }
        };

        let (textures, lease, blit_in_flight) = match imported {
            ImportedAhbImage::DirectCopy { texture, raw_image, wgpu_format, opaque_alpha } => {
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
                ([target.clone(), target], lease, None)
            }
            ImportedAhbImage::YcbcrBlit { image, memory, key } => {
                let (target_tex, framebuffer, lease) = match self.acquire_blit_target(
                    surface,
                    frame.validated.size,
                    key.target_format,
                ) {
                    Ok(t) => t,
                    Err(e) => {
                        destroy_raw_ahb_image(&self.device, image, memory);
                        if let Some(sem) = wait_sem {
                            acquire::destroy_semaphores(&self.device, vec![sem]);
                        }
                        drop(owned_ahb);
                        drop(release_guard);
                        return Err(e);
                    }
                };
                let target_ref = BlitTarget { texture: target_tex.clone(), framebuffer };
                let (cb, blit_flight) = match self.ycbcr.record_blit(
                    image,
                    memory,
                    frame.validated.size,
                    key,
                    &target_ref,
                    self.external_queue_family,
                    self.queue_family_index,
                ) {
                    Ok(ok) => ok,
                    Err(e) => {
                        if let Some(sem) = wait_sem {
                            acquire::destroy_semaphores(&self.device, vec![sem]);
                        }
                        drop(owned_ahb);
                        drop(release_guard);
                        return Err(e);
                    }
                };
                self.pending_blit_cbs.push(cb);
                ([target_tex.clone(), target_tex], lease, Some(blit_flight))
            }
        };

        if let Some(sem) = wait_sem {
            self.pending_wait_sems.push(sem);
        }
        self.pending_batch.push(PendingFrame {
            state: frame.state.clone(),
            textures: textures.clone(),
            lease: lease.clone(),
            in_flight: InFlightFrame {
                blit: blit_in_flight,
                target: Some(textures[0].clone()),
                lease: lease.clone(),
                ahb: Some(owned_ahb),
                release: release_guard,
            },
        });
        if !batch {
            self.flush_batch(queue);
        }
        Ok(fence::ImportStep::Ready((textures, lease)))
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

#[allow(unsafe_code)]
fn destroy_raw_ahb_image(
    device: &wgpu::Device,
    image: ash::vk::Image,
    memory: ash::vk::DeviceMemory,
) {
    // SAFETY: borrows raw Vulkan device to clean up an unsubmitted AHB image + memory on error.
    if let Some(hal) = unsafe { device.as_hal::<Vulkan>() } {
        let raw = hal.raw_device();
        // SAFETY: `image` and `memory` were never submitted to any queue.
        unsafe {
            raw.destroy_image(image, None);
            raw.free_memory(memory, None);
        }
    }
}