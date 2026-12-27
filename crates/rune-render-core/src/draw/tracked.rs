//! RAII-guarded [`TrackedEncoder`] owning a `wgpu::CommandEncoder` from creation through
//! submission or drop, settling parked layer descriptor batches and deferred staging retirements
//! synchronously without per-frame completion callbacks.

/// Public RAII guard owning a `wgpu::CommandEncoder` from creation through submission or drop.
///
/// Registers the encoder as RAII-guarded in `rune_staging` at creation time so subsequent
/// `track_encoder` calls during `draw*`, `flush_uploads`, and `Readback` skip
/// `GPUQueue.onSubmittedWorkDone()` on `wasm32`, while guaranteeing deterministic synchronous
/// settlement via `flush_retired_for_encoder` right after `Queue::submit` or in `Drop` if
/// abandoned unsubmitted.
pub struct TrackedEncoder {
    key: u64,
    descriptor_scope: Option<(
        crate::layers_core::descriptor::TrackedDescriptorTable,
        crate::layers_core::encode_tracker::EncoderKey,
    )>,
    encoder: Option<rune_gpu::CommandEncoder>,
    settled: bool,
}

impl TrackedEncoder {
    /// Creates an RAII-guarded `wgpu::CommandEncoder` on `device`.
    #[inline]
    pub fn new(device: &rune_gpu::Device, desc: &rune_gpu::CommandEncoderDescriptor<'_>) -> Self {
        Self::from_encoder(device.create_command_encoder(desc))
    }

    /// Wraps an already-created `wgpu::CommandEncoder` in an RAII guarded lifecycle.
    #[inline]
    pub fn from_encoder(encoder: rune_gpu::CommandEncoder) -> Self {
        let key = rune_staging::OwnedBuffer::register_guarded_encoder(&encoder);
        Self {
            key,
            descriptor_scope: None,
            encoder: Some(encoder),
            settled: false,
        }
    }

    #[inline]
    pub(super) fn from_encoder_for(
        encoder: rune_gpu::CommandEncoder,
        table: crate::layers_core::descriptor::TrackedDescriptorTable,
    ) -> Self {
        let key = rune_staging::OwnedBuffer::register_guarded_encoder(&encoder);
        let dk = crate::layers_core::encode_tracker::EncoderKey::from_encoder(&encoder);
        crate::layers_core::descriptor::register_tracked_encoder(&table, dk.clone());
        Self {
            key,
            descriptor_scope: Some((table, dk)),
            encoder: Some(encoder),
            settled: false,
        }
    }

    /// Borrows the underlying `wgpu::CommandEncoder` for encoding render passes and copies.
    #[inline]
    pub fn encoder_mut(&mut self) -> &mut rune_gpu::CommandEncoder {
        self.encoder.as_mut().expect("TrackedEncoder already consumed")
    }

    /// Finishes and submits the owned command encoder to `queue`, settling parked descriptor
    /// batches and deferred staging retirements synchronously right after `Queue::submit` (or
    /// dropping them unconfirmed on unwind).
    #[inline]
    pub fn submit_on(mut self, queue: &rune_gpu::Queue) -> rune_gpu::SubmissionIndex {
        let encoder = self.take();
        let index = queue.submit([encoder.finish()]);
        self.settle_submitted();
        index
    }

    #[inline]
    pub(super) fn take(&mut self) -> rune_gpu::CommandEncoder {
        self.encoder.take().expect("TrackedEncoder already consumed")
    }

    #[inline]
    pub(super) fn settle_submitted(mut self) {
        self.settled = true;
        if let Some((table, dk)) = self.descriptor_scope.take() {
            crate::layers_core::descriptor::confirm_tracked_encoder(&table, &dk);
        }
        rune_staging::flush_retired_for_encoder(self.key);
    }
}

impl std::ops::Deref for TrackedEncoder {
    type Target = rune_gpu::CommandEncoder;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.encoder.as_ref().expect("TrackedEncoder already consumed")
    }
}

impl std::ops::DerefMut for TrackedEncoder {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.encoder_mut()
    }
}

impl Drop for TrackedEncoder {
    #[inline]
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        // Drop any unsubmitted encoder first, then settle its retired resources synchronously.
        drop(self.encoder.take());
        if let Some((table, dk)) = self.descriptor_scope.take() {
            crate::layers_core::descriptor::drop_tracked_encoder(&table, &dk);
        }
        rune_staging::flush_retired_for_encoder(self.key);
    }
}

/// Owned, `'static` post-submit settlement guard returned by
/// [`Renderer::prepare_external_submit`](crate::Renderer::prepare_external_submit).
///
/// Unlike [`TrackedEncoder`], this guard borrows the [`rune_gpu::CommandEncoder`] only while
/// preparing submission, so multiple `Renderer` instances can share one encoder submitted via a
/// caller-controlled queue submission. Call [`Self::settle_submitted`] strictly after submission
/// succeeds; dropping an unsettled guard (for example on submit error or unwind) leaves tracked
/// layer descriptors unconfirmed and `first_frame_submitted` unchanged while still unpinning
/// budgeted image atlas heads.
#[must_use = "call settle_submitted() after queue submission succeeds, or drop on submit error"]
pub struct ExternalSubmitGuard {
    staging_key: u64,
    descriptor_scope: Option<(
        crate::layers_core::descriptor::TrackedDescriptorTable,
        crate::layers_core::encode_tracker::EncoderKey,
    )>,
    first_frame_submitted: std::sync::Arc<std::sync::atomic::AtomicBool>,
    _pin_guard: crate::PlainSubmitPinGuard,
}

impl ExternalSubmitGuard {
    #[inline]
    pub(super) fn new(
        staging_key: u64,
        table: crate::layers_core::descriptor::TrackedDescriptorTable,
        encoder_key: crate::layers_core::encode_tracker::EncoderKey,
        first_frame_submitted: std::sync::Arc<std::sync::atomic::AtomicBool>,
        pin_guard: crate::PlainSubmitPinGuard,
    ) -> Self {
        Self {
            staging_key,
            descriptor_scope: Some((table, encoder_key)),
            first_frame_submitted,
            _pin_guard: pin_guard,
        }
    }

    /// Settles tracked layer descriptors, flushes retired staging resources for the encoder, marks
    /// the renderer's first frame as submitted, and unpins budgeted image atlas heads.
    ///
    /// Call strictly after the command buffer submission succeeds.
    #[inline]
    pub fn settle_submitted(mut self) {
        if let Some((table, dk)) = self.descriptor_scope.take() {
            crate::layers_core::descriptor::confirm_tracked_encoder(&table, &dk);
        }
        rune_staging::flush_retired_for_encoder(self.staging_key);
        self.first_frame_submitted
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

impl Drop for ExternalSubmitGuard {
    #[inline]
    fn drop(&mut self) {
        if let Some((table, dk)) = self.descriptor_scope.take() {
            crate::layers_core::descriptor::drop_tracked_encoder(&table, &dk);
        }
    }
}
