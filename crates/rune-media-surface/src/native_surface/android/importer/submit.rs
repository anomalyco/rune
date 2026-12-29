//! Batched submission and YCbCr blit enqueueing for the [`Importer`](super::Importer).

use super::super::{HardwareBuffer, ImportedAhb};
use super::super::abi::{ReadTarget, TransferPhase};
use super::super::acquire::{self, InFlightFrame};
use super::super::blit_target::BlitTarget;
use super::super::vulkan;
use super::super::ycbcr_blit::CachedBlitSource;
use super::{Importer, PendingFrame, READ_TIMEOUT};
use crate::native_surface::{SurfaceImportPath, fence};
use std::sync::Arc;

impl Importer {
    pub(crate) fn flush_batch(&mut self, queue: &rune_gpu::Queue) {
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
            crate::native_surface::lock::lock(&item.state.copies).push((
                self.device.clone(),
                item.textures,
                item.lease,
                item.path,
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

    #[allow(clippy::too_many_arguments)]
    pub(super) fn enqueue_ycbcr_blit(
        &mut self,
        queue: &rune_gpu::Queue,
        surface: usize,
        frame: &HardwareBuffer,
        batch: bool,
        source: Arc<CachedBlitSource>,
        src_lease: Option<Arc<()>>,
        wait_sem: Option<rune_gpu::vk::Semaphore>,
    ) -> Result<fence::ImportStep<ImportedAhb>, String> {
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
        // Keep `ahb` and `on_release` on `frame.state` when a live direct-sampled import already
        // owns this frame (e.g. an on-demand `surface_texture` export of a direct-sampled YCbCr
        // frame) so the producer cannot overwrite the buffer before the direct draw retires.
        let has_live_direct = crate::native_surface::lock::lock(&frame.state.direct).is_some();
        let (ahb, release) = if has_live_direct {
            (frame.state.borrow_ahb(), None)
        } else {
            (frame.state.take_ahb(), frame.state.take_release())
        };
        self.pending_batch.push(PendingFrame {
            state: frame.state.clone(),
            textures: textures.clone(),
            lease: lease.clone(),
            path: SurfaceImportPath::Blit,
            in_flight: InFlightFrame {
                blit: Some(blit_flight),
                src_lease,
                target: Some(textures[0].clone()),
                lease: lease.clone(),
                ahb,
                release,
            },
        });
        if !batch {
            self.flush_batch(queue);
        }
        Ok(fence::ImportStep::Ready(ImportedAhb {
            textures,
            lease,
            ycbcr: None,
            path: SurfaceImportPath::Blit,
        }))
    }
}
