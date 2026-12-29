//! Per-device Linux Vulkan dmabuf importer: direct-sampled zero-copy import cache, `COPY_SRC`
//! fallback with 3-slot copy target pool, and batched submission.

use super::acquire;
use super::post::PostProcess;
use super::vulkan::{self, DeviceModifiers};
use super::{DirectSampleState, Dmabuf, DmabufBuffer, DmabufState};
use crate::native_surface::dmabuf_barrier::{
    self, CacheLookup, DmabufSlotRing, ExternalQueueFamily, ReadTarget, TransferPhase,
};
use crate::native_surface::dmabuf_format::{
    self, BarrierAspects, DmabufFormatSpec, ImportMode, ImportPlan,
};
use crate::native_surface::fence;
use crate::native_surface::pipeline;
use crate::native_surface::pipeline::completion::{OnRead, ReadWorker};
use std::collections::VecDeque;
use std::sync::{Arc, Weak};
use std::time::Duration;

/// How many imported buffers an importer keeps per path, and how many of their bytes: a producer
/// cycles a few buffers per stream.
const OPENED: usize = 16;
const OPENED_BYTES: u64 = 512 << 20;
/// Owned copy targets kept per active surface for copy-fallback formats: enough to avoid stalling
/// against in-flight swapchain frames while capping VRAM well below `KEPT_BINDS`.
const COPY_SLOTS: usize = 3;
/// How long the importer waits for its copy to finish before it gives the frame up.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
struct DirectOpened {
    textures: [rune_gpu::Texture; 2],
    raw_image: rune_gpu::vk::Image,
    aspects: BarrierAspects,
}

struct CopySlot {
    /// Lazily created default view of `textures[0]` for render-target post-processing, placed
    /// before `textures` so the `VkImageView` (and dependent `VkFramebuffer` cache entries) drop
    /// ahead of the backing `Texture`.
    dst_view: Option<rune_gpu::TextureView>,
    textures: [rune_gpu::Texture; 2],
    in_use: Weak<()>,
}

struct CopyPool {
    surface: usize,
    size: [u32; 2],
    formats: [rune_gpu::TextureFormat; 2],
    needs_render_target: bool,
    uses_scratch: bool,
    last_import_frame_gen: u64,
    slots: Vec<CopySlot>,
}

struct PendingCopy {
    surface: usize,
    state: Arc<DmabufState>,
    textures: [rune_gpu::Texture; 2],
    lease: Option<Arc<()>>,
}

pub(crate) struct Importer {
    reads: ReadWorker<(rune_gpu::SubmissionIndex, OnRead)>,
    device: rune_gpu::Device,
    queue_family_index: u32,
    external_queue_family: ExternalQueueFamily,
    has_external_semaphore_fd: bool,
    modifiers: DeviceModifiers,
    direct_opened: DmabufSlotRing<DmabufBuffer, DirectOpened>,
    opened: VecDeque<(Weak<DmabufBuffer>, rune_gpu::Texture, rune_gpu::vk::Image, BarrierAspects)>,
    copies: Vec<CopyPool>,
    last_copy_surface: Option<usize>,
    post: PostProcess,
    pending_copy: Option<rune_gpu::CommandEncoder>,
    pending_sources: Vec<(rune_gpu::Texture, rune_gpu::vk::Image, BarrierAspects)>,
    pending_batch: Vec<PendingCopy>,
    pending_wait_sems: Vec<rune_gpu::vk::Semaphore>,
    raw_images: Vec<(rune_gpu::vk::Image, BarrierAspects)>,
    unique_images: Vec<(rune_gpu::vk::Image, BarrierAspects)>,
}

impl Drop for Importer {
    fn drop(&mut self) {
        self.pending_copy = None;
        self.pending_sources.clear();
        self.pending_batch.clear();
        acquire::destroy_semaphores(&self.device, std::mem::take(&mut self.pending_wait_sems));
        self.stop();
    }
}

impl Importer {
    #[allow(unsafe_code)]
    pub(super) fn new(device: &rune_gpu::Device) -> Result<Self, String> {
        if !device.features().contains(rune_gpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF) {
            return Err("this GPU device doesn't import dmabufs".into());
        }
        let queue_family_index = device
            .try_graphics_queue_family()
            .ok_or("dmabufs need Rune's Vulkan backend")?;
        let external_queue_family =
            ExternalQueueFamily::from_extension_support(device.has_queue_family_foreign());
        let has_external_semaphore_fd = device.has_external_semaphore_fd();
        let modifiers = vulkan::query_device_modifiers(device);
        let reads = ReadWorker::spawn_device("rune-dmabuf-read", device.clone(), READ_TIMEOUT)
            .map_err(|e| format!("start the dmabuf read thread: {e}"))?;
        Ok(Self {
            reads,
            device: device.clone(),
            queue_family_index,
            external_queue_family,
            has_external_semaphore_fd,
            modifiers,
            direct_opened: DmabufSlotRing::new(OPENED, OPENED_BYTES),
            opened: VecDeque::new(),
            copies: Vec::new(),
            last_copy_surface: None,
            post: PostProcess::default(),
            pending_copy: None,
            pending_sources: Vec::new(),
            pending_batch: Vec::new(),
            pending_wait_sems: Vec::new(),
            raw_images: Vec::new(),
            unique_images: Vec::new(),
        })
    }

    #[allow(dead_code)]
    pub(crate) fn is_idle(&self) -> bool {
        self.reads.is_idle()
            && self.pending_copy.is_none()
            && self.pending_batch.is_empty()
            && self.pending_wait_sems.is_empty()
    }

    pub(crate) fn retire_when_idle(&mut self) -> bool {
        if self.pending_copy.is_none()
            && self.pending_batch.is_empty()
            && self.pending_wait_sems.is_empty()
        {
            self.reads.retire_when_idle()
        } else {
            false
        }
    }

    pub(crate) fn stop(&mut self) {
        self.reads.stop();
    }

    pub(crate) fn flush_batch(&mut self, queue: &rune_gpu::Queue) {
        let wait_sems = std::mem::take(&mut self.pending_wait_sems);
        let Some(encoder) = self.pending_copy.take() else {
            acquire::destroy_semaphores(&self.device, wait_sems);
            self.pending_sources.clear();
            self.pending_batch.clear();
            return;
        };
        self.raw_images.clear();
        self.raw_images.extend(self.pending_sources.iter().map(|(_, raw, aspects)| (*raw, *aspects)));
        dmabuf_barrier::dedup_handles_into(&self.raw_images, &mut self.unique_images);
        let acquire_cb = vulkan::encode_barrier_cb(
            &self.device,
            TransferPhase::Acquire,
            ReadTarget::TransferSrc,
            self.external_queue_family,
            self.queue_family_index,
            &self.unique_images,
        );
        let copy = encoder.finish();
        let release_cb = vulkan::encode_barrier_cb(
            &self.device,
            TransferPhase::Release,
            ReadTarget::TransferSrc,
            self.external_queue_family,
            self.queue_family_index,
            &self.unique_images,
        );
        acquire::stage_wait_semaphores(queue, &wait_sems);
        let submission = queue.submit([acquire_cb, Some(copy), release_cb].into_iter().flatten());
        self.pending_sources.clear();
        let mut callbacks = Vec::with_capacity(self.pending_batch.len());
        for item in self.pending_batch.drain(..) {
            crate::native_surface::lock::lock(&item.state.copies)
                .push((self.device.clone(), item.textures, item.lease));
            if let Some(f) = item.state.tell() {
                callbacks.push(f);
            }
        }
        acquire::finish_wait_semaphores(
            &mut self.reads,
            &self.device,
            READ_TIMEOUT,
            submission,
            wait_sems,
            callbacks,
        );
    }

    pub(super) fn import(
        &mut self,
        queue: &rune_gpu::Queue,
        surface: usize,
        frame: &Dmabuf,
        batch: bool,
    ) -> Result<fence::ImportStep<([rune_gpu::Texture; 2], bool)>, String> {
        self.last_copy_surface = None;
        if let Some(ds) = crate::native_surface::lock::lock(&frame.state.direct).as_ref() {
            if ds.device == self.device {
                return Ok(fence::ImportStep::Ready((ds.textures.clone(), ds.lease.is_some())));
            }
            return Err(
                "the producer may be writing this dmabuf again; another GPU device read it first"
                    .into(),
            );
        }
        if let Some((_, copy, lease)) = crate::native_surface::lock::lock(&frame.state.copies)
            .iter()
            .find(|(d, _, _)| *d == self.device)
        {
            let reusable = lease.is_some()
                && self
                    .copies
                    .iter()
                    .any(|p| p.surface == surface && p.slots.iter().any(|s| s.textures == *copy));
            self.last_copy_surface = Some(surface);
            return Ok(fence::ImportStep::Ready((copy.clone(), reusable)));
        }
        if let Some(pending) =
            self.pending_batch.iter().find(|p| Arc::ptr_eq(&p.state, &frame.state))
        {
            let reusable = pending.lease.is_some() && pending.surface == surface;
            let textures = pending.textures.clone();
            self.last_copy_surface = Some(surface);
            return Ok(fence::ImportStep::Ready((textures, reusable)));
        }
        if frame.told() {
            return Err(
                "the producer may be writing this dmabuf again; another GPU device read it first"
                    .into(),
            );
        }
        let spec = frame.buffer.spec;
        let plan = dmabuf_format::plan_import(
            spec,
            frame.buffer.modifier,
            frame.buffer.planes.len(),
            frame.buffer.same_backing,
            self.modifiers.for_tag(spec.vk_format),
            self.device.features(),
            frame.prefer_copy,
        )?;

        let mut wait_sem = None;
        if let Some(acq) = &frame.acquire {
            let ready = acq.poll_ready()?;
            match fence::resolve_wait_strategy(
                true,
                ready,
                acq.wait_mode(),
                self.has_external_semaphore_fd,
            ) {
                fence::WaitStrategy::ReadyNow => {}
                fence::WaitStrategy::DeferOffThread => {
                    return Ok(fence::ImportStep::Deferred(acquire::make_wait_step(acq.dup_fd()?)));
                }
                fence::WaitStrategy::GpuWait => {
                    wait_sem =
                        Some(acquire::import_sync_file_semaphore(&self.device, acq.dup_fd()?)?);
                }
            }
        }

        match plan.mode {
            ImportMode::DirectSample { .. } | ImportMode::DirectSamplePlanes => {
                let aspects = dmabuf_format::barrier_aspects(spec, plan.binding);
                let (entry, lease) = match self.direct_opened.lookup(&frame.buffer) {
                    CacheLookup::Hit { value, lease } => (value, Some(lease)),
                    lookup @ (CacheLookup::Miss | CacheLookup::InUse) => {
                        let imported =
                            match self.import_direct_texture(&frame.buffer, plan, aspects) {
                                Ok(ok) => ok,
                                Err(e) => {
                                    if let Some(sem) = wait_sem {
                                        acquire::destroy_semaphores(&self.device, vec![sem]);
                                    }
                                    return Err(e);
                                }
                            };
                        let lease = if matches!(lookup, CacheLookup::InUse) {
                            None
                        } else {
                            self.direct_opened.insert(
                                &frame.buffer,
                                frame.buffer.bytes(),
                                imported.clone(),
                            )
                        };
                        (imported, lease)
                    }
                };
                let reusable = lease.is_some();
                let textures = entry.textures;
                *crate::native_surface::lock::lock(&frame.state.direct) = Some(DirectSampleState {
                    device: self.device.clone(),
                    textures: textures.clone(),
                    raw_image: entry.raw_image,
                    aspects: entry.aspects,
                    external_queue_family: self.external_queue_family,
                    queue_family_index: self.queue_family_index,
                    lease,
                    wait_sem,
                    sampled: false,
                });
                Ok(fence::ImportStep::Ready((textures, reusable)))
            }
            ImportMode::Copy => {
                let (textures, lease) = match self.encode_copy(surface, &frame.buffer, plan) {
                    Ok(ok) => ok,
                    Err(e) => {
                        if let Some(sem) = wait_sem {
                            acquire::destroy_semaphores(&self.device, vec![sem]);
                        }
                        return Err(e);
                    }
                };
                if let Some(sem) = wait_sem {
                    self.pending_wait_sems.push(sem);
                }
                let reusable = lease.is_some();
                self.pending_batch.push(PendingCopy {
                    surface,
                    state: frame.state.clone(),
                    textures: textures.clone(),
                    lease,
                });
                self.last_copy_surface = Some(surface);
                if !batch {
                    self.flush_batch(queue);
                }
                Ok(fence::ImportStep::Ready((textures, reusable)))
            }
        }
    }

    /// Stamps `frame_gen` onto the `CopyPool` used by the immediately preceding ready copy import.
    pub(crate) fn note_import_gen(&mut self, frame_gen: u64) {
        if let Some(surface) = self.last_copy_surface.take()
            && let Some(pool) = self.copies.iter_mut().find(|p| p.surface == surface)
        {
            pool.last_import_frame_gen = frame_gen;
        }
    }

    pub(crate) fn forget_gone(&mut self, mut is_live_dmabuf: impl FnMut(usize) -> bool) -> bool {
        let purged_direct = self.direct_opened.purge_dead();
        let before = self.opened.len() + self.copies.len();
        self.opened.retain(|(live, _, _, _)| live.strong_count() > 0);
        self.copies.retain(|p| is_live_dmabuf(p.surface));
        purged_direct || self.opened.len() + self.copies.len() < before
    }

    /// Shrinks idle (`current_frame_gen > last_import_frame_gen`) or unshown (`!is_shown`)
    /// surfaces' `CopyPool`s from `COPY_SLOTS` down to 1 resident slot while preserving any
    /// actively leased (`in_use.strong_count() > 0`) slots, and drops `PostProcess::scratch`
    /// when no shown 10-bit swizzle pool is active and no unsubmitted copy batch is pending.
    /// Already-submitted copies keep referenced Vulkan objects alive via `EncoderUses` until GPU
    /// completion. Returns `true` when at least one GPU allocation was released.
    pub(crate) fn trim_idle_copies_with(
        &mut self,
        current_frame_gen: u64,
        is_shown: impl Fn(usize) -> bool,
        evicted_out: &mut Vec<rune_gpu::Texture>,
    ) -> bool {
        let mut dropped = false;
        let mut scratch_active = false;
        for pool in &mut self.copies {
            if is_pool_active(is_shown(pool.surface), pool.last_import_frame_gen, current_frame_gen) {
                scratch_active |= pool.uses_scratch;
                continue;
            }
            dropped |= retain_trimmed_slots(
                &mut pool.slots,
                |slot| slot.in_use.strong_count() > 0,
                |slot| {
                    slot.dst_view = None;
                    evicted_out.push(slot.textures[0].clone());
                },
            );
        }
        if should_drop_scratch(
            scratch_active,
            self.pending_copy.is_some(),
            !self.pending_batch.is_empty(),
        ) && self.post.drop_scratch()
        {
            dropped = true;
        }
        dropped
    }

    fn acquire_copy(
        &mut self,
        surface: usize,
        size: [u32; 2],
        spec: &DmabufFormatSpec,
    ) -> ([rune_gpu::Texture; 2], Option<rune_gpu::TextureView>, Option<Arc<()>>) {
        let formats = spec.copy_formats;
        let needs_render_target = spec.needs_render_target();
        let needs_view = spec.logical_planes != 2 && needs_render_target;
        let uses_scratch = spec.logical_planes != 2 && spec.swap_rb;
        let i = match self.copies.iter().position(|p| p.surface == surface) {
            Some(i) => i,
            None => {
                self.copies.push(CopyPool {
                    surface,
                    size,
                    formats,
                    needs_render_target,
                    uses_scratch,
                    last_import_frame_gen: 0,
                    slots: Vec::new(),
                });
                self.copies.len() - 1
            }
        };
        let pool = &mut self.copies[i];
        pool.uses_scratch = uses_scratch;
        if pool.size != size
            || pool.formats != formats
            || (needs_render_target && !pool.needs_render_target)
        {
            pool.size = size;
            pool.formats = formats;
            pool.needs_render_target = needs_render_target;
            pool.slots.clear();
        }
        if let Some(idx) = pool.slots.iter().position(|s| s.in_use.strong_count() == 0) {
            let mut slot = pool.slots.remove(idx);
            let lease = Arc::new(());
            slot.in_use = Arc::downgrade(&lease);
            let dst_view = needs_view.then(|| {
                slot.dst_view
                    .get_or_insert_with(|| slot.textures[0].create_view(&Default::default()))
                    .clone()
            });
            let textures = slot.textures.clone();
            pool.slots.push(slot);
            return (textures, dst_view, Some(lease));
        }
        let extra = if needs_render_target {
            rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::RENDER_ATTACHMENT
        } else {
            rune_gpu::TextureUsages::COPY_DST
        };
        let mut d0 = pipeline::descriptor(size[0], size[1], formats[0]);
        d0.usage |= extra;
        let t0 = self.device.create_texture(&d0);
        let textures = if spec.logical_planes == 2 {
            let [cw, ch] = spec.plane_copy_extent(size, 1);
            let mut d1 = pipeline::descriptor(cw, ch, formats[1]);
            d1.usage |= rune_gpu::TextureUsages::COPY_DST;
            [t0, self.device.create_texture(&d1)]
        } else {
            [t0.clone(), t0]
        };
        let dst_view = needs_view.then(|| textures[0].create_view(&Default::default()));
        if pool.slots.len() < COPY_SLOTS {
            let lease = Arc::new(());
            pool.slots.push(CopySlot {
                dst_view: dst_view.clone(),
                textures: textures.clone(),
                in_use: Arc::downgrade(&lease),
            });
            (textures, dst_view, Some(lease))
        } else {
            (textures, dst_view, None)
        }
    }

    fn encode_copy(
        &mut self,
        surface: usize,
        buffer: &Arc<DmabufBuffer>,
        plan: ImportPlan,
    ) -> Result<([rune_gpu::Texture; 2], Option<Arc<()>>), String> {
        let spec = buffer.spec;
        let (source, raw_image, aspects) = self.copy_source(buffer, plan)?;
        let (targets, dst_view, lease) = self.acquire_copy(surface, buffer.size, spec);
        let mut encoder = self.pending_copy.take().unwrap_or_else(|| {
            self.device
                .create_command_encoder(&rune_gpu::CommandEncoderDescriptor { label: Some("dmabuf copy") })
        });
        let full =
            rune_gpu::Extent3d { width: buffer.size[0], height: buffer.size[1], depth_or_array_layers: 1 };
        if spec.logical_planes == 2 {
            let [cw, ch] = spec.plane_copy_extent(buffer.size, 1);
            let chroma = rune_gpu::Extent3d { width: cw, height: ch, depth_or_array_layers: 1 };
            encoder.copy_texture_to_texture(
                rune_gpu::TexelCopyTextureInfo {
                    texture: &source,
                    mip_level: 0,
                    origin: rune_gpu::Origin3d::ZERO,
                    aspect: rune_gpu::TextureAspect::Plane0,
                },
                targets[0].as_image_copy(),
                full,
            );
            encoder.copy_texture_to_texture(
                rune_gpu::TexelCopyTextureInfo {
                    texture: &source,
                    mip_level: 0,
                    origin: rune_gpu::Origin3d::ZERO,
                    aspect: rune_gpu::TextureAspect::Plane1,
                },
                targets[1].as_image_copy(),
                chroma,
            );
        } else if spec.swap_rb {
            let view = dst_view.as_ref().expect("swap_rb copy allocates cached dst_view");
            self.post.copy_swap_rb_10bit(
                &self.device,
                &mut encoder,
                &source,
                view,
                buffer.size,
                spec.opaque_alpha,
            );
        } else {
            encoder.copy_texture_to_texture(
                source.as_image_copy(),
                targets[0].as_image_copy(),
                full,
            );
            if spec.opaque_alpha {
                let view = dst_view.as_ref().expect("opaque_alpha copy allocates cached dst_view");
                self.post.fill_alpha_one(
                    &self.device,
                    &mut encoder,
                    view,
                    spec.copy_formats[0],
                );
            }
        }
        self.pending_copy = Some(encoder);
        self.pending_sources.push((source, raw_image, aspects));
        Ok((targets, lease))
    }

    #[allow(unsafe_code)]
    fn import_direct_texture(
        &self,
        buffer: &DmabufBuffer,
        plan: ImportPlan,
        aspects: BarrierAspects,
    ) -> Result<DirectOpened, String> {
        let [width, height] = buffer.size;
        if matches!(plan.mode, ImportMode::DirectSamplePlanes) {
            let [cw, ch] = buffer.spec.plane_copy_extent(buffer.size, 1);
            let d0 = pipeline::descriptor(width, height, buffer.spec.copy_formats[0]);
            let d1 = pipeline::descriptor(cw, ch, buffer.spec.copy_formats[1]);
            let (textures, raw_image) = vulkan::import_vk_image_planes(
                &self.device,
                buffer,
                plan,
                [&d0, &d1],
                rune_gpu::vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            )?;
            return Ok(DirectOpened { textures, raw_image, aspects });
        }
        let desc = pipeline::descriptor(width, height, buffer.spec.hal_format);
        let (texture, raw_image) = vulkan::import_vk_image(
            &self.device,
            buffer,
            plan,
            &desc,
            rune_gpu::vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        )?;
        Ok(DirectOpened { textures: [texture.clone(), texture], raw_image, aspects })
    }

    #[allow(unsafe_code)]
    fn copy_source(
        &mut self,
        buffer: &Arc<DmabufBuffer>,
        plan: ImportPlan,
    ) -> Result<(rune_gpu::Texture, rune_gpu::vk::Image, BarrierAspects), String> {
        self.opened.retain(|(live, _, _, _)| live.strong_count() > 0);
        if let Some((_, texture, raw_image, aspects)) =
            self.opened.iter().find(|(live, _, _, _)| std::ptr::eq(live.as_ptr(), Arc::as_ptr(buffer)))
        {
            return Ok((texture.clone(), *raw_image, *aspects));
        }
        let spec = buffer.spec;
        let aspects = dmabuf_format::barrier_aspects(spec, plan.binding);
        let [width, height] = buffer.size;
        let mut desc = pipeline::descriptor(width, height, spec.hal_format);
        desc.usage = rune_gpu::TextureUsages::COPY_SRC;
        let (texture, raw_image) = vulkan::import_vk_image(
            &self.device,
            buffer,
            plan,
            &desc,
            rune_gpu::vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
        )?;
        self.opened.push_back((Arc::downgrade(buffer), texture.clone(), raw_image, aspects));
        let bytes =
            |opened: &VecDeque<(Weak<DmabufBuffer>, rune_gpu::Texture, rune_gpu::vk::Image, BarrierAspects)>| {
                opened.iter().filter_map(|(b, _, _, _)| b.upgrade()).map(|b| b.bytes()).sum::<u64>()
            };
        while self.opened.len() > OPENED
            || (self.opened.len() > 1 && bytes(&self.opened) > OPENED_BYTES)
        {
            self.opened.pop_front();
        }
        Ok((texture, raw_image, aspects))
    }

    pub(crate) fn idle_pool_residency(&self) -> (u64, u32) {
        let (bytes, slots) = self
            .copies
            .iter()
            .flat_map(|p| &p.slots)
            .filter(|s| s.in_use.strong_count() == 0)
            .fold((0u64, 0u32), |(b, n), s| {
                let (sb, sn) = pipeline::copy_slot_bytes(&s.textures);
                (b.saturating_add(sb), n.saturating_add(sn))
            });
        let (scratch_bytes, scratch_slots) = self.post.scratch_residency();
        (bytes.saturating_add(scratch_bytes), slots.saturating_add(scratch_slots))
    }
}

const fn is_pool_active(shown: bool, last_import_frame_gen: u64, current_frame_gen: u64) -> bool {
    shown && last_import_frame_gen >= current_frame_gen
}

const fn should_drop_scratch(scratch_active: bool, pending_copy: bool, pending_batch: bool) -> bool {
    !scratch_active && !pending_copy && !pending_batch
}

fn retain_trimmed_slots<T>(
    slots: &mut Vec<T>,
    is_leased: impl Fn(&T) -> bool,
    mut on_evict: impl FnMut(&mut T),
) -> bool {
    if slots.len() <= 1 {
        return false;
    }
    let leased_count = slots.iter().filter(|s| is_leased(s)).count();
    let mut idle_to_keep = usize::from(leased_count == 0);
    let before = slots.len();
    slots.retain_mut(|slot| {
        if is_leased(slot) {
            true
        } else if idle_to_keep > 0 {
            idle_to_keep -= 1;
            true
        } else {
            on_evict(slot);
            false
        }
    });
    if slots.len() < before {
        slots.shrink_to_fit();
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::{is_pool_active, retain_trimmed_slots, should_drop_scratch};
    use std::sync::{Arc, Weak};

    struct MockSlot {
        id: u32,
        dst_view: Option<u32>,
        in_use: Weak<()>,
    }

    #[test]
    fn retain_trimmed_slots_keeps_one_idle_or_all_leased_and_clears_view_first() {
        let mut empty: Vec<MockSlot> = Vec::new();
        assert!(!retain_trimmed_slots(&mut empty, |s| s.in_use.strong_count() > 0, |_| {}));

        let mut slots = (0..3)
            .map(|id| MockSlot { id, dst_view: Some(id + 10), in_use: Weak::new() })
            .collect::<Vec<_>>();
        let mut evicted = Vec::new();
        assert!(retain_trimmed_slots(
            &mut slots,
            |s| s.in_use.strong_count() > 0,
            |s| {
                s.dst_view = None;
                evicted.push((s.id, s.dst_view.is_none()));
            },
        ));
        assert_eq!(slots.iter().map(|s| s.id).collect::<Vec<_>>(), vec![0]);
        assert_eq!(slots[0].dst_view, Some(10));
        assert_eq!(evicted, vec![(1, true), (2, true)]);
        assert!(!retain_trimmed_slots(&mut slots, |s| s.in_use.strong_count() > 0, |_| {}));

        let lease_mid = Arc::new(());
        let mut one_leased = vec![
            MockSlot { id: 0, dst_view: Some(0), in_use: Weak::new() },
            MockSlot { id: 1, dst_view: Some(1), in_use: Arc::downgrade(&lease_mid) },
            MockSlot { id: 2, dst_view: Some(2), in_use: Weak::new() },
        ];
        evicted.clear();
        assert!(retain_trimmed_slots(
            &mut one_leased,
            |s| s.in_use.strong_count() > 0,
            |s| {
                s.dst_view = None;
                evicted.push((s.id, s.dst_view.is_none()));
            },
        ));
        assert_eq!(one_leased.iter().map(|s| s.id).collect::<Vec<_>>(), vec![1]);
        assert_eq!(one_leased[0].dst_view, Some(1));
        assert_eq!(evicted, vec![(0, true), (2, true)]);

        let lease_a = Arc::new(());
        let lease_b = Arc::new(());
        let mut two_leased = vec![
            MockSlot { id: 0, dst_view: Some(0), in_use: Arc::downgrade(&lease_a) },
            MockSlot { id: 1, dst_view: Some(1), in_use: Weak::new() },
            MockSlot { id: 2, dst_view: Some(2), in_use: Arc::downgrade(&lease_b) },
        ];
        evicted.clear();
        assert!(retain_trimmed_slots(
            &mut two_leased,
            |s| s.in_use.strong_count() > 0,
            |s| {
                s.dst_view = None;
                evicted.push((s.id, s.dst_view.is_none()));
            },
        ));
        assert_eq!(two_leased.iter().map(|s| s.id).collect::<Vec<_>>(), vec![0, 2]);
        assert_eq!(evicted, vec![(1, true)]);
        assert!(!retain_trimmed_slots(&mut two_leased, |s| s.in_use.strong_count() > 0, |_| {}));
    }

    #[test]
    fn pool_activity_and_scratch_drop_gates() {
        assert!(is_pool_active(true, 5, 5));
        assert!(is_pool_active(true, 6, 5));
        assert!(!is_pool_active(true, 4, 5));
        assert!(!is_pool_active(false, 5, 5));

        assert!(should_drop_scratch(false, false, false));
        assert!(!should_drop_scratch(true, false, false));
        assert!(!should_drop_scratch(false, true, false));
        assert!(!should_drop_scratch(false, false, true));
    }
}
