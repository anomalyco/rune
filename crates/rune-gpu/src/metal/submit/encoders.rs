//! Metal command-buffer and encoder factories, blit encoder telemetry, pre-submit clears/uploads,
//! and standalone/acceleration-structure commits.

use std::any::Any;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, MutexGuard, OnceLock};

use objc2::rc::autoreleasepool;
use objc2::runtime::ProtocolObject;
#[cfg(debug_assertions)]
use objc2_foundation::NSString;
use objc2_metal::{
    MTLAccelerationStructureCommandEncoder, MTLBlitCommandEncoder, MTLBlitPassDescriptor,
    MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLComputeCommandEncoder,
    MTLComputePassDescriptor, MTLEvent, MTLRenderCommandEncoder, MTLRenderPassDescriptor,
};
use wgpu::custom::BlasCompactCallback;

use crate::lazy_init::{Effect, Event, Subresource, SubresourceRange};

use super::super::encode::{clear_subresource, zero_shared_subresource};
use super::super::ray_query::BlasRaw;
use super::super::resource::TextureRaw;
use super::super::{Obj, Shared};
use super::{Callback, Clears, Held, Keep, Pending, State, Uploads, completed};

/// Total `MTLBlitCommandEncoder` instances created across Metal devices in this process.
static BLIT_ENCODERS_CREATED: AtomicU64 = AtomicU64::new(0);

/// Returns the process-wide count of `MTLBlitCommandEncoder` instances created on Rune's native
/// Metal backend.
pub(in super::super) fn blit_encoders_created() -> u64 {
    BLIT_ENCODERS_CREATED.load(Ordering::Relaxed)
}

fn gpu_log_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| rune_core::env::var_os("RUNE_GPU_LOG").is_some_and(|v| v != "0"))
}

/// Checks a one-shot test fault bit (under `#[cfg(test)]`) and runs a Metal factory expression
/// inside its own autorelease pool so transient Obj-C objects free promptly.
macro_rules! try_create {
    ($self:expr, $fault:ident, $expr:expr) => {{
        #[cfg(test)]
        if $self.take_fault(super::super::device::fault::$fault) {
            return None;
        }
        autoreleasepool(|_| $expr)
    }};
}

impl Shared {
    /// Records an `MTLBlitCommandEncoder` creation. When multiple operations share one open blit
    /// encoder (`Rec::blit` or `Shared::upload`), `reason` names the first caller that opened it.
    fn note_blit_encoder(&self, reason: &'static str) {
        let total = BLIT_ENCODERS_CREATED.fetch_add(1, Ordering::Relaxed) + 1;
        let device = self.blit_encoders.fetch_add(1, Ordering::Relaxed) + 1;
        if gpu_log_enabled() {
            eprintln!("rune: metal blit encoder #{total} ({reason}, device #{device})");
        }
    }

    pub(in super::super) fn blit_encoders(&self) -> u64 {
        self.blit_encoders.load(Ordering::Relaxed)
    }

    /// A command buffer that doesn't retain what it uses, or `None` when Metal refuses to create
    /// one. Made in a pool of its own, so the buffer is freed when its last owner here drops it
    /// rather than when the thread's pool drains.
    pub(in super::super) fn command_buffer(&self) -> Option<Obj<dyn MTLCommandBuffer>> {
        try_create!(
            self,
            COMMAND_BUFFER,
            self.queue.commandBufferWithUnretainedReferences()
        )
    }

    fn make_blit_encoder(
        &self,
        reason: &'static str,
        create: impl FnOnce() -> Option<Obj<dyn MTLBlitCommandEncoder>>,
    ) -> Option<Obj<dyn MTLBlitCommandEncoder>> {
        let blit = try_create!(self, BLIT_ENCODER, create())?;
        self.note_blit_encoder(reason);
        Some(blit)
    }

    pub(in super::super) fn blit_encoder(
        &self,
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        reason: &'static str,
    ) -> Option<Obj<dyn MTLBlitCommandEncoder>> {
        self.make_blit_encoder(reason, || cb.blitCommandEncoder())
    }

    pub(in super::super) fn blit_encoder_with_descriptor(
        &self,
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        d: &MTLBlitPassDescriptor,
        reason: &'static str,
    ) -> Option<Obj<dyn MTLBlitCommandEncoder>> {
        self.make_blit_encoder(reason, || cb.blitCommandEncoderWithDescriptor(d))
    }

    pub(in super::super) fn clear_encoder(
        &self,
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        d: &MTLRenderPassDescriptor,
    ) -> Option<Obj<dyn MTLRenderCommandEncoder>> {
        try_create!(
            self,
            CLEAR_ENCODER,
            cb.renderCommandEncoderWithDescriptor(d)
        )
    }

    pub(in super::super) fn render_encoder(
        &self,
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        d: &MTLRenderPassDescriptor,
    ) -> Option<Obj<dyn MTLRenderCommandEncoder>> {
        try_create!(
            self,
            RENDER_ENCODER,
            cb.renderCommandEncoderWithDescriptor(d)
        )
    }

    pub(in super::super) fn compute_encoder(
        &self,
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        d: &MTLComputePassDescriptor,
    ) -> Option<Obj<dyn MTLComputeCommandEncoder>> {
        try_create!(
            self,
            COMPUTE_ENCODER,
            cb.computeCommandEncoderWithDescriptor(d)
        )
    }

    pub(in super::super) fn accel_encoder(
        &self,
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
    ) -> Option<Obj<dyn MTLAccelerationStructureCommandEncoder>> {
        try_create!(
            self,
            ACCEL_ENCODER,
            cb.accelerationStructureCommandEncoder()
        )
    }

    /// Signals `value` on the shared event, commits `cb`, and tracks `cb` with its unretained
    /// resources until Metal marks `cb` completed.
    pub(in super::super) fn commit_pending(&self, st: &mut State, pending: Pending) {
        pending.cb.encodeSignalEvent_value(
            ProtocolObject::<dyn MTLEvent>::from_ref(&*self.event),
            pending.value,
        );
        pending.cb.commit();
        st.retire.push_back(pending);
    }

    /// Assigns the next signal value and commits a standalone command buffer with no drawable or
    /// external event wait.
    fn commit_standalone(&self, st: &mut State, cb: Obj<dyn MTLCommandBuffer>, keep: Keep) {
        st.last += 1;
        let value = st.last;
        self.commit_pending(
            st,
            Pending {
                value,
                cb,
                keep,
                drawable: None,
                has_external_wait: false,
            },
        );
    }

    pub(in super::super) fn flush_held(&self, st: &mut State) {
        if let Some(Held {
            cb,
            value,
            keep,
            has_external_wait,
            retire_armed: _,
        }) = st.held.take()
        {
            self.commit_pending(
                st,
                Pending {
                    value,
                    cb,
                    keep,
                    drawable: None,
                    has_external_wait,
                },
            );
        }
    }

    /// Commits a held buffer whose drawable was dropped or never presented.
    pub(in super::super) fn flush(&self) {
        let mut st = self.lock();
        self.flush_held(&mut st);
    }

    pub(in super::super) fn commit_clears(&self, st: &mut State) {
        let Some(Clears { cb, keep }) = st.clears.take() else {
            return;
        };
        self.commit_standalone(st, cb, keep);
    }

    pub(in super::super) fn commit_uploads(&self, st: &mut State) {
        let Some(Uploads { blit, cb, keep }) = st.uploads.take() else {
            return;
        };
        blit.endEncoding();
        self.commit_standalone(st, cb, keep);
    }

    /// Commits any held frame buffer, queued lazy clears, and staged uploads in submission order.
    pub(super) fn flush_pre_submit(&self, st: &mut State) {
        self.flush_held(st);
        self.commit_clears(st);
        self.commit_uploads(st);
    }

    /// Zeroes still-uninitialized shared-texture subresources queued by a command buffer right
    /// before `Queue::submit` commits it.
    ///
    /// Running this check in submission order (after earlier buffers publish `pending_inits`)
    /// preserves writes recorded in an earlier encoder that had not yet been submitted when the
    /// reader was encoded, while still zeroing on the CPU when no earlier write initialized the
    /// subresource. Waits for any earlier committed buffer in `st.retire` referencing `tex`
    /// before calling `replaceRegion` so GPU writes (e.g. `StoreOp::Discard`) and CPU zeroing
    /// never race.
    pub(in super::super) fn prepare_pending_cpu_zeroes<'a>(
        &'a self,
        mut st: MutexGuard<'a, State>,
        zeroes: impl IntoIterator<Item = (Arc<TextureRaw>, SubresourceRange)>,
    ) -> MutexGuard<'a, State> {
        for (tex, range) in zeroes {
            if !tex.is_valid() {
                continue;
            }
            let Some(lazy) = &tex.lazy_init else {
                continue;
            };
            if !lazy.has_uninit() {
                continue;
            }
            let mut needed = lazy.uninit_in(range);
            if needed.is_empty() {
                continue;
            }
            let mut cleared_on_gpu = false;
            loop {
                let in_flight_target = tex.uses.as_ref().and_then(|uses| {
                    st.retire
                        .iter()
                        .rev()
                        .find(|p| p.keep.uses_texture(uses) && !completed(&p.cb))
                        .map(|p| p.value)
                });
                let Some(target) = in_flight_target else {
                    break;
                };
                let blocked_on_external = st
                    .retire
                    .iter()
                    .any(|p| p.value <= target && p.has_external_wait && !completed(&p.cb));
                if blocked_on_external
                    && tex.usage.contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
                {
                    let mut to_clear = Vec::new();
                    for sub in &needed {
                        for effect in
                            lazy.step(Event::Read(SubresourceRange::single(sub.mip, sub.layer)))
                        {
                            if let Effect::ClearSubresource(s) = effect {
                                to_clear.push(s);
                            }
                        }
                    }
                    if !to_clear.is_empty() {
                        let Some(cb) = self.command_buffer() else {
                            self.record_lost(
                                &mut st,
                                wgpu::DeviceLostReason::Unknown,
                                "Metal could not create a command buffer".to_owned(),
                            );
                            cleared_on_gpu = true;
                            break;
                        };
                        let mut ok = true;
                        for sub in to_clear {
                            if !clear_subresource(self, &cb, &tex, sub.mip, sub.layer) {
                                ok = false;
                                break;
                            }
                        }
                        if ok {
                            let mut keep = st.take_keep(2);
                            if let Some(uses) = &tex.uses {
                                keep.use_texture(uses);
                            }
                            keep.push(tex.clone());
                            self.commit_standalone(&mut st, cb, keep);
                        } else {
                            drop(cb);
                            self.record_lost(
                                &mut st,
                                wgpu::DeviceLostReason::Unknown,
                                "Metal could not create a clear render encoder".to_owned(),
                            );
                        }
                    }
                    cleared_on_gpu = true;
                    break;
                }
                if blocked_on_external {
                    break;
                }
                let cbs: Vec<Obj<dyn MTLCommandBuffer>> = st
                    .retire
                    .iter()
                    .filter(|p| p.value <= target && !completed(&p.cb))
                    .map(|p| p.cb.clone())
                    .collect();
                if cbs.is_empty() {
                    break;
                }
                // Release `Shared::state` while waiting on the GPU; `Queue::submit` holds
                // `Shared::submit` so submission order stays serialized, and the loop re-checks
                // in case a standalone commit touched `tex` meanwhile.
                drop(st);
                for cb in cbs {
                    cb.waitUntilCompleted();
                }
                st = self.lock();
                self.flush_held(&mut st);
                needed = lazy.uninit_in(range);
                if needed.is_empty() {
                    cleared_on_gpu = true;
                    break;
                }
            }
            if cleared_on_gpu {
                continue;
            }
            for sub in needed {
                lazy.step_with(Event::Read(SubresourceRange::single(sub.mip, sub.layer)), |effects| {
                    for effect in effects {
                        if let Effect::ClearSubresource(s) = effect {
                            zero_shared_subresource(self, &tex, s);
                        }
                    }
                });
            }
        }
        st
    }

    /// Zeroes uninitialized `subresources` of `texture` and marks them initialized.
    ///
    /// For CPU-zeroed `MTLStorageMode::Shared` textures, `zero_shared_subresource` runs while
    /// holding `texture.lazy_init`'s leaf lock before publishing the initialized state so
    /// concurrent readers cannot observe unzeroed memory.
    pub(in super::super) fn lazy_clear_subresources(
        &self,
        texture: &Arc<TextureRaw>,
        subresources: &[Subresource],
    ) {
        if subresources.is_empty() {
            return;
        }
        let Some(lazy) = &texture.lazy_init else {
            return;
        };
        if !lazy.has_uninit() {
            return;
        }
        if texture.is_valid()
            && texture.is_shared()
            && (texture.wait_idle(self)
                || !texture.usage.contains(wgpu::TextureUsages::RENDER_ATTACHMENT))
        {
            for &sub in subresources {
                lazy.step_with(Event::Read(SubresourceRange::single(sub.mip, sub.layer)), |effects| {
                    for effect in effects {
                        if let Effect::ClearSubresource(s) = effect {
                            zero_shared_subresource(self, texture, s);
                        }
                    }
                });
            }
            return;
        }
        let mut to_clear = Vec::new();
        for &sub in subresources {
            for effect in lazy.step(Event::Read(SubresourceRange::single(sub.mip, sub.layer))) {
                if let Effect::ClearSubresource(s) = effect {
                    to_clear.push(s);
                }
            }
        }
        self.clear_subresources(texture, to_clear);
    }

    /// Zeroes `subresources` before subsequent GPU work: `MTLStorageMode::Shared` textures zero
    /// directly on the CPU per subresource (falling back to a clear-only render pass only when an
    /// active encoder or upload holds a Shared render target), and Private textures encode
    /// clear-only render passes into the pre-submit clears command buffer, never opening a blit.
    pub(in super::super) fn clear_subresources(
        &self,
        texture: &Arc<TextureRaw>,
        subresources: impl IntoIterator<Item = Subresource>,
    ) {
        if !texture.is_valid() {
            return;
        }
        let mut iter = subresources.into_iter().peekable();
        if iter.peek().is_none() {
            return;
        }
        if texture.is_shared()
            && (texture.wait_idle(self)
                || !texture.usage.contains(wgpu::TextureUsages::RENDER_ATTACHMENT))
        {
            for sub in iter {
                zero_shared_subresource(self, texture, sub);
            }
            return;
        }
        let mut st = self.lock();
        if st.clears.is_none() {
            let Some(cb) = self.command_buffer() else {
                self.fail_locked(st, "Metal could not create a command buffer");
                return;
            };
            #[cfg(debug_assertions)]
            cb.setLabel(Some(&NSString::from_str("rune metal lazy clears")));
            let keep = st.take_keep(8);
            st.clears = Some(Clears { cb, keep });
        }
        let mut failed = false;
        if let Some(clears) = st.clears.as_mut() {
            for sub in iter {
                if !clear_subresource(self, &clears.cb, texture, sub.mip, sub.layer) {
                    failed = true;
                    break;
                }
            }
            if !failed {
                clears.keep.push(texture.clone());
            }
        }
        if failed {
            if let Some(Clears { cb, mut keep }) = st.clears.take() {
                drop(cb);
                keep.clear();
            }
            self.fail_locked(st, "Metal could not create a clear render encoder");
        }
    }

    /// Encodes a staged write into the blit buffer the next submit commits first.
    pub(in super::super) fn upload(
        &self,
        reason: &'static str,
        encode: impl FnOnce(&ProtocolObject<dyn MTLBlitCommandEncoder>),
        keep: impl IntoIterator<Item = Arc<dyn Any + Send + Sync>>,
        texture_use: Option<&Arc<AtomicUsize>>,
    ) {
        let mut st = self.lock();
        if st.uploads.is_none() {
            let Some(cb) = self.command_buffer() else {
                self.fail_locked(st, "Metal could not create a command buffer");
                return;
            };
            let Some(blit) = self.blit_encoder(&cb, reason) else {
                drop(cb);
                self.fail_locked(st, "Metal could not create a blit encoder");
                return;
            };
            #[cfg(debug_assertions)]
            {
                cb.setLabel(Some(&NSString::from_str("rune metal uploads")));
                blit.setLabel(Some(&NSString::from_str("rune metal uploads blit")));
            }
            let keep = st.take_keep(8);
            st.uploads = Some(Uploads { blit, cb, keep });
        }
        if let Some(uploads) = st.uploads.as_mut() {
            encode(&uploads.blit);
            uploads.keep.extend(keep);
            if let Some(uses) = texture_use {
                uploads.keep.use_texture(uses);
            }
        }
    }

    /// Queues a BLAS compaction-size readback callback once submitted GPU work finishes.
    pub(in super::super) fn after_blas_compact(
        &self,
        blas: Arc<BlasRaw>,
        generation: u64,
        callback: BlasCompactCallback,
    ) {
        self.after(Callback::BlasCompact(blas, generation, callback));
    }

    /// Commits a standalone acceleration-structure command buffer (for `Queue::compact_blas`),
    /// strictly ordered after prior clears, uploads, and held work.
    pub(in super::super) fn submit_accel_command(
        &self,
        encode: impl FnOnce(&ProtocolObject<dyn MTLAccelerationStructureCommandEncoder>),
        keep: impl IntoIterator<Item = Arc<dyn Any + Send + Sync>>,
    ) -> bool {
        let mut st = self.lock();
        self.flush_pre_submit(&mut st);
        let Some(cb) = self.command_buffer() else {
            self.fail_locked(st, "Metal could not create a command buffer");
            return false;
        };
        let Some(as_enc) = self.accel_encoder(&cb) else {
            self.fail_locked(
                st,
                "Metal could not create an acceleration structure command encoder",
            );
            return false;
        };
        #[cfg(debug_assertions)]
        cb.setLabel(Some(&NSString::from_str("rune metal compact blas")));
        encode(&as_enc);
        as_enc.endEncoding();
        let mut k = st.take_keep(4);
        k.extend(keep);
        self.commit_standalone(&mut st, cb, k);
        true
    }

    /// Stamps and commits a buffer recorded outside an encoder, as a submit would.
    pub(in super::super) fn commit(&self, cb: Obj<dyn MTLCommandBuffer>) {
        {
            let mut st = self.lock();
            self.flush_pre_submit(&mut st);
            self.commit_standalone(&mut st, cb, Keep::default());
        }
        self.retire();
    }
}
