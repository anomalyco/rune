//! Frame command-buffer submission, callback-observed completion notifications, and hardware GPU
//! timestamp query resolution for [`super::SurfaceRenderer`].

use super::super::*;
use super::SurfaceRenderer;

#[derive(Default)]
pub(super) struct SampledSurfaceLog {
    active: Vec<SampledSurfaceFrame>,
    committed: Vec<SampledSurfaceFrame>,
}

/// Appends `sample` to `out` unless an identical `(surface_id, frame_id)` entry is already present.
#[inline]
pub(super) fn push_dedup_sampled_surface(
    sample: SampledSurfaceFrame,
    out: &mut Vec<SampledSurfaceFrame>,
) {
    if !out.contains(&sample) {
        out.push(sample);
    }
}

/// Replaces `out` with deduplicated `(surface_id, frame_id)` records from `samples`, preserving
/// first-seen order without allocating when `samples` is empty.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn collect_dedup_sampled_surfaces(
    samples: impl IntoIterator<Item = SampledSurfaceFrame>,
    out: &mut Vec<SampledSurfaceFrame>,
) {
    out.clear();
    for sample in samples {
        push_dedup_sampled_surface(sample, out);
    }
}

impl SurfaceRenderer {
    /// Enables or disables recording visible `(surface_id, frame_id)` draws for the upcoming
    /// frame, clearing any previously recorded or uncommitted samples when enabling or turning off.
    pub fn set_collect_sampled_surfaces(&self, enabled: bool) {
        if !enabled
            && !self
                .collect_samples
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        self.collect_samples
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
        let mut log = self
            .sampled_surfaces
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        log.active.clear();
        log.committed.clear();
    }

    #[inline]
    pub(super) fn record_sampled_surface(&self, index: usize) {
        if !self
            .collect_samples
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let p = &self.draws[index];
        if !p.visible.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let sample = SampledSurfaceFrame {
            surface_id: p.surface_id,
            frame_id: p.imported.frame.id,
        };
        let mut log = self
            .sampled_surfaces
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        push_dedup_sampled_surface(sample, &mut log.active);
    }

    /// Commits the active frame's recorded samples as the latest snapshot and clears the active
    /// buffer for the next frame while keeping its allocation capacity.
    #[inline]
    pub(super) fn commit_sampled_surfaces(&self) {
        if !self
            .collect_samples
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let mut log = self
            .sampled_surfaces
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let log = &mut *log;
        std::mem::swap(&mut log.committed, &mut log.active);
        log.active.clear();
    }

    /// Replaces `out` with the deduplicated `(surface_id, frame_id)` pairs actually encoded by
    /// visible draw calls on the most recently submitted frame, in first-drawn order across any
    /// intermediate [`Self::prepare`] calls.
    ///
    /// Leaves `out` empty without allocating when no surface draws were recorded, and does not
    /// enable [`NativeSurface::set_observer`] GPU timestamp queries.
    pub fn collect_sampled_surfaces(&self, out: &mut Vec<SampledSurfaceFrame>) {
        out.clear();
        if !self
            .collect_samples
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let log = self
            .sampled_surfaces
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !log.committed.is_empty() {
            out.extend_from_slice(&log.committed);
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn submit(
        &self,
        queue: &rune_gpu::Queue,
        encoder: rune_gpu::CommandEncoder,
    ) -> rune_gpu::SubmissionIndex {
        self.commit_sampled_surfaces();
        if let Some(extras) = self.staging.as_deref() {
            extras.damage.mark_committed();
        }
        let submitted_at = rune_core::time::now();
        let frames: Vec<_> = self
            .draws
            .iter()
            .filter(|p| p.drawn.load(std::sync::atomic::Ordering::Relaxed))
            .map(|p| {
                (
                    p.surface.clone(),
                    FrameTiming {
                        frame_id: p.imported.frame.id,
                        submitted_at,
                        completed_at: None,
                        gpu_start_seconds: None,
                        gpu_end_seconds: None,
                    },
                )
            })
            .collect();
        for (surface, t) in &frames {
            surface.report(t.clone());
        }
        if !frames.is_empty() {
            encoder.on_submitted_work_done(move || {
                let completed_at = rune_core::time::now();
                for (surface, mut t) in frames {
                    t.completed_at = Some(completed_at);
                    surface.report(t);
                }
            });
        }
        self.importer.advance_gen();
        queue.submit([encoder.finish()])
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn submit(
        &self,
        queue: &rune_gpu::Queue,
        encoder: rune_gpu::CommandEncoder,
    ) -> rune_gpu::SubmissionIndex {
        self.commit_sampled_surfaces();
        if let Some(extras) = self.staging.as_deref() {
            extras.damage.mark_committed();
        }
        let submitted_at = rune_core::time::now();
        let direct = self.importer.take_pending_submit();
        let frames: Vec<_> = self
            .draws
            .iter()
            .filter(|p| p.drawn.load(std::sync::atomic::Ordering::Relaxed))
            .map(|p| {
                (
                    p.surface.clone(),
                    p.imported.clone(),
                    FrameTiming {
                        frame_id: p.imported.frame.id,
                        submitted_at,
                        completed_at: None,
                        gpu_start_seconds: None,
                        gpu_end_seconds: None,
                    },
                )
            })
            .collect();
        if frames.is_empty() {
            self.queries_used
                .store(false, std::sync::atomic::Ordering::Relaxed);
            let index = self
                .importer
                .submit_in_flight(queue, encoder, direct, Some(&self.completion));
            if self.draws.is_empty() && !self.importer.has_pending_submit() {
                self.completion.retire_when_idle();
            }
            return index;
        }
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        self.importer.clear_pending_wake();
        #[cfg(target_os = "windows")]
        let direct_decoded: Vec<(Arc<windows::DecodedPlanes>, u64)> = direct
            .iter()
            .filter(|imp| {
                !frames
                    .iter()
                    .any(|(_, drawn, _)| Arc::ptr_eq(&drawn.frame, &imp.frame))
            })
            .filter_map(|imp| match &imp.frame.source {
                Source::Decoded(planes, value) => Some((planes.clone(), *value)),
                _ => None,
            })
            .collect();
        // Notify before installing the GPU handler: completion may race queue.submit returning.
        for (surface, _, t) in &frames {
            surface.report(t.clone());
        }
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        super::imported::stage_wgpu_waits(
            queue,
            frames.iter().map(|(_, imp, _)| imp).chain(direct.iter()),
        );
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let (direct_barriers, direct_sems) = super::imported::prepare_direct_submit(
            &self.device,
            queue,
            frames.iter().map(|(_, imp, _)| imp).chain(direct.iter()),
        );
        // A caller may use Renderer::draw_timed with its own query set. Never resolve our
        // unwritten counters in that case; CPU submission/completion notifications still work.
        if let Some(queries) = self.queries.as_ref().filter(|_| {
            self.queries_used
                .swap(false, std::sync::atomic::Ordering::AcqRel)
        }) {
            let seconds_per_tick = queue.get_timestamp_period() as f64 * 1e-9;
            let queries = queries.clone();
            let device = self.device.clone();
            // Weak: the queue keeps this closure until it runs, and a queue held by it would keep
            // the queue (and the closure) alive for good if its device is lost first.
            let queue = Arc::downgrade(self.timing_queue.get_or_init(|| Arc::new(queue.clone())));
            let completion = self.completion.waker();
            let resolves = self.resolves.clone();
            // Metal counter resolves can race the render pass's final fragment sample when
            // encoded into the same command buffer. Resolve after its completion fence; this
            // is timestamp metadata only, never a readback or wait on the video pixel path.
            encoder.on_submitted_work_done(move || {
                let completed_at = rune_core::time::now();
                // The video render submission has finished on the GPU, so drop imported frame
                // references now instead of holding pooled surfaces through timestamp readback.
                #[cfg(any(target_os = "linux", target_os = "android"))]
                drop(direct_sems);
                drop(direct);
                let timings: Vec<_> = frames.into_iter().map(|(s, _imported, t)| (s, t)).collect();
                // The renderer is gone (its device lost and replaced, or the app closing): nothing
                // resolves the times.
                if queue.strong_count() == 0 {
                    for (s, mut t) in timings {
                        t.completed_at = Some(completed_at);
                        s.report(t);
                    }
                    return;
                }
                let buffers = queries
                    .pool
                    .acquire_buffers(&device, super::TIMESTAMP_BYTES);
                let mut timestamps = device.create_command_encoder(&Default::default());
                timestamps.resolve_query_set(
                    &queries.pool.queries,
                    queries.start..queries.start + 2,
                    &buffers.resolve,
                    0,
                );
                timestamps.copy_buffer_to_buffer(
                    &buffers.resolve,
                    0,
                    &buffers.readback,
                    0,
                    super::TIMESTAMP_BYTES,
                );
                let readback = buffers.readback.clone();
                timestamps.map_buffer_on_submit(
                    &readback,
                    rune_gpu::MapMode::Read,
                    ..,
                    move |status| {
                        // Nothing in a wgpu callback may panic: a map aborted while a thread unwinds
                        // runs it then, and a second panic aborts the process.
                        let times = status
                            .as_ref()
                            .ok()
                            .and_then(|_| buffers.readback.slice(..).get_mapped_range().ok())
                            .and_then(|bytes| {
                                let a = u64::from_le_bytes(bytes.get(0..8)?.try_into().ok()?);
                                let b = u64::from_le_bytes(bytes.get(8..16)?.try_into().ok()?);
                                (b >= a && b != 0).then_some((
                                    a as f64 * seconds_per_tick,
                                    b as f64 * seconds_per_tick,
                                ))
                            });
                        if status.is_ok() {
                            buffers.readback.unmap();
                            queries.pool.recycle_buffers(buffers);
                        } else {
                            drop(buffers);
                        }
                        // The sample pair must survive both GPU submissions and CPU mapping.
                        drop(queries);
                        for (s, mut t) in timings {
                            t.completed_at = Some(completed_at);
                            if let Some((a, b)) = times {
                                t.gpu_start_seconds = Some(a);
                                t.gpu_end_seconds = Some(b);
                            }
                            s.report(t);
                        }
                    },
                );
                drop(readback);
                // This runs on whichever thread polls the device, usually the completion thread:
                // submitted from here while the window's thread configures a surface, the
                // resolve makes wgpu refuse the configuration. It is parked, and submitted now
                // unless a surface is being configured; the completion thread, woken below,
                // submits it after one that is.
                resolves.park((queue, timestamps.finish()));
                resolves.submit();
                completion.wake_for_callback();
            });
        } else {
            encoder.on_submitted_work_done(move || {
                #[cfg(any(target_os = "linux", target_os = "android"))]
                drop(direct_sems);
                drop(direct);
                let timings: Vec<_> = frames.into_iter().map(|(s, _imported, t)| (s, t)).collect();
                for (s, mut t) in timings {
                    t.completed_at = Some(rune_core::time::now());
                    s.report(t);
                }
            });
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let index = super::imported::submit_with_direct_barriers(queue, encoder, direct_barriers);
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let index = queue.submit([encoder.finish()]);
        self.release_decoded(queue);
        #[cfg(target_os = "windows")]
        for (planes, value) in direct_decoded {
            windows::release_decoded(queue, &planes, value);
        }
        self.importer.advance_gen();
        self.completion.wake();
        index
    }

    /// Decoded video pictures this submission drew may be written again once it's done.
    #[cfg(not(target_arch = "wasm32"))]
    fn release_decoded(&self, queue: &rune_gpu::Queue) {
        #[cfg(target_os = "windows")]
        for p in self
            .draws
            .iter()
            .filter(|p| p.drawn.load(std::sync::atomic::Ordering::Relaxed))
        {
            if let Source::Decoded(planes, value) = &p.imported.frame.source {
                windows::release_decoded(queue, planes, *value);
            }
        }
        #[cfg(not(target_os = "windows"))]
        let _ = queue;
    }
}
