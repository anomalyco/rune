//! Queue operations: buffer/texture writes, command-buffer submission, and drawable presentation.

use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(debug_assertions)]
use rune_objc::NSString;
use rune_objc::metal::MTLDrawable;

use crate::lazy_init::{Effect, Event};
use super::encode::{MetalCommandBuffer, TextureCopy, buffer_to_texture, copy_range, is_full_mip, replace_texture, zero_shared_subresource};
use super::resource::{BufferRaw, MetalBuffer};
use super::submit::{FrameEntry, Held, Keep, Pending};
use super::surface::MetalOutput;
use super::upload_ring::RING_MAX_SLICE;
use super::write_check::{BufferSide, Span, check_write, check_write_buffer};
use super::Shared;

pub(crate) struct MetalQueue(pub(super) Arc<Shared>);
super::shader::debug_stub!(MetalQueue);

impl MetalQueue {
    #[allow(unsafe_code)]
    pub(super) fn write_buffer_direct(&self, metal: &MetalBuffer, offset: crate::types::BufferAddress, data: &[u8]) {
        let store = &metal.store;
        if !store.is_valid() || store.is_destroyed() { return }
        if let Err(err) = check_write_buffer(BufferSide { size: store.size(), usage: metal.usage }, offset, data.len() as u64) {
            self.0.report(
                crate::types::ErrorFilter::Validation,
                format!("Queue::write_buffer: invalid write ({err:?}), which wgpu reports as a validation error"),
            );
            return;
        }
        if data.is_empty() { return }
        if store.pinned() {
            if store.write_idle(&self.0, offset, data) { return }
        } else {
            let idle = || self.0.recording.load(Ordering::Acquire) == 0;
            if store.write_ahead(&self.0, offset, data, idle) { return }
        }
        if store.is_destroyed() { return }
        let len = data.len() as u64;
        let (staging, mut lease, src_offset) = if len <= RING_MAX_SLICE {
            let Some(mut lease) = self.0.trim.upload_ring.lease(&self.0, len, crate::types::COPY_BUFFER_ALIGNMENT) else {
                self.0.report(
                    crate::types::ErrorFilter::OutOfMemory,
                    format!("Queue::write_buffer: Metal could not allocate {}-byte staging buffer", data.len()),
                );
                return;
            };
            lease.write(data);
            let src_offset = lease.offset() as usize;
            (lease.buffer_arc(), Some(lease), src_offset)
        } else {
            let Some(staging) = BufferRaw::with_bytes(&self.0, data, Some("rune metal write_buffer")) else {
                self.0.report(
                    crate::types::ErrorFilter::OutOfMemory,
                    format!("Queue::write_buffer: Metal could not allocate {}-byte staging buffer", data.len()),
                );
                return;
            };
            (Arc::new(staging), None, 0)
        };
        if store.is_destroyed() { return }
        let Some(target) = store.gpu_write() else { return };
        self.0.upload("write_buffer", |blit| {
            // SAFETY: both ranges are in bounds, checked by `check_write_buffer` above and `MetalUploadRing::lease`.
            unsafe { blit.copy_from_buffer_to_buffer(&staging.raw, src_offset, &target.raw, offset as usize, data.len()) }
            if let Some(lease) = lease.as_mut() {
                self.0.trim.upload_ring.mark_encoded(lease.slab_id());
                lease.mark_committed();
            }
        }, [staging.clone() as _, target.clone() as _], None);
    }

    pub(super) fn write_texture_direct(
        &self,
        texture: Arc<super::resource::TextureRaw>,
        aspect: crate::types::TextureAspect,
        mip_level: u32,
        origin: crate::types::Origin3d,
        data: &[u8],
        layout: crate::types::TexelCopyBufferLayout,
        size: crate::types::Extent3d,
    ) {
        if !texture.is_valid() { return }
        let p = super::write_check::Place {
            target: super::write_check::Target::of(&texture),
            usage: texture.usage,
            mip: mip_level,
            origin,
            aspect,
        };
        let span = match check_write(p, size, layout, data.len()) {
            Ok(Some(span)) => span,
            Ok(None) => return,
            Err(err) => {
                self.0.report(
                    crate::types::ErrorFilter::Validation,
                    format!("Queue::write_texture: invalid write ({err:?}), which wgpu reports as a validation error"),
                );
                return;
            }
        };
        if aspect == crate::types::TextureAspect::All && texture.wait_idle(&self.0) {
            if let Some(lazy) = &texture.lazy_init && lazy.has_uninit() {
                let range = copy_range(&texture, mip_level, origin, size);
                let event = if is_full_mip(&texture, mip_level, origin, size) {
                    Event::WriteFull(range)
                } else {
                    Event::WritePartial(range)
                };
                lazy.step_with(event, |effects| {
                    for effect in effects {
                        if let Effect::ClearSubresource(sub) = effect {
                            zero_shared_subresource(&self.0, &texture, sub);
                        }
                    }
                    replace_texture(&texture, mip_level, origin, data, span, size);
                });
            } else {
                replace_texture(&texture, mip_level, origin, data, span, size);
            }
            return;
        }
        let data = &data[span.bytes()];
        let mut span = span.rebased();
        let packed_buf;
        let data = if texture.format.is_compressed() {
            let block = texture.format.block_copy_size(None).unwrap_or(1) as usize;
            let (bw, bh) = texture.format.block_dimensions();
            if size.height.div_ceil(bh) == 1 && size.depth_or_array_layers == 1 {
                let row_bytes = size.width.div_ceil(bw) as usize * block;
                span = Span::packed(data.len(), row_bytes, row_bytes);
                data
            } else if let Some((packed, row_bytes, image_bytes)) =
                crate::features::pack_block_rows(data, texture.format, size, span.row(), span.image())
            {
                span = Span::packed(packed.len(), row_bytes, image_bytes);
                packed_buf = packed;
                packed_buf.as_slice()
            } else {
                data
            }
        } else {
            data
        };
        if data.is_empty() { return }
        let len = data.len() as u64;
        let (staging, mut lease) = if len <= RING_MAX_SLICE {
            let align = u64::from(p.target.block_copy_size(aspect).unwrap_or(16)).max(16);
            let Some(mut lease) = self.0.trim.upload_ring.lease(&self.0, len, align) else {
                self.0.report(
                    crate::types::ErrorFilter::OutOfMemory,
                    format!("Queue::write_texture: Metal could not allocate {}-byte staging buffer", data.len()),
                );
                return;
            };
            let Some(rebased) = span.rebased_to(lease.offset() as usize) else { return };
            span = rebased;
            lease.write(data);
            (lease.buffer_arc(), Some(lease))
        } else {
            let Some(staging) = BufferRaw::with_bytes(&self.0, data, Some("rune metal write_texture")) else {
                self.0.report(
                    crate::types::ErrorFilter::OutOfMemory,
                    format!("Queue::write_texture: Metal could not allocate {}-byte staging buffer", data.len()),
                );
                return;
            };
            (Arc::new(staging), None)
        };
        if let Some(lazy) = &texture.lazy_init && lazy.has_uninit() {
            let range = copy_range(&texture, mip_level, origin, size);
            if is_full_mip(&texture, mip_level, origin, size) {
                let effects = lazy.step(Event::WriteFull(range));
                debug_assert!(effects.is_empty());
            } else {
                let needed = lazy.uninit_in(range);
                if !needed.is_empty() {
                    self.0.lazy_clear_subresources(&texture, &needed);
                }
            }
        }
        let uses = texture.uses.clone();
        self.0.upload(
            "write_texture",
            |blit| {
                buffer_to_texture(blit, &staging.raw, span, TextureCopy { texture: &texture, aspect, mip: mip_level, origin }, size);
                if let Some(lease) = lease.as_mut() {
                    self.0.trim.upload_ring.mark_encoded(lease.slab_id());
                    lease.mark_committed();
                }
            },
            [staging.clone() as _, texture.clone() as _],
            uses.as_ref(),
        );
    }

    pub(super) fn present_direct(&self, output: &MetalOutput) {
        let _ = self.present_direct_inner(output, false);
    }

    /// Presents `output`, optionally waiting until the committed command buffer is scheduled
    /// (`-[MTLCommandBuffer waitUntilScheduled]`) before returning so an off-main-thread lease
    /// hands back to the main thread in strict submission order. Returns `true` when the drawable
    /// was queued/presented (not suppressed by `present_gate`).
    pub(super) fn present_direct_inner(&self, output: &MetalOutput, wait_scheduled: bool) -> bool {
        let Some(drawable) = &output.drawable else { return false };
        let mtl_drawable: &MTLDrawable = drawable;
        let is_current = || {
            output
                .present_gate
                .as_ref()
                .is_none_or(|(gate, acquired)| gate.is_current(*acquired))
        };
        let (wait_cb, schedule_cb, queued) = {
            let mut st = self.0.lock();
            let Held { cb, value, keep, has_external_wait } = match st.held.take() {
                Some(held) => held,
                None if !is_current() => return false,
                None => {
                    let Some(cb) = self.0.command_buffer() else {
                        let lost = self.0.record_lost(&mut st, crate::types::DeviceLostReason::Unknown, "Metal could not create a command buffer".to_owned());
                        drop(st);
                        if lost { self.0.dispatch(); }
                        return false;
                    };
                    #[cfg(debug_assertions)]
                    cb.set_label(Some(&NSString::from_str("rune metal present")));
                    st.last += 1;
                    Held { cb, value: st.last, keep: Keep::default(), has_external_wait: false }
                }
            };
            let (wait_cb, schedule_cb, queued) = if !output.transaction {
                #[allow(unsafe_code)]
                let present_async = || {
                    output.post_evict.attach_before_present(mtl_drawable);
                    // SAFETY: `cb` is not yet committed and `mtl_drawable` is an unpresented drawable.
                    unsafe { cb.present_drawable(mtl_drawable) };
                };
                let queued = match &output.present_gate {
                    Some((gate, acquired)) => {
                        gate.run_if_current(*acquired, present_async).is_some()
                    }
                    None => {
                        present_async();
                        true
                    }
                };
                let sched = (wait_scheduled && queued).then(|| cb.clone());
                (None, sched, queued)
            } else {
                (is_current().then(|| cb.clone()), None, false)
            };
            // Always commit and signal the shared-event fence even when presentation was skipped
            // so completion waiters never deadlock and `drawable` stays alive until the GPU ends.
            self.0.commit_pending(&mut st, Pending { value, cb, keep, drawable: Some(drawable.clone()), has_external_wait });
            st.frames.push_back(FrameEntry {
                surface_id: output.surface_id,
                value,
                transaction: wait_cb.is_some(),
            });
            (wait_cb, schedule_cb, queued)
        };
        if let Some(cb) = schedule_cb {
            #[allow(unsafe_code)]
            // SAFETY: `cb` was just committed via `commit_pending` above.
            unsafe {
                cb.wait_until_scheduled();
            }
        }
        if let Some(cb) = wait_cb {
            #[allow(unsafe_code)]
            // SAFETY: `cb` was just committed via `commit_pending` above.
            unsafe {
                cb.wait_until_scheduled();
            }
            // Re-check under the gate lock after `wait_until_scheduled()` so a hide during the
            // wait or a full hide–restore cycle cannot present a stale drawable.
            let present_sync = || {
                output.post_evict.attach_before_present(mtl_drawable);
                mtl_drawable.present();
            };
            return match &output.present_gate {
                Some((gate, acquired)) => gate.run_if_current(*acquired, present_sync).is_some(),
                None => {
                    present_sync();
                    true
                }
            };
        }
        queued
    }

    /// Commits `cb` and any queued clears/uploads without retiring or dispatching pending
    /// callbacks, so a multi-command-buffer batch commits completely before any callback runs.
    pub(crate) fn submit_direct_no_drain(
        &self,
        cb: MetalCommandBuffer,
    ) -> crate::types::SubmissionIndex {
        let mut st = self.0.lock();
        self.0.flush_held(&mut st);
        self.0.commit_clears(&mut st);
        self.0.commit_uploads(&mut st);
        if let Some(mut recorded) = cb.take() {
            self.0.flush_held(&mut st);
            let drawable = recorded.drawable;
            let has_external_wait = recorded.has_external_wait;
            if recorded.has_pending_cpu_zeroes() {
                self.0.prepare_pending_cpu_zeroes(&mut st, recorded.drain_pending_cpu_zeroes());
            }
            recorded.commit_pending_inits();
            recorded.commit_pending_discards();
            let pace_chunks = !recorded.prior_cbs.is_empty()
                && !has_external_wait
                && !recorded.prior_cbs.iter().any(|(_, prior_wait)| *prior_wait);
            for (prior_cb, prior_wait) in recorded.prior_cbs.drain(..) {
                if pace_chunks {
                    self.0.pace_chunk_commits(&st);
                }
                st.last += 1;
                let value = st.last;
                self.0.commit_pending(
                    &mut st,
                    Pending {
                        value,
                        cb: prior_cb,
                        keep: Keep::default(),
                        drawable: None,
                        has_external_wait: prior_wait,
                    },
                );
            }
            let (raw_cb, mut keep) = recorded.close();
            st.last += 1;
            let value = st.last;
            keep.stamp_submit_with_pool(value, Some(&self.0.pool));
            if pace_chunks {
                self.0.pace_chunk_commits(&st);
            }
            if drawable {
                st.held = Some(Held { cb: raw_cb, value, keep, has_external_wait });
                self.0.trim.record_submit(value);
            } else {
                self.0.commit_pending(&mut st, Pending { value, cb: raw_cb, keep, drawable: None, has_external_wait });
            }
        }
        crate::types::SubmissionIndex::new(st.last)
    }

    /// Retires completed command buffers, dispatches pending callbacks, and trims idle spares.
    pub(crate) fn drain_callbacks(&self) {
        self.0.retire();
        self.0.trim_spares_guarded(false, false);
    }

    pub(super) fn submit_direct(&self, cb: MetalCommandBuffer) -> u64 {
        let last = self.submit_direct_no_drain(cb);
        self.drain_callbacks();
        last.index
    }
}
