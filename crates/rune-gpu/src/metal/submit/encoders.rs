//! Metal command-buffer and encoder factories, blit encoder telemetry, pre-submit clears/uploads,
//! and standalone/acceleration-structure commits.

use std::any::Any;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

#[cfg(debug_assertions)]
use rune_objc::NSString;
use rune_objc::autoreleasepool;
use rune_objc::metal::{
    MTLBlitCommandEncoder, MTLBlitPassDescriptor, MTLCommandBuffer, MTLComputeCommandEncoder,
    MTLComputePassDescriptor, MTLRenderCommandEncoder, MTLRenderPassDescriptor,
};
use crate::lazy_init::{Effect, Event, Subresource, SubresourceRange};

use super::super::encode::{MAX_PASSES_PER_CB, clear_subresource, zero_shared_subresource};
use super::super::resource::TextureRaw;
use super::super::{Obj, Shared};
use super::{Clears, Held, Keep, Pending, State, TextureUses, Uploads, completed};

/// Maximum uncompleted command buffers kept in flight ahead of a multi-buffer encoder chunk or
/// rotated lazy-clear commit, preventing a single large submission from queuing dozens of buffers
/// onto the shared Metal queue at once and tripping watchdog hangs.
pub(in super::super) const MAX_IN_FLIGHT_CHUNK_CBS: usize = 4;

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
        autoreleasepool(|| $expr)
    }};
}

impl Shared {
    /// Records an `MTLBlitCommandEncoder` creation. When multiple operations share one open blit
    /// encoder (`Rec::blit` or `Shared::upload`), `reason` names the first caller that opened it.
    fn note_blit_encoder(&self, reason: &'static str) {
        let total = BLIT_ENCODERS_CREATED.fetch_add(1, Ordering::Relaxed) + 1;
        let device = self.blit_encoders.fetch_add(1, Ordering::Relaxed) + 1;
        if gpu_log_enabled() {
            rune_core::eprintln_lossy!("rune: metal blit encoder #{total} ({reason}, device #{device})");
        }
    }

    pub(in super::super) fn blit_encoders(&self) -> u64 {
        self.blit_encoders.load(Ordering::Relaxed)
    }

    /// A command buffer that doesn't retain what it uses, or `None` when Metal refuses to create
    /// one. Made in a pool of its own, so the buffer is freed when its last owner here drops it
    /// rather than when the thread's pool drains.
    #[allow(unsafe_code)]
    pub(in super::super) fn command_buffer(&self) -> Option<Obj<MTLCommandBuffer>> {
        try_create!(
            self,
            COMMAND_BUFFER,
            // SAFETY: every resource referenced by the command buffer stays alive in `Keep`
            // until Metal marks completion (or the buffer is dropped ahead of `Keep`).
            unsafe { self.queue.command_buffer_with_unretained_references() }
        )
    }

    fn make_blit_encoder(
        &self,
        reason: &'static str,
        create: impl FnOnce() -> Option<Obj<MTLBlitCommandEncoder>>,
    ) -> Option<Obj<MTLBlitCommandEncoder>> {
        let blit = try_create!(self, BLIT_ENCODER, create())?;
        self.note_blit_encoder(reason);
        Some(blit)
    }

    #[allow(unsafe_code)]
    pub(in super::super) unsafe fn blit_encoder(
        &self,
        cb: &MTLCommandBuffer,
        reason: &'static str,
    ) -> Option<Obj<MTLBlitCommandEncoder>> {
        // SAFETY: Caller guarantees `cb` is uncommitted and has no active encoder.
        self.make_blit_encoder(reason, || unsafe { cb.blit_command_encoder() })
    }

    #[allow(unsafe_code)]
    pub(in super::super) unsafe fn blit_encoder_with_descriptor(
        &self,
        cb: &MTLCommandBuffer,
        d: &MTLBlitPassDescriptor,
        reason: &'static str,
    ) -> Option<Obj<MTLBlitCommandEncoder>> {
        // SAFETY: Caller guarantees `cb` is uncommitted with no active encoder and `d` is valid.
        self.make_blit_encoder(reason, || unsafe { cb.blit_command_encoder_with_descriptor(d) })
    }

    #[allow(unsafe_code)]
    pub(in super::super) unsafe fn clear_encoder(
        &self,
        cb: &MTLCommandBuffer,
        d: &MTLRenderPassDescriptor,
    ) -> Option<Obj<MTLRenderCommandEncoder>> {
        try_create!(
            self,
            CLEAR_ENCODER,
            // SAFETY: Caller guarantees `cb` is uncommitted with no active encoder and `d` is valid.
            unsafe { cb.render_command_encoder(d) }
        )
    }

    #[allow(unsafe_code)]
    pub(in super::super) unsafe fn render_encoder(
        &self,
        cb: &MTLCommandBuffer,
        d: &MTLRenderPassDescriptor,
    ) -> Option<Obj<MTLRenderCommandEncoder>> {
        try_create!(
            self,
            RENDER_ENCODER,
            // SAFETY: Caller guarantees `cb` is uncommitted with no active encoder and `d` is valid.
            unsafe { cb.render_command_encoder(d) }
        )
    }

    #[allow(unsafe_code)]
    pub(in super::super) unsafe fn compute_encoder(
        &self,
        cb: &MTLCommandBuffer,
        d: &MTLComputePassDescriptor,
    ) -> Option<Obj<MTLComputeCommandEncoder>> {
        try_create!(
            self,
            COMPUTE_ENCODER,
            // SAFETY: Caller guarantees `cb` is uncommitted with no active encoder and `d` is valid.
            unsafe { cb.compute_command_encoder_with_descriptor(d) }
        )
    }

    /// Waits on the oldest uncompleted command buffer in `st.retire` while at least
    /// `MAX_IN_FLIGHT_CHUNK_CBS` remain uncompleted, without popping `st.retire` or dispatching
    /// callbacks.
    ///
    /// Returns without waiting when any uncompleted entry carries `has_external_wait`, because its
    /// signaler may live on another queue, device, API, or later on this thread. Safe to call while
    /// holding `Shared::state`: command buffers here register no Metal completion handlers that
    /// acquire `Shared::state`, the shared `MTLCommandQueue` runs committed buffers in FIFO order,
    /// and every `MTLEvent` wait goes through `MetalEncoder::wait_for_event` (setting
    /// `has_external_wait`).
    pub(in super::super) fn pace_chunk_commits(&self, st: &State) {
        if st.retire.len() < MAX_IN_FLIGHT_CHUNK_CBS
            || st
                .retire
                .iter()
                .any(|p| p.has_external_wait && !completed(&p.cb))
        {
            return;
        }
        loop {
            let mut in_flight = 0usize;
            let mut oldest: Option<&MTLCommandBuffer> = None;
            for p in &st.retire {
                if !completed(&p.cb) {
                    if oldest.is_none() {
                        oldest = Some(&p.cb);
                    }
                    in_flight += 1;
                    if in_flight >= MAX_IN_FLIGHT_CHUNK_CBS {
                        break;
                    }
                }
            }
            if in_flight < MAX_IN_FLIGHT_CHUNK_CBS {
                break;
            }
            let Some(cb) = oldest else {
                break;
            };
            #[allow(unsafe_code)]
            // SAFETY: Every command buffer in `st.retire` was already committed by `commit_pending`.
            unsafe {
                cb.wait_until_completed();
            }
            if !completed(cb) {
                break;
            }
        }
    }

    /// Signals `value` on the shared event, commits `cb`, and tracks `cb` with its unretained
    /// resources until Metal marks `cb` completed.
    #[allow(unsafe_code)]
    pub(in super::super) fn commit_pending(&self, st: &mut State, mut pending: Pending) {
        pending.keep.stamp_submit_with_pool(pending.value, Some(&self.pool));
        // SAFETY: `pending.cb` is uncommitted with all encoders already ended, and `self.event`
        // belongs to the same Metal device.
        unsafe {
            pending.cb.encode_signal_event(&self.event, pending.value);
            pending.cb.commit();
        }
        let value = pending.value;
        st.retire.push_back(pending);
        self.trim.record_submit(value);
    }

    /// Assigns the next signal value and commits a standalone command buffer with no drawable or
    /// external event wait.
    fn commit_standalone(&self, st: &mut State, cb: Obj<MTLCommandBuffer>, mut keep: Keep) {
        st.last += 1;
        let value = st.last;
        keep.stamp_submit_with_pool(value, Some(&self.pool));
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
        let Some(Clears { cb, keep, .. }) = st.clears.take() else {
            return;
        };
        debug_assert!(
            st.held.is_none(),
            "held frame buffer must be flushed before committing clears",
        );
        self.commit_standalone(st, cb, keep);
    }

    #[allow(unsafe_code)]
    pub(in super::super) fn commit_uploads(&self, st: &mut State) {
        let Some(Uploads { blit, cb, keep }) = st.uploads.take() else {
            return;
        };
        // SAFETY: `Uploads` exclusively owns this active blit encoder and ends it once before commit.
        unsafe { blit.end_encoding() };
        self.commit_standalone(st, cb, keep);
        self.trim.seal_upload_submit(st.last);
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
    pub(in super::super) fn prepare_pending_cpu_zeroes(
        &self,
        st: &mut State,
        zeroes: impl IntoIterator<Item = (Arc<TextureRaw>, SubresourceRange)>,
    ) {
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
            let needed = lazy.uninit_in(range);
            if needed.is_empty() {
                continue;
            }
            let in_flight_target = tex.uses.as_ref().and_then(|uses| {
                st.retire
                    .iter()
                    .rev()
                    .find(|p| p.keep.uses_texture(uses) && !completed(&p.cb))
                    .map(|p| p.value)
            });
            if let Some(target) = in_flight_target {
                let blocked_on_external = st
                    .retire
                    .iter()
                    .any(|p| p.value <= target && p.has_external_wait && !completed(&p.cb));
                if blocked_on_external
                    && tex.usage.contains(crate::types::TextureUsages::RENDER_ATTACHMENT)
                {
                    let mut to_clear = Vec::new();
                    for sub in needed {
                        for effect in lazy.step(Event::Read(SubresourceRange::single(sub.mip, sub.layer))) {
                            if let Effect::ClearSubresource(s) = effect {
                                to_clear.push(s);
                            }
                        }
                    }
                    if !to_clear.is_empty() {
                        let Some(cb) = self.command_buffer() else {
                            self.record_lost(
                                st,
                                crate::types::DeviceLostReason::Unknown,
                                "Metal could not create a command buffer".to_owned(),
                            );
                            continue;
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
                            self.commit_standalone(st, cb, keep);
                        } else {
                            drop(cb);
                            self.record_lost(
                                st,
                                crate::types::DeviceLostReason::Unknown,
                                "Metal could not create a clear render encoder".to_owned(),
                            );
                        }
                    }
                    continue;
                }
                if !blocked_on_external {
                    for p in &st.retire {
                        if p.value <= target && !completed(&p.cb) {
                            #[allow(unsafe_code)]
                            // SAFETY: Every command buffer in `st.retire` was already committed.
                            unsafe {
                                p.cb.wait_until_completed();
                            }
                        }
                    }
                }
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
                || !texture.usage.contains(crate::types::TextureUsages::RENDER_ATTACHMENT))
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
                || !texture.usage.contains(crate::types::TextureUsages::RENDER_ATTACHMENT))
        {
            for sub in iter {
                zero_shared_subresource(self, texture, sub);
            }
            return;
        }
        let mut st = self.lock();
        let alloc_clears = |st: &mut State| -> bool {
            let Some(cb) = self.command_buffer() else {
                return false;
            };
            #[cfg(debug_assertions)]
            cb.set_label(Some(&NSString::from_str("rune metal lazy clears")));
            let keep = st.take_keep(8);
            st.clears = Some(Clears { cb, keep, passes: 0 });
            true
        };
        if st.clears.is_none() && !alloc_clears(&mut st) {
            self.fail_locked(st, "Metal could not create a command buffer");
            return;
        }
        let mut touched_current_cb = false;
        let mut failed = false;
        for sub in iter {
            if st.clears.as_ref().is_some_and(|c| c.passes >= MAX_PASSES_PER_CB) {
                if touched_current_cb {
                    if let Some(clears) = st.clears.as_mut() {
                        clears.keep.push(texture.clone());
                    }
                }
                // Preserve FIFO submission and shared-event ordering: any held frame buffer owns
                // the last assigned serial and must commit before the rotated clears buffer.
                self.flush_held(&mut st);
                self.pace_chunk_commits(&st);
                self.commit_clears(&mut st);
                touched_current_cb = false;
                if !alloc_clears(&mut st) {
                    self.fail_locked(st, "Metal could not create a command buffer");
                    return;
                }
            }
            let Some(clears) = st.clears.as_mut() else {
                break;
            };
            if !clear_subresource(self, &clears.cb, texture, sub.mip, sub.layer) {
                failed = true;
                break;
            }
            clears.passes += 1;
            touched_current_cb = true;
        }
        if failed {
            if let Some(Clears { cb, mut keep, .. }) = st.clears.take() {
                drop(cb);
                keep.clear();
            }
            self.fail_locked(st, "Metal could not create a clear render encoder");
        } else if touched_current_cb {
            if let Some(clears) = st.clears.as_mut() {
                clears.keep.push(texture.clone());
            }
        }
    }

    /// Encodes a staged write into the blit buffer the next submit commits first.
    pub(in super::super) fn upload(
        &self,
        reason: &'static str,
        encode: impl FnOnce(&MTLBlitCommandEncoder),
        keep: impl IntoIterator<Item = Arc<dyn Any + Send + Sync>>,
        texture_use: Option<&Arc<TextureUses>>,
    ) {
        let mut st = self.lock();
        if st.uploads.is_none() {
            let Some(cb) = self.command_buffer() else {
                self.fail_locked(st, "Metal could not create a command buffer");
                return;
            };
            #[allow(unsafe_code)]
            // SAFETY: `cb` was just created above and has no active encoder.
            let Some(blit) = (unsafe { self.blit_encoder(&cb, reason) }) else {
                drop(cb);
                self.fail_locked(st, "Metal could not create a blit encoder");
                return;
            };
            #[cfg(debug_assertions)]
            {
                cb.set_label(Some(&NSString::from_str("rune metal uploads")));
                blit.set_label(Some(&NSString::from_str("rune metal uploads blit")));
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
    /// Stamps and commits a buffer recorded outside an encoder, as a submit would.
    pub(in super::super) fn commit(&self, cb: Obj<MTLCommandBuffer>) {
        {
            let mut st = self.lock();
            self.flush_pre_submit(&mut st);
            self.commit_standalone(&mut st, cb, Keep::default());
        }
        self.retire();
    }
}
