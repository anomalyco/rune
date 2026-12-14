//! Queue operations: buffer/texture writes, command-buffer submission, and drawable presentation.

use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(debug_assertions)]
use objc2_foundation::NSString;
use objc2_metal::{MTLBlitCommandEncoder, MTLCommandBuffer, MTLDrawable};
use objc2::runtime::ProtocolObject;
use wgpu::custom::*;

use crate::lazy_init::{Effect, Event};
use super::encode::{MetalCommandBuffer, TextureCopy, buffer_to_texture, copy_range, is_full_mip, place, replace_texture, zero_shared_subresource};
use super::resource::{BufferRaw, MetalBuffer, MetalTexture};
use super::submit::{Callback, FrameEntry, Held, Keep, Pending};
use super::surface::MetalOutput;
use super::write_check::{BufferSide, Span, check_write, check_write_buffer};
use super::Shared;

pub(crate) struct MetalQueue(pub(super) Arc<Shared>);
super::shader::debug_stub!(MetalQueue);

impl QueueInterface for MetalQueue {
    #[allow(unsafe_code)]
    fn write_buffer(&self, buffer: &DispatchBuffer, offset: wgpu::BufferAddress, data: &[u8]) {
        let metal = buffer.as_custom::<MetalBuffer>().expect("a Metal buffer");
        let store = &metal.store;
        if !store.is_valid() { return }
        if let Err(err) = check_write_buffer(BufferSide { size: store.size(), usage: metal.usage }, offset, data.len() as u64) {
            self.0.report(
                wgpu::ErrorFilter::Validation,
                format!("Queue::write_buffer: invalid write ({err:?}), which wgpu reports as a validation error"),
            );
            return;
        }
        if data.is_empty() { return }
        // Written now if nothing recorded uses the storage (even for a pinned buffer), or into a
        // spare if only submitted work does: an encoder recorded earlier and submitted later must
        // read these bytes too. Staged, it pins the storage, since a later swap would copy the
        // rest without this write. An encoder counts in `recording` before it reads any storage,
        // which it does under the store's lock, the one `may_swap` is asked under.
        if store.pinned() {
            if store.write_idle(&self.0, offset, data) { return }
        } else {
            let idle = || self.0.recording.load(Ordering::Acquire) == 0;
            if store.write_ahead(&self.0, offset, data, idle) { return }
        }
        let Some(staging) = BufferRaw::with_bytes(&self.0, data, Some("rune metal write_buffer")) else {
            self.0.report(
                wgpu::ErrorFilter::OutOfMemory,
                format!("Queue::write_buffer: Metal could not allocate {}-byte staging buffer", data.len()),
            );
            return;
        };
        let Some(target) = store.gpu_write() else { return };
        let staging = Arc::new(staging);
        self.0.upload("write_buffer", |blit| {
            // SAFETY: both ranges are in bounds, checked by `check_write_buffer` above.
            unsafe { blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(&staging.raw, 0, &target.raw, offset as usize, data.len()) }
        }, [staging.clone() as _, target.clone() as _], None);
    }
    fn create_staging_buffer(&self, _: wgpu::BufferSize) -> Option<DispatchQueueWriteBuffer> { None }
    fn validate_write_buffer(&self, _: &DispatchBuffer, _: wgpu::BufferAddress, _: wgpu::BufferSize) -> Option<()> { Some(()) }
    fn write_staging_buffer(&self, _: &DispatchBuffer, _: wgpu::BufferAddress, _: &DispatchQueueWriteBuffer) {
        super::unsupported!("Queue::write_buffer_with")
    }
    fn write_texture(&self, dst: wgpu::TexelCopyTextureInfo<'_>, data: &[u8], layout: wgpu::TexelCopyBufferLayout, size: wgpu::Extent3d) {
        let texture = dst.texture.as_custom::<MetalTexture>().expect("a Metal texture").raw.clone();
        if !texture.is_valid() { return }
        let span = match check_write(place(&dst, &texture), size, layout, data.len()) {
            Ok(Some(span)) => span,
            Ok(None) => return,
            Err(err) => {
                self.0.report(
                    wgpu::ErrorFilter::Validation,
                    format!("Queue::write_texture: invalid write ({err:?}), which wgpu reports as a validation error"),
                );
                return;
            }
        };
        // `texture.wait_idle` already tracks every open encoder, finished command buffer,
        // queued upload, and in-flight GPU submission referencing `texture`, so an off-UI-thread
        // write to a brand-new Shared texture (`uses == 0`) lands directly via `replaceRegion`
        // even while another thread records an unrelated frame encoder (#6107).
        if dst.aspect == wgpu::TextureAspect::All
            && texture.wait_idle(&self.0)
        {
            if let Some(lazy) = &texture.lazy_init && lazy.has_uninit() {
                let range = copy_range(&texture, dst.mip_level, dst.origin, size);
                let event = if is_full_mip(&texture, dst.mip_level, dst.origin, size) {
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
                    replace_texture(&texture, dst.mip_level, dst.origin, data, span, size);
                });
            } else {
                replace_texture(&texture, dst.mip_level, dst.origin, data, span, size);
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
        let Some(staging) = BufferRaw::with_bytes(&self.0, data, Some("rune metal write_texture")) else {
            self.0.report(
                wgpu::ErrorFilter::OutOfMemory,
                format!("Queue::write_texture: Metal could not allocate {}-byte staging buffer", data.len()),
            );
            return;
        };
        if let Some(lazy) = &texture.lazy_init && lazy.has_uninit() {
            let range = copy_range(&texture, dst.mip_level, dst.origin, size);
            if is_full_mip(&texture, dst.mip_level, dst.origin, size) {
                let effects = lazy.step(Event::WriteFull(range));
                debug_assert!(effects.is_empty());
            } else {
                let needed = lazy.uninit_in(range);
                if !needed.is_empty() {
                    self.0.lazy_clear_subresources(&texture, &needed);
                }
            }
        }
        let staging = Arc::new(staging);
        let uses = texture.uses.clone();
        self.0.upload(
            "write_texture",
            |blit| buffer_to_texture(blit, &staging.raw, span, TextureCopy { texture: &texture, aspect: dst.aspect, mip: dst.mip_level, origin: dst.origin }, size),
            [staging.clone() as _, texture.clone() as _],
            uses.as_ref(),
        );
    }
    fn submit(&self, command_buffers: &mut dyn Iterator<Item = DispatchCommandBuffer>) -> u64 {
        let (last, needs_retire) = {
            let mut st = self.0.lock();
            self.0.flush_held(&mut st);
            self.0.commit_clears(&mut st);
            self.0.commit_uploads(&mut st);
            for buffer in command_buffers {
                let Some(mut recorded) = buffer.as_custom::<MetalCommandBuffer>().and_then(MetalCommandBuffer::take) else { continue };
                self.0.flush_held(&mut st);
                let drawable = recorded.drawable;
                let has_external_wait = recorded.has_external_wait;
                if recorded.has_pending_cpu_zeroes() {
                    self.0.prepare_pending_cpu_zeroes(&mut st, recorded.drain_pending_cpu_zeroes());
                }
                recorded.commit_pending_inits();
                recorded.commit_pending_discards();
                let (cb, mut keep) = recorded.close();
                st.last += 1;
                let value = st.last;
                keep.stamp_submit_with_pool(value, Some(&self.0.pool));
                if drawable {
                    // Reserve this frame's FIFO slot in `MTLCommandQueue` now so Metal begins
                    // queue placement ahead of `Queue::present` (both async `presentDrawable:`
                    // and transactional `commit` + `waitUntilScheduled`).
                    cb.enqueue();
                    st.held = Some(Held { cb, value, keep, has_external_wait });
                } else {
                    self.0.commit_pending(&mut st, Pending { value, cb, keep, drawable: None, has_external_wait });
                }
            }
            (st.last, !st.retire.is_empty() || !st.callbacks.is_empty())
        };
        if needs_retire {
            self.0.retire();
        }
        self.0.trim_spares(false);
        last
    }
    fn get_timestamp_period(&self) -> f32 { self.0.timestamp_period }
    fn on_submitted_work_done(&self, callback: BoxSubmittedWorkDoneCallback) { self.0.after(Callback::Done(callback)) }
    fn compact_blas(&self, blas: &DispatchBlas) -> (Option<u64>, DispatchBlas) {
        #[cfg(feature = "metal-ray-query")]
        {
            super::ray_query::compact_blas(&self.0, blas)
        }
        #[cfg(not(feature = "metal-ray-query"))]
        {
            let _ = blas;
            self.0.report(
                wgpu::ErrorFilter::Validation,
                "Queue::compact_blas: requires Features::EXPERIMENTAL_RAY_QUERY (enable the `metal-ray-query` feature)".into(),
            );
            (None, super::device::invalid_blas(&self.0, "compacted BLAS"))
        }
    }
    fn present(&self, detail: &DispatchSurfaceOutputDetail) {
        let Some(output) = detail.as_custom::<MetalOutput>() else { return };
        let Some(drawable) = &output.drawable else { return };
        let mtl_drawable = ProtocolObject::<dyn MTLDrawable>::from_ref(&**drawable);
        let wait_cb = {
            let mut st = self.0.lock();
            let Held { cb, value, keep, has_external_wait } = match st.held.take() {
                Some(held) => held,
                None => {
                    let Some(cb) = self.0.command_buffer() else {
                        let lost = self.0.record_lost(&mut st, wgpu::DeviceLostReason::Unknown, "Metal could not create a command buffer".to_owned());
                        drop(st);
                        if lost { self.0.dispatch(); }
                        return;
                    };
                    #[cfg(debug_assertions)]
                    cb.setLabel(Some(&NSString::from_str("rune metal present")));
                    st.last += 1;
                    Held { cb, value: st.last, keep: Keep::default(), has_external_wait: false }
                }
            };
            // Commit the frame command buffer as early as possible (before queue bookkeeping)
            // and drop `st` before `waitUntilScheduled()` so transactional `presentsWithTransaction`
            // frames overlap GPU scheduling with any concurrent queue/pacing work while keeping
            // synchronous `mtl_drawable.present()` flicker-free inside the active `CATransaction`.
            let wait_cb = if output.transaction {
                Some(cb.clone())
            } else {
                cb.presentDrawable(mtl_drawable);
                None
            };
            self.0.commit_pending(&mut st, Pending { value, cb, keep, drawable: Some(drawable.clone()), has_external_wait });
            st.frames.push_back(FrameEntry {
                surface_id: output.surface_id,
                value,
                transaction: output.transaction,
            });
            wait_cb
        };
        if let Some(cb) = wait_cb {
            cb.waitUntilScheduled();
            mtl_drawable.present();
        }
    }
}
