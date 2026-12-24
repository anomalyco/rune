//! Frame command-buffer submission, callback-observed completion notifications, and hardware GPU
//! timestamp query resolution for [`super::SurfaceRenderer`].

use super::super::*;
use super::SurfaceRenderer;

impl SurfaceRenderer {
    #[cfg(target_arch = "wasm32")]
    pub fn submit(
        &self,
        queue: &wgpu::Queue,
        encoder: wgpu::CommandEncoder,
    ) -> wgpu::SubmissionIndex {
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
        queue: &wgpu::Queue,
        encoder: wgpu::CommandEncoder,
    ) -> wgpu::SubmissionIndex {
        if let Some(extras) = self.staging.as_deref() {
            extras.damage.mark_committed();
        }
        let submitted_at = rune_core::time::now();
        let direct = self.importer.take_pending_submit();
        let frames: Vec<_> = self
            .draws
            .iter()
            .filter(|p| {
                // On macOS, a punched draw only samples the 1x1 `stand_in` hole texture, not the
                // surface's frame (Core Animation shows the picture on its own `CALayer`).
                p.drawn.load(std::sync::atomic::Ordering::Relaxed)
                    && !(cfg!(target_os = "macos") && p.punch)
            })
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
        #[cfg(target_os = "macos")]
        let superseded: Vec<Arc<release::ReleaseGuard>> = {
            let mut out = Vec::new();
            for p in &self.draws {
                if p.drawn.load(std::sync::atomic::Ordering::Relaxed) {
                    p.submitted
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    let mut held = p.superseded.lock().unwrap_or_else(|e| e.into_inner());
                    if !held.is_empty() {
                        out.append(&mut held);
                    }
                }
            }
            out
        };
        #[cfg(target_os = "macos")]
        let has_superseded = !superseded.is_empty();
        #[cfg(not(target_os = "macos"))]
        let has_superseded = false;
        if frames.is_empty() {
            self.queries_used
                .store(false, std::sync::atomic::Ordering::Relaxed);
            #[cfg(target_os = "macos")]
            if has_superseded {
                encoder.on_submitted_work_done(move || drop(superseded));
            }
            let index =
                self.importer
                    .submit_in_flight(queue, encoder, direct, Some(&self.completion));
            if has_superseded {
                self.completion.wake_for_device(&self.device);
            }
            return index;
        }
        #[cfg(target_os = "macos")]
        let had_pending_wake = self.importer.take_pending_wake();
        #[cfg(not(target_os = "macos"))]
        let had_pending_wake = false;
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
        // A caller may use Renderer::draw_timed with its own query set. Never resolve our
        // unwritten counters in that case; CPU submission/completion notifications still work.
        let queries = self.queries.as_ref().filter(|_| {
            self.queries_used
                .swap(false, std::sync::atomic::Ordering::AcqRel)
        });
        #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
        let native_metal = rune_gpu::metal::raw_device(&self.device).is_some();
        #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
        let native_metal = false;
        let any_observed = frames.iter().any(|(s, _, _)| s.observed());
        // On Rune's native Metal backend, command-buffer `Keep` lists already retain each
        // imported `PixelBuffer`'s `PlaneOwner` until GPU completion, so unobserved draws with no
        // direct-import lease or `Frame::release` guard need no `on_submitted_work_done` closure.
        let needs_callback = queries.is_some()
            || !native_metal
            || any_observed
            || !direct.is_empty()
            || frames
                .iter()
                .any(|(_, imp, _)| imp._lease.is_some() || imp.frame.release.is_some());
        // Notify before installing the GPU handler: completion may race queue.submit returning.
        if needs_callback {
            for (surface, _, t) in &frames {
                surface.report(t.clone());
            }
        }
        #[cfg(target_os = "macos")]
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
        if let Some(queries) = queries {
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
                #[cfg(target_os = "macos")]
                drop(superseded);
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
                    wgpu::MapMode::Read,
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
                completion.wake();
            });
        } else if needs_callback {
            encoder.on_submitted_work_done(move || {
                #[cfg(any(target_os = "linux", target_os = "android"))]
                drop(direct_sems);
                drop(direct);
                #[cfg(target_os = "macos")]
                drop(superseded);
                let timings: Vec<_> = frames.into_iter().map(|(s, _imported, t)| (s, t)).collect();
                for (s, mut t) in timings {
                    t.completed_at = Some(rune_core::time::now());
                    s.report(t);
                }
            });
        } else {
            #[cfg(target_os = "macos")]
            if has_superseded {
                encoder.on_submitted_work_done(move || drop(superseded));
            }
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
        if needs_callback || has_superseded || had_pending_wake {
            self.completion.wake_for_device(&self.device);
        }
        index
    }

    /// Decoded video pictures this submission drew may be written again once it's done.
    #[cfg(not(target_arch = "wasm32"))]
    fn release_decoded(&self, queue: &wgpu::Queue) {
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
