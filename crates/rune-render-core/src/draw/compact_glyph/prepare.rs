#![forbid(unsafe_code)]
//! `Renderer`-level lifecycle, format promotion, uber rebind, trim, and per-frame preparation
//! hooks for the `24 B` compact gray-glyph stream.

use rune_staging::Staging;

#[cfg(not(target_arch = "wasm32"))]
use super::CompactGlyphPlan;
#[cfg(not(target_arch = "wasm32"))]
use super::build::{
    BuildPoll, CompactGlyphBuildOutput, collect_extra_formats, spawn_compact_glyph_build,
    take_lcd_pipeline_for,
};
use super::build::{CompactGlyphState, CompactLifecycleEffect, CompactLifecycleEvent};
use super::gpu::CompactGlyphGpu;
use super::{has_compact_glyph_candidate, has_compact_lcd_candidate};
#[cfg(not(target_arch = "wasm32"))]
use super::pipeline::publish_compact_glyph_build;
use super::pipeline::{CompactPrepareOutcome, supports_compact_glyphs};
use crate::{Instance, Renderer};

impl Renderer {
    pub(super) fn apply_compact_lifecycle(&mut self, event: CompactLifecycleEvent) {
        let mut prev_skipped = self.compact_glyphs.active().map_or_else(Vec::new, |cg| {
            #[cfg(not(target_arch = "wasm32"))]
            if matches!(event, CompactLifecycleEvent::FormatBuildStarted(_) | CompactLifecycleEvent::FormatBuildFinished) {
                return Vec::new();
            }
            cg.wide_skipped.clone()
        });
        for effect in self.compact_glyphs.step(event) {
            match effect {
                CompactLifecycleEffect::ForgetInstances => {
                    // Guard orphaned skipped ranges until the next `prepare` refills `instances`.
                    if !prev_skipped.is_empty() && self.count > 0 {
                        self.uploads.orphaned_wide_skipped = std::mem::take(&mut prev_skipped);
                        self.uploads.sync_gauge();
                    }
                    self.forget_instances();
                }
                #[cfg(not(target_arch = "wasm32"))]
                CompactLifecycleEffect::DrainWorker(thread) => {
                    self.compact_glyph_draining.push_and_reap(thread);
                }
            }
        }
    }

    pub(crate) fn apply_compact_lifecycle_deferred(&mut self, event: CompactLifecycleEvent) {
        for effect in self.compact_glyphs.step(event) {
            match effect {
                CompactLifecycleEffect::ForgetInstances => {
                    debug_assert!(
                        false,
                        "wide_skipped must be repaired before applying deferred compact transition"
                    );
                }
                #[cfg(not(target_arch = "wasm32"))]
                CompactLifecycleEffect::DrainWorker(thread) => {
                    self.compact_glyph_draining.push_and_reap(thread);
                }
            }
        }
    }

    pub(crate) fn reset_compact_glyphs_to_inactive(&mut self) { self.apply_compact_lifecycle(CompactLifecycleEvent::ResetToInactive); }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn reap_compact_glyph_workers(&mut self) { self.compact_glyph_draining.reap_finished(); }

    #[inline]
    pub(crate) fn compact_glyphs_allowed(&self) -> bool {
        #[cfg(any(test, feature = "test-hooks"))]
        if !self.compact_glyphs_enabled { return false; }
        self.vertex_entry == "vs" && !self.compact_glyphs.is_unsupported()
    }

    #[cfg(not(any(feature = "uber-shaders", test)))]
    #[inline]
    pub(crate) fn compact_lcd_wanted(&self) -> bool { let _ = self; false }

    #[cfg(any(feature = "uber-shaders", test))]
    #[inline]
    pub(crate) fn compact_lcd_wanted(&self) -> bool {
        #[cfg(feature = "frame-profile")]
        if crate::pinned_forced() == Some(false) { return false; }
        self.lcd_frame && self.lcd.uber().is_some() && self.compact_glyphs_allowed()
    }

    pub(crate) fn forget_compact_glyphs(&mut self) {
        let keep = self.uploads.is_chunk_mode_active();
        if let Some(cg) = self.compact_glyphs.active_mut() { cg.forget(); if !keep { cg.clear_chunk_usage(); } }
        #[cfg(not(any(feature = "uber-shaders", test)))]
        if let Some(s) = self.compact_glyphs.flat_shadows_slot_mut() { crate::draw::flat_shadows::forget_slot(s, false); }
    }

    /// Builds (and caches in `DevicePipelineCache` unless bypassed via `without_pipeline_cache`)
    /// the `24 B` compact gray-glyph pipeline for this renderer's primary and layer formats so
    /// browser WebGPU async warming pre-compiles `glyph_compact.wgsl` before Frame 1 text runs.
    #[doc(hidden)]
    pub fn prewarm_compact_glyph_pipeline(&self, device: &rune_gpu::Device) {
        if !self.compact_glyphs_allowed() || !supports_compact_glyphs(device) { return; }
        let mut base = super::pipeline::get_or_build_base(device, self.uber_key, &self.bind_layout);
        let _ = super::pipeline::get_or_build_pipeline(device, self.uber_key, &mut base, self.format);
        let layer_fmt = self.layer_format();
        if layer_fmt != self.format {
            let _ = super::pipeline::get_or_build_pipeline(device, self.uber_key, &mut base, layer_fmt);
        }
    }

    /// Marks the compact gray-glyph stream unsupported so Frame 1 stays on the wide stream
    /// without retrying a synchronous compile after async WebGPU pre-warming failed.
    #[doc(hidden)]
    pub fn mark_compact_glyphs_failed(&mut self) { self.apply_compact_lifecycle(CompactLifecycleEvent::Failed); }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn build_spawn_event(
        &self,
        device: &rune_gpu::Device,
        primary: rune_gpu::TextureFormat,
        additional: Option<rune_gpu::TextureFormat>,
        want_lcd: bool,
        plan: CompactGlyphPlan,
        preserve_active: bool,
    ) -> CompactLifecycleEvent {
        let extra_formats = collect_extra_formats(primary, &self.extra, additional);
        match spawn_compact_glyph_build(
            device,
            self.uber_key,
            &self.bind_layout,
            primary,
            extra_formats,
            want_lcd,
            self.frame_wake.clone(),
            plan,
        ) {
            Some(job) if preserve_active => CompactLifecycleEvent::FormatBuildStarted(job),
            Some(job) => CompactLifecycleEvent::BuildStarted(job),
            None => CompactLifecycleEvent::Failed,
        }
    }

    pub(crate) fn ensure_compact_glyph_extra_format(
        &mut self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        let host_lost = self.is_host_lost_or_terminal_failed();
        let Some(cg) = self.compact_glyphs.active_mut() else { return; };
        if cg.has_skipped_wide() && cg.has_active_lcd() {
            let _ = cg.ensure_lcd_gray_fallback(device, self.uber_key, &self.bind_layout, format);
        }
        if cg.try_ensure_extra_cached(device, self.uber_key, format) {
            return;
        }
        // When `wide_skipped` is non-empty, `self.instances` GPU slots are absent and a caller may
        // immediately invoke `draw_range(pass, format, range)` without an intervening `prepare`.
        // Build synchronously (never dropping `Active(cg)` or its `wide_skipped_guard`); if
        // building fails, keep `Active(cg)` intact so the next `prepare` repairs `wide_skipped`.
        if cg.has_skipped_wide() {
            let _ = cg.ensure_extra_format(device, self.uber_key, &self.bind_layout, format);
            return;
        }
        #[cfg(target_arch = "wasm32")]
        if !cg.ensure_extra_format(device, self.uber_key, &self.bind_layout, format) {
            self.apply_compact_lifecycle(CompactLifecycleEvent::Failed);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let want_lcd = cg.can_draw_lcd(self.format);
            let event = if host_lost {
                CompactLifecycleEvent::ResetToInactive
            } else {
                self.build_spawn_event(
                    device,
                    self.format,
                    Some(format),
                    want_lcd,
                    CompactGlyphPlan::default(),
                    true,
                )
            };
            self.apply_compact_lifecycle(event);
        }
    }

    /// Promotes active compact glyph pipelines from `old_format` to `new_format`; returns `false`
    /// (leaving active state intact for `old_format`) when wide uploads are skipped and build fails.
    pub(crate) fn promote_compact_glyph_format(
        &mut self,
        device: &rune_gpu::Device,
        old_format: rune_gpu::TextureFormat,
        new_format: rune_gpu::TextureFormat,
    ) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        let host_lost = self.is_host_lost_or_terminal_failed();
        let Some(cg) = self.compact_glyphs.active_mut() else { return true };
        if cg.has_skipped_wide() && cg.has_active_lcd()
            && !(cg.ensure_lcd_gray_fallback(device, self.uber_key, &self.bind_layout, new_format)
                && cg.ensure_lcd_gray_fallback(device, self.uber_key, &self.bind_layout, old_format))
        {
            return false;
        }
        if cg.try_promote_cached(device, self.uber_key, new_format) {
            return true;
        }
        if cg.has_skipped_wide() {
            return cg.promote_format(device, self.uber_key, &self.bind_layout, new_format);
        }
        #[cfg(target_arch = "wasm32")]
        if !cg.promote_format(device, self.uber_key, &self.bind_layout, new_format) {
            self.apply_compact_lifecycle(CompactLifecycleEvent::Failed);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let event = if host_lost {
                CompactLifecycleEvent::ResetToInactive
            } else {
                self.build_spawn_event(device, new_format, Some(old_format), false, CompactGlyphPlan::default(), false)
            };
            self.apply_compact_lifecycle(event);
        }
        true
    }

    pub(crate) fn rebind_compact_glyphs_for_uber(&mut self, device: &rune_gpu::Device) {
        let supported = supports_compact_glyphs(device);
        if !supported {
            self.apply_compact_lifecycle(CompactLifecycleEvent::UberChanged { supported: false });
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let host_lost = self.is_host_lost_or_terminal_failed();
        #[cfg(not(target_arch = "wasm32"))]
        let was_active_building = matches!(
            self.compact_glyphs,
            CompactGlyphState::ActiveBuilding { .. }
        );
        let want_lcd = self.compact_lcd_wanted();
        let rebound_cached = self.compact_glyphs.active_mut().map(|cg| {
            cg.try_rebind_cached(
                device,
                self.uber_key,
                &self.bind_layout,
                self.format,
                &self.extra,
                want_lcd,
            )
        });
        let next_event = match rebound_cached {
            Some(true) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    was_active_building.then_some(CompactLifecycleEvent::FormatBuildFinished)
                }
                #[cfg(target_arch = "wasm32")]
                {
                    None
                }
            }
            Some(false) => {
                #[cfg(target_arch = "wasm32")]
                {
                    let ok = self.compact_glyphs.active_mut().is_some_and(|cg| {
                        cg.rebuild_for_uber(
                            device,
                            self.uber_key,
                            &self.bind_layout,
                            self.format,
                            &self.extra,
                            want_lcd,
                        )
                    });
                    (!ok).then_some(CompactLifecycleEvent::Failed)
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let has_skipped = self.compact_glyphs.active().is_some_and(CompactGlyphGpu::has_skipped_wide);
                    if host_lost {
                        Some(CompactLifecycleEvent::ResetToInactive)
                    } else if has_skipped {
                        // Keep active buffers and `wide_skipped` valid for an immediate `draw` /
                        // `draw_range` without an intervening `prepare`, retiring any stale worker.
                        let ok = self.compact_glyphs.active_mut().is_some_and(|cg| {
                            cg.rebuild_for_uber(device, self.uber_key, &self.bind_layout, self.format, &self.extra, want_lcd)
                        });
                        if !ok {
                            Some(CompactLifecycleEvent::Failed)
                        } else {
                            was_active_building.then_some(CompactLifecycleEvent::FormatBuildFinished)
                        }
                    } else {
                        Some(self.build_spawn_event(device, self.format, None, want_lcd, CompactGlyphPlan::default(), false))
                    }
                }
            }
            None => Some(CompactLifecycleEvent::UberChanged { supported: true }),
        };
        if let Some(event) = next_event {
            self.apply_compact_lifecycle(event);
        }
    }

    pub(crate) fn trim_compact_glyph_cpu_shadow(
        &mut self,
        quiet_now: Option<rune_core::time::Instant>,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        self.compact_glyph_draining.reap_finished();
        match &mut self.compact_glyphs {
            CompactGlyphState::Active(cg) => cg.trim_cpu_shadow(quiet_now),
            #[cfg(not(target_arch = "wasm32"))]
            CompactGlyphState::ActiveBuilding { gpu, building } => {
                gpu.trim_cpu_shadow(quiet_now);
                building.plan.shrink_oversized();
            }
            CompactGlyphState::Inactive(plan) => plan.shrink_oversized(),
            #[cfg(not(target_arch = "wasm32"))]
            CompactGlyphState::Building(job) => job.plan.shrink_oversized(),
            CompactGlyphState::Unsupported => {}
        }
    }

    pub(crate) fn shrink_compact_glyphs_if_oversized(&mut self, device: &rune_gpu::Device) -> bool {
        let chunk_active = self.uploads.is_chunk_mode_active();
        let Some(cg) = self.compact_glyphs.active_mut() else { return false; };
        if chunk_active && cg.has_chunk_usage() { return false; }
        cg.shrink_gpu_buffers_if_oversized(device)
    }

    /// Test-only: waits for any in-flight native background compact-glyph pipeline build thread
    /// to finish so the next `prepare` deterministically promotes `Building`/`ActiveBuilding`.
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn wait_compact_glyphs(&mut self) {
        match &mut self.compact_glyphs {
            CompactGlyphState::Building(job) => job.join_worker(),
            CompactGlyphState::ActiveBuilding { building, .. } => building.join_worker(),
            CompactGlyphState::Inactive(_)
            | CompactGlyphState::Active(_)
            | CompactGlyphState::Unsupported => {}
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn finish_compact_glyph_build(
        &mut self,
        device: &rune_gpu::Device,
        staging: &Staging,
        instances: &[Instance],
        built: CompactGlyphBuildOutput,
    ) -> CompactPrepareOutcome {
        let mut plan = match &mut self.compact_glyphs {
            CompactGlyphState::Building(job) => std::mem::take(&mut job.plan),
            _ => CompactGlyphPlan::default(),
        };
        if built.uber_key != self.uber_key {
            let supported = supports_compact_glyphs(device);
            self.apply_compact_lifecycle(CompactLifecycleEvent::UberChanged { supported });
            if let CompactGlyphState::Inactive(dst) = &mut self.compact_glyphs {
                plan.clear();
                *dst = plan;
            }
            return CompactPrepareOutcome::empty();
        }
        publish_compact_glyph_build(device, &built);
        if let Some((primary_pipe, primary_unfaded, extra_pipes, extra_unfaded)) =
            CompactGlyphGpu::collect_built_pipelines(device, self.uber_key, self.format, &self.extra, &built)
        {
            let (lcd_state, lcd_unfaded) =
                take_lcd_pipeline_for(device, self.uber_key, self.format, &built);
            let want_lcd = self.compact_lcd_wanted();
            let mut cg = CompactGlyphGpu::from_parts(
                device,
                built.base.style_bgl,
                self.format,
                primary_pipe,
                primary_unfaded,
                extra_pipes,
                extra_unfaded,
                lcd_state,
                lcd_unfaded,
            );
            cg.lcd_gray_pipelines = built.lcd_gray_extra;
            if want_lcd && cg.lcd_needs_build(true) && has_compact_lcd_candidate(instances) {
                let _ = cg.try_ensure_lcd_cached(device, self.uber_key, self.format);
            }
            cg.plan = plan;
            cg.plan.pack_with_lcd(instances, want_lcd && cg.can_draw_lcd(self.format));
            cg.finalize_lcd_plan(device, self.uber_key, &self.bind_layout, &self.extra, instances, want_lcd);
            #[cfg(any(feature = "uber-shaders", test))]
            if !cg.plan.matches_sync_basis(want_lcd, cg.can_draw_lcd(self.format)) && let Some(w) = &self.frame_wake { w.notify(); }
            let (uploaded_glyphs, uploaded_style_bytes) = cg.upload_delta_from(device, staging, 0);
            self.apply_compact_lifecycle(CompactLifecycleEvent::Activated(Box::new(cg)));
            return CompactPrepareOutcome {
                uploaded_glyphs,
                uploaded_style_bytes,
                deferred_event: None,
            };
        }
        if self.is_host_lost_or_terminal_failed() {
            self.apply_compact_lifecycle(CompactLifecycleEvent::ResetToInactive);
            return CompactPrepareOutcome::empty();
        }
        let want_lcd = self.compact_lcd_wanted() && has_compact_lcd_candidate(instances);
        let event = self.build_spawn_event(device, self.format, None, want_lcd, plan, false);
        self.apply_compact_lifecycle(event);
        CompactPrepareOutcome::empty()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn finish_active_compact_glyph_build(
        &mut self,
        device: &rune_gpu::Device,
        staging: &Staging,
        instances: &[Instance],
        first_dirty: usize,
        built: CompactGlyphBuildOutput,
    ) -> CompactPrepareOutcome {
        if built.uber_key != self.uber_key {
            if let Some(cg) = self.compact_glyphs.active_mut() {
                cg.clear_plan_preserving_skipped();
            }
            return CompactPrepareOutcome {
                uploaded_glyphs: 0,
                uploaded_style_bytes: 0,
                deferred_event: Some(CompactLifecycleEvent::UberChanged {
                    supported: supports_compact_glyphs(device),
                }),
            };
        }
        publish_compact_glyph_build(device, &built);
        if let Some((primary_pipe, primary_unfaded, extra_pipes, extra_unfaded)) =
            CompactGlyphGpu::collect_built_pipelines(device, self.uber_key, self.format, &self.extra, &built)
        {
            let (lcd_state, lcd_unfaded) =
                take_lcd_pipeline_for(device, self.uber_key, self.format, &built);
            let want_lcd = self.compact_lcd_wanted();
            if let Some(cg) = self.compact_glyphs.active_mut() {
                cg.style_bgl = built.base.style_bgl;
                cg.style_bind_group =
                    CompactGlyphGpu::style_bind(device, &cg.style_bgl, &cg.style_buffer);
                cg.pipeline_format = self.format;
                cg.pipeline = primary_pipe;
                cg.unfaded_pipeline = primary_unfaded;
                cg.extra_pipelines = extra_pipes;
                cg.extra_unfaded_pipelines = extra_unfaded;
                cg.lcd_pipeline = lcd_state;
                cg.lcd_unfaded_pipeline = lcd_unfaded;
                cg.lcd_gray_pipelines = built.lcd_gray_extra;
            }
            self.apply_compact_lifecycle(CompactLifecycleEvent::FormatBuildFinished);
            if let Some(cg) = self.compact_glyphs.active_mut() {
                if want_lcd && cg.lcd_needs_build(true) && has_compact_lcd_candidate(instances) {
                    let _ = cg.try_ensure_lcd_cached(device, self.uber_key, self.format);
                }
                let allow_lcd = want_lcd && cg.can_draw_lcd(self.format);
                let (uploaded_glyphs, uploaded_style_bytes) = cg.pack_and_upload(
                    device, staging, self.uber_key, &self.bind_layout, &self.extra,
                    instances, first_dirty, want_lcd, allow_lcd,
                );
                #[cfg(any(feature = "uber-shaders", test))]
                if !cg.plan.matches_sync_basis(want_lcd, cg.can_draw_lcd(self.format)) && let Some(w) = &self.frame_wake { w.notify(); }
                return CompactPrepareOutcome { uploaded_glyphs, uploaded_style_bytes, deferred_event: None };
            }
            return CompactPrepareOutcome::empty();
        }
        if let Some(cg) = self.compact_glyphs.active_mut() {
            cg.clear_plan_preserving_skipped();
        }
        let want_lcd = self.compact_lcd_wanted() && has_compact_lcd_candidate(instances);
        let deferred_event = if self.is_host_lost_or_terminal_failed() {
            Some(CompactLifecycleEvent::ResetToInactive)
        } else {
            Some(self.build_spawn_event(
                device,
                self.format,
                None,
                want_lcd,
                CompactGlyphPlan::default(),
                false,
            ))
        };
        CompactPrepareOutcome {
            uploaded_glyphs: 0,
            uploaded_style_bytes: 0,
            deferred_event,
        }
    }

    /// Plans and uploads the `24 B` compact gray-glyph stream for `instances`.
    ///
    /// On a `DevicePipelineCache` hit, [`CompactGlyphGpu`] constructs immediately with zero
    /// compilation cost. On a cache miss on native targets, pipeline compilation runs off the UI
    /// thread (`CompactGlyphState::Building` / `ActiveBuilding`) while frames fall back cleanly
    /// to the pixel-identical wide `128 B` stream, notifying `frame_wake` on completion.
    pub(crate) fn prepare_compact_glyphs(
        &mut self,
        device: &rune_gpu::Device,
        staging: &Staging,
        instances: &[Instance],
        allow_compact: bool,
        first_dirty: usize,
    ) -> CompactPrepareOutcome {
        #[cfg(not(target_arch = "wasm32"))]
        self.compact_glyph_draining.reap_finished();
        #[cfg(not(any(feature = "uber-shaders", test)))]
        if let Some(s) = self.compact_glyphs.flat_shadows_slot_mut() { crate::draw::flat_shadows::sync_slot(s, device, staging, instances); }
        if let Some(cg) = self.compact_glyphs.active_mut() { cg.clear_chunk_usage(); }
        if !allow_compact || !self.compact_glyphs_allowed() {
            if let Some(cg) = self.compact_glyphs.active_mut() {
                cg.clear_plan_preserving_skipped();
            }
            return CompactPrepareOutcome::empty();
        }
        #[cfg(not(target_arch = "wasm32"))]
        let active_poll =
            if let CompactGlyphState::ActiveBuilding { building, .. } = &mut self.compact_glyphs {
                Some(building.poll())
            } else {
                None
            };
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(poll_res) = active_poll {
            return match poll_res {
                BuildPoll::Pending => {
                    let want_lcd = self.compact_lcd_wanted();
                    if let Some(cg) = self.compact_glyphs.active_mut() {
                        if cg.has_all_gray_formats(self.format, &self.extra) {
                            let (uploaded_glyphs, uploaded_style_bytes) = cg.pack_and_upload(
                                device, staging, self.uber_key, &self.bind_layout, &self.extra,
                                instances, first_dirty, want_lcd, false,
                            );
                            return CompactPrepareOutcome { uploaded_glyphs, uploaded_style_bytes, deferred_event: None };
                        }
                        cg.clear_plan_preserving_skipped();
                    }
                    CompactPrepareOutcome {
                        uploaded_glyphs: 0,
                        uploaded_style_bytes: 0,
                        deferred_event: Some(CompactLifecycleEvent::DemoteActiveToBuilding),
                    }
                }
                BuildPoll::Failed => {
                    if let Some(cg) = self.compact_glyphs.active_mut() {
                        cg.clear_plan_preserving_skipped();
                    }
                    CompactPrepareOutcome {
                        uploaded_glyphs: 0,
                        uploaded_style_bytes: 0,
                        deferred_event: Some(CompactLifecycleEvent::Failed),
                    }
                }
                BuildPoll::Ready(built) => self.finish_active_compact_glyph_build(
                    device,
                    staging,
                    instances,
                    first_dirty,
                    built,
                ),
            };
        }
        #[cfg(not(target_arch = "wasm32"))]
        let poll_res = if let CompactGlyphState::Building(job) = &mut self.compact_glyphs {
            Some(job.poll())
        } else {
            None
        };
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(poll_res) = poll_res {
            return match poll_res {
                BuildPoll::Pending => CompactPrepareOutcome::empty(),
                BuildPoll::Failed => {
                    self.apply_compact_lifecycle(CompactLifecycleEvent::Failed);
                    CompactPrepareOutcome::empty()
                }
                BuildPoll::Ready(built) => {
                    self.finish_compact_glyph_build(device, staging, instances, built)
                }
            };
        }
        #[cfg(all(not(target_arch = "wasm32"), any(feature = "uber-shaders", test)))]
        let defer_bg = self.is_host_lost_or_terminal_failed() || !self.first_frame_submitted();
        enum InactiveStep {
            Stay,
            Event(CompactLifecycleEvent),
            Activated {
                gpu: Box<CompactGlyphGpu>,
                uploaded_glyphs: u64,
                uploaded_style_bytes: u64,
            },
        }
        let want_lcd = self.compact_lcd_wanted();
        let inactive_step = if let CompactGlyphState::Inactive(scratch) = &mut self.compact_glyphs {
            if !has_compact_glyph_candidate(instances) {
                scratch.note_sync_basis(want_lcd, false);
                Some(InactiveStep::Stay)
            } else {
                scratch.pack_with_lcd(instances, want_lcd);
                let need_lcd = want_lcd && scratch.has_lcd_runs();
                if scratch.is_empty() {
                    scratch.note_sync_basis(want_lcd, false);
                    Some(InactiveStep::Stay)
                } else if !supports_compact_glyphs(device) {
                    Some(InactiveStep::Event(CompactLifecycleEvent::Failed))
                } else if let Some(mut cg) = CompactGlyphGpu::try_new_cached(
                    device,
                    self.uber_key,
                    &self.bind_layout,
                    self.format,
                    &self.extra,
                    need_lcd,
                ) {
                    std::mem::swap(&mut cg.plan, scratch);
                    cg.finalize_lcd_plan(device, self.uber_key, &self.bind_layout, &self.extra, instances, want_lcd);
                    let (uploaded_glyphs, uploaded_style_bytes) =
                        cg.upload_delta_from(device, staging, 0);
                    Some(InactiveStep::Activated {
                        gpu: Box::new(cg),
                        uploaded_glyphs,
                        uploaded_style_bytes,
                    })
                } else {
                    #[cfg(any(target_arch = "wasm32", not(any(feature = "uber-shaders", test))))]
                    {
                        if let Some(mut cg) = CompactGlyphGpu::try_new(
                            device,
                            self.uber_key,
                            &self.bind_layout,
                            self.format,
                            &self.extra,
                            need_lcd,
                        ) {
                            std::mem::swap(&mut cg.plan, scratch);
                            cg.finalize_lcd_plan(device, self.uber_key, &self.bind_layout, &self.extra, instances, want_lcd);
                            let (uploaded_glyphs, uploaded_style_bytes) =
                                cg.upload_delta_from(device, staging, 0);
                            Some(InactiveStep::Activated {
                                gpu: Box::new(cg),
                                uploaded_glyphs,
                                uploaded_style_bytes,
                            })
                        } else {
                            Some(InactiveStep::Event(CompactLifecycleEvent::Failed))
                        }
                    }
                    #[cfg(all(not(target_arch = "wasm32"), any(feature = "uber-shaders", test)))]
                    {
                        if defer_bg {
                            scratch.clear();
                            Some(InactiveStep::Stay)
                        } else {
                            let plan = std::mem::take(scratch);
                            let extra_formats =
                                collect_extra_formats(self.format, &self.extra, None);
                            let event = match spawn_compact_glyph_build(
                                device,
                                self.uber_key,
                                &self.bind_layout,
                                self.format,
                                extra_formats,
                                need_lcd,
                                self.frame_wake.clone(),
                                plan,
                            ) {
                                Some(job) => CompactLifecycleEvent::BuildStarted(job),
                                None => CompactLifecycleEvent::Failed,
                            };
                            Some(InactiveStep::Event(event))
                        }
                    }
                }
            }
        } else {
            None
        };
        if let Some(step) = inactive_step {
            return match step {
                InactiveStep::Stay => CompactPrepareOutcome::empty(),
                InactiveStep::Event(event) => {
                    self.apply_compact_lifecycle(event);
                    CompactPrepareOutcome::empty()
                }
                InactiveStep::Activated {
                    gpu,
                    uploaded_glyphs,
                    uploaded_style_bytes,
                } => {
                    self.apply_compact_lifecycle(CompactLifecycleEvent::Activated(gpu));
                    CompactPrepareOutcome {
                        uploaded_glyphs,
                        uploaded_style_bytes,
                        deferred_event: None,
                    }
                }
            };
        }
        #[cfg(all(not(target_arch = "wasm32"), any(feature = "uber-shaders", test)))]
        let mut start_active_build = None;
        let active_outcome = if let CompactGlyphState::Active(cg) = &mut self.compact_glyphs {
            #[cfg(any(target_arch = "wasm32", not(any(feature = "uber-shaders", test))))]
            if !cg.try_reconcile_extra_cached(device, self.uber_key, self.format, &self.extra)
                && !cg.reconcile_extra_formats(
                    device,
                    self.uber_key,
                    &self.bind_layout,
                    self.format,
                    &self.extra,
                )
            {
                cg.clear_plan_preserving_skipped();
                return CompactPrepareOutcome {
                    uploaded_glyphs: 0,
                    uploaded_style_bytes: 0,
                    deferred_event: Some(CompactLifecycleEvent::Failed),
                };
            }
            let need_lcd = want_lcd && has_compact_lcd_candidate(instances);
            #[cfg(all(not(target_arch = "wasm32"), any(feature = "uber-shaders", test)))]
            if !cg.try_reconcile_extra_cached(device, self.uber_key, self.format, &self.extra) {
                cg.clear_plan_preserving_skipped();
                let deferred_event = if defer_bg {
                    Some(CompactLifecycleEvent::ResetToInactive)
                } else {
                    let extra_formats = collect_extra_formats(self.format, &self.extra, None);
                    match spawn_compact_glyph_build(
                        device,
                        self.uber_key,
                        &self.bind_layout,
                        self.format,
                        extra_formats,
                        need_lcd,
                        self.frame_wake.clone(),
                        CompactGlyphPlan::default(),
                    ) {
                        Some(job) => Some(CompactLifecycleEvent::BuildStarted(job)),
                        None => Some(CompactLifecycleEvent::Failed),
                    }
                };
                return CompactPrepareOutcome {
                    uploaded_glyphs: 0,
                    uploaded_style_bytes: 0,
                    deferred_event,
                };
            }
            if need_lcd
                && cg.lcd_needs_build(true)
                && !cg.try_ensure_lcd_cached(device, self.uber_key, self.format)
            {
                #[cfg(any(target_arch = "wasm32", not(any(feature = "uber-shaders", test))))]
                {
                    let _ = cg.ensure_lcd_format(
                        device,
                        self.uber_key,
                        &self.bind_layout,
                        self.format,
                    );
                }
                #[cfg(all(not(target_arch = "wasm32"), any(feature = "uber-shaders", test)))]
                if !defer_bg {
                    let extra_formats = collect_extra_formats(self.format, &self.extra, None);
                    match spawn_compact_glyph_build(
                        device, self.uber_key, &self.bind_layout, self.format, extra_formats,
                        true, self.frame_wake.clone(), CompactGlyphPlan::default(),
                    ) {
                        Some(job) if cg.has_all_gray_formats(self.format, &self.extra) => {
                            start_active_build = Some(job);
                        }
                        other => {
                            cg.clear_plan_preserving_skipped();
                            let deferred_event = Some(match other {
                                Some(job) => CompactLifecycleEvent::BuildStarted(job),
                                None => CompactLifecycleEvent::Failed,
                            });
                            return CompactPrepareOutcome { uploaded_glyphs: 0, uploaded_style_bytes: 0, deferred_event };
                        }
                    }
                }
            }
            let allow_lcd = want_lcd && cg.can_draw_lcd(self.format);
            let (uploaded_glyphs, uploaded_style_bytes) = cg.pack_and_upload(
                device, staging, self.uber_key, &self.bind_layout, &self.extra,
                instances, first_dirty, want_lcd, allow_lcd,
            );
            Some(CompactPrepareOutcome { uploaded_glyphs, uploaded_style_bytes, deferred_event: None })
        } else {
            None
        };
        if let Some(outcome) = active_outcome {
            #[cfg(all(not(target_arch = "wasm32"), any(feature = "uber-shaders", test)))]
            if let Some(job) = start_active_build {
                self.apply_compact_lifecycle(CompactLifecycleEvent::FormatBuildStarted(job));
            }
            return outcome;
        }
        CompactPrepareOutcome::empty()
    }
}
