//! Pipeline activation, background build polling, and LCD fallback reconciliation for
//! [`crate::Renderer::prepare_chunks`].

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use super::CompactGlyphPlan;
#[cfg(not(target_arch = "wasm32"))]
use super::build::{
    BuildPoll, CompactGlyphBuildOutput, collect_extra_formats, spawn_compact_glyph_build,
    take_lcd_pipeline_for,
};
use super::build::{CompactGlyphState, CompactLifecycleEvent};
use super::gpu::CompactGlyphGpu;
#[cfg(not(target_arch = "wasm32"))]
use super::pipeline::publish_compact_glyph_build;
use super::pipeline::supports_compact_glyphs;
use crate::Renderer;

/// Secondary target formats whose synchronous compact-glyph or LCD-grayscale fallback pipeline
/// compilation failed while wide instances were skipped.
///
/// Keeping `Active(cg)` alive preserves rendering for already-prepared formats while recording the
/// failed format here so the next `prepare_chunks` disables compact packing (or LCD packing) and
/// repacks chunks back to wide `128 B` instances without retrying failed compiles every frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct FailedCompactFormats {
    extra: Vec<rune_gpu::TextureFormat>,
    lcd_gray: Vec<rune_gpu::TextureFormat>,
}

impl FailedCompactFormats {
    fn push_unique(list: &mut Vec<rune_gpu::TextureFormat>, fmt: rune_gpu::TextureFormat) {
        if !list.contains(&fmt) {
            list.push(fmt);
        }
    }

    fn remove(list: &mut Vec<rune_gpu::TextureFormat>, fmt: rune_gpu::TextureFormat) {
        if let Some(pos) = list.iter().position(|&f| f == fmt) {
            list.swap_remove(pos);
        }
    }

    #[inline]
    pub(super) fn record_extra(&mut self, fmt: rune_gpu::TextureFormat) {
        Self::push_unique(&mut self.extra, fmt);
    }

    #[inline]
    pub(super) fn clear_extra(&mut self, fmt: rune_gpu::TextureFormat) {
        Self::remove(&mut self.extra, fmt);
    }

    #[inline]
    pub(super) fn record_lcd_gray(&mut self, fmt: rune_gpu::TextureFormat) {
        Self::push_unique(&mut self.lcd_gray, fmt);
    }

    #[inline]
    pub(super) fn clear_lcd_gray(&mut self, fmt: rune_gpu::TextureFormat) {
        Self::remove(&mut self.lcd_gray, fmt);
    }

    #[inline]
    pub(super) fn clear_all(&mut self) {
        self.extra.clear();
        self.lcd_gray.clear();
    }

    #[inline]
    pub(super) fn has_extra(
        &self,
        primary: rune_gpu::TextureFormat,
        extra: impl IntoIterator<Item = rune_gpu::TextureFormat>,
    ) -> bool {
        !self.extra.is_empty()
            && (self.extra.contains(&primary) || extra.into_iter().any(|f| self.extra.contains(&f)))
    }

    #[inline]
    pub(super) fn has_lcd_gray(
        &self,
        primary: rune_gpu::TextureFormat,
        extra: impl IntoIterator<Item = rune_gpu::TextureFormat>,
    ) -> bool {
        !self.lcd_gray.is_empty()
            && extra
                .into_iter()
                .any(|f| f != primary && self.lcd_gray.contains(&f))
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        self.extra
            .capacity()
            .saturating_add(self.lcd_gray.capacity())
            .saturating_mul(std::mem::size_of::<rune_gpu::TextureFormat>())
    }
}

/// Effective compact-glyph readiness for a single [`Renderer::prepare_chunks`] frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChunkCompactMode {
    pub(crate) ready: bool,
    pub(crate) allow_lcd: bool,
    pub(crate) stride: u64,
    pub(crate) gpu_gen: u64,
    pub(crate) force_recreate: bool,
}

impl ChunkCompactMode {
    #[inline]
    pub(crate) const fn disabled() -> Self {
        Self {
            ready: false,
            allow_lcd: false,
            stride: 0,
            gpu_gen: 0,
            force_recreate: false,
        }
    }

    #[inline]
    fn from_gpu(cg: &CompactGlyphGpu, allow_lcd: bool) -> Self {
        Self {
            ready: true,
            allow_lcd,
            stride: cg.style_block_stride(),
            gpu_gen: cg.buffer_generation(),
            force_recreate: cg.has_force_recreate(),
        }
    }
}

impl Renderer {
    #[cfg(not(target_arch = "wasm32"))]
    fn install_chunk_compact_build(
        &mut self,
        device: &rune_gpu::Device,
        built: CompactGlyphBuildOutput,
        any_lcd_candidate: bool,
        updating_active: bool,
    ) -> bool {
        if built.uber_key != self.uber_key {
            self.apply_compact_lifecycle(CompactLifecycleEvent::UberChanged {
                supported: supports_compact_glyphs(device),
            });
            return false;
        }
        publish_compact_glyph_build(device, &built);
        let want_lcd = self.compact_lcd_wanted();
        if let Some((primary_pipe, primary_unfaded, extra_pipes, extra_unfaded)) =
            CompactGlyphGpu::collect_built_pipelines(
                device,
                self.uber_key,
                self.format,
                &self.extra,
                &built,
            )
        {
            let (lcd_state, lcd_unfaded) =
                take_lcd_pipeline_for(device, self.uber_key, self.format, &built);
            if updating_active {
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
                    cg.failed_formats.clear_all();
                }
                self.apply_compact_lifecycle(CompactLifecycleEvent::FormatBuildFinished);
                return self.compact_glyphs.active().is_some();
            }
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
            self.apply_compact_lifecycle(CompactLifecycleEvent::Activated(Box::new(cg)));
            return self.compact_glyphs.active().is_some();
        }
        let event = if self.is_host_lost_or_terminal_failed() {
            CompactLifecycleEvent::ResetToInactive
        } else {
            self.build_spawn_event(
                device,
                self.format,
                None,
                want_lcd && any_lcd_candidate,
                CompactGlyphPlan::default(),
                false,
            )
        };
        self.apply_compact_lifecycle(event);
        false
    }

    /// Handles cached lookup and synchronous extra-format compilation while wide instances are
    /// skipped (flat or chunk mode). Records any build failure on `cg` and invalidates `ChunkArena`
    /// while leaving `Active(cg)` intact for already-prepared formats; returns `true` when
    /// `ensure_compact_glyph_extra_format` should return immediately.
    pub(super) fn ensure_compact_extra_while_skipped(
        &mut self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) -> bool {
        let Some(cg) = self.compact_glyphs.active_mut() else {
            return true;
        };
        let heap_before = cg.heap_bytes();
        let mut failed = false;
        if cg.has_skipped_wide() && cg.has_active_lcd() {
            if cg.ensure_lcd_gray_fallback(device, self.uber_key, &self.bind_layout, format) {
                cg.failed_formats.clear_lcd_gray(format);
            } else {
                cg.failed_formats.record_lcd_gray(format);
                failed = true;
            }
        }
        if cg.try_ensure_extra_cached(device, self.uber_key, format) {
            cg.failed_formats.clear_extra(format);
            if cg.heap_bytes() != heap_before {
                cg.sync_gauge();
            }
            if failed && self.uploads.is_chunk_mode_active() {
                self.uploads.invalidate_chunk_arena();
            }
            return true;
        }
        if cg.has_skipped_wide() {
            if cg.ensure_extra_format(device, self.uber_key, &self.bind_layout, format) {
                cg.failed_formats.clear_extra(format);
            } else {
                cg.failed_formats.record_extra(format);
                failed = true;
            }
            if cg.heap_bytes() != heap_before {
                cg.sync_gauge();
            }
            if failed && self.uploads.is_chunk_mode_active() {
                self.uploads.invalidate_chunk_arena();
            }
            return true;
        }
        if cg.heap_bytes() != heap_before {
            cg.sync_gauge();
        }
        false
    }

    /// Ensures compact glyph pipelines are ready (or building off-thread on native) for
    /// `prepare_chunks`, without scanning cached chunk slices or compiling on warm cache hits.
    pub(crate) fn ensure_compact_glyphs_for_chunks(
        &mut self,
        device: &rune_gpu::Device,
        any_candidate: bool,
        any_lcd_candidate: bool,
    ) -> ChunkCompactMode {
        #[cfg(not(target_arch = "wasm32"))]
        self.compact_glyph_draining.reap_finished();
        if !self.compact_glyphs_allowed() {
            if let Some(cg) = self.compact_glyphs.active_mut() {
                cg.clear_chunk_usage();
            }
            return ChunkCompactMode::disabled();
        }
        let want_lcd = self.compact_lcd_wanted();
        #[cfg(not(target_arch = "wasm32"))]
        let defer_bg = self.is_host_lost_or_terminal_failed() || !self.first_frame_submitted();

        #[cfg(not(target_arch = "wasm32"))]
        let active_poll =
            if let CompactGlyphState::ActiveBuilding { building, .. } = &mut self.compact_glyphs {
                Some(building.poll())
            } else {
                None
            };
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(poll_res) = active_poll {
            match poll_res {
                BuildPoll::Pending => {
                    if let Some(cg) = self.compact_glyphs.active_mut() {
                        if cg.failed_formats
                            .has_extra(self.format, self.extra.iter().map(|&(f, _)| f))
                        {
                            cg.clear_chunk_usage();
                            return ChunkCompactMode::disabled();
                        }
                        if cg.has_all_gray_formats(self.format, &self.extra) {
                            return ChunkCompactMode::from_gpu(cg, false);
                        }
                    }
                    self.apply_compact_lifecycle(CompactLifecycleEvent::DemoteActiveToBuilding);
                    return ChunkCompactMode::disabled();
                }
                BuildPoll::Failed => {
                    self.apply_compact_lifecycle(CompactLifecycleEvent::Failed);
                    return ChunkCompactMode::disabled();
                }
                BuildPoll::Ready(built) => {
                    if !self.install_chunk_compact_build(device, built, any_lcd_candidate, true) {
                        return ChunkCompactMode::disabled();
                    }
                }
            }
        }

        #[cfg(not(target_arch = "wasm32"))]
        let poll_res = if let CompactGlyphState::Building(job) = &mut self.compact_glyphs {
            Some(job.poll())
        } else {
            None
        };
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(poll_res) = poll_res {
            match poll_res {
                BuildPoll::Pending => return ChunkCompactMode::disabled(),
                BuildPoll::Failed => {
                    self.apply_compact_lifecycle(CompactLifecycleEvent::Failed);
                    return ChunkCompactMode::disabled();
                }
                BuildPoll::Ready(built) => {
                    if !self.install_chunk_compact_build(device, built, any_lcd_candidate, false) {
                        return ChunkCompactMode::disabled();
                    }
                }
            }
        }

        if matches!(self.compact_glyphs, CompactGlyphState::Inactive(_)) {
            if !any_candidate {
                return ChunkCompactMode::disabled();
            }
            if !supports_compact_glyphs(device) {
                self.apply_compact_lifecycle(CompactLifecycleEvent::Failed);
                return ChunkCompactMode::disabled();
            }
            let need_lcd = want_lcd && any_lcd_candidate;
            let cached = CompactGlyphGpu::try_new_cached(
                device,
                self.uber_key,
                &self.bind_layout,
                self.format,
                &self.extra,
                need_lcd,
            )
            .or_else(|| {
                if need_lcd {
                    CompactGlyphGpu::try_new_cached(
                        device,
                        self.uber_key,
                        &self.bind_layout,
                        self.format,
                        &self.extra,
                        false,
                    )
                } else {
                    None
                }
            });
            if let Some(cg) = cached {
                self.apply_compact_lifecycle(CompactLifecycleEvent::Activated(Box::new(cg)));
            } else {
                #[cfg(target_arch = "wasm32")]
                {
                    match CompactGlyphGpu::try_new(
                        device,
                        self.uber_key,
                        &self.bind_layout,
                        self.format,
                        &self.extra,
                        need_lcd,
                    ) {
                        Some(cg) => {
                            self.apply_compact_lifecycle(CompactLifecycleEvent::Activated(
                                Box::new(cg),
                            ));
                        }
                        None => {
                            self.apply_compact_lifecycle(CompactLifecycleEvent::Failed);
                            return ChunkCompactMode::disabled();
                        }
                    }
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    if defer_bg {
                        return ChunkCompactMode::disabled();
                    }
                    let event = self.build_spawn_event(
                        device,
                        self.format,
                        None,
                        need_lcd,
                        CompactGlyphPlan::default(),
                        false,
                    );
                    self.apply_compact_lifecycle(event);
                    return ChunkCompactMode::disabled();
                }
            }
        }

        let need_lcd = want_lcd && any_lcd_candidate;
        #[cfg(not(target_arch = "wasm32"))]
        let mut start_active_build = None;
        let mut transition_event: Option<CompactLifecycleEvent> = None;
        let mode = if let CompactGlyphState::Active(cg) = &mut self.compact_glyphs {
            if cg.failed_formats
                .has_extra(self.format, self.extra.iter().map(|&(f, _)| f))
            {
                cg.clear_chunk_usage();
                ChunkCompactMode::disabled()
            } else if !cg.try_reconcile_extra_cached(device, self.uber_key, self.format, &self.extra) {
                #[cfg(target_arch = "wasm32")]
                {
                    if !cg.reconcile_extra_formats(
                        device,
                        self.uber_key,
                        &self.bind_layout,
                        self.format,
                        &self.extra,
                    ) {
                        transition_event = Some(CompactLifecycleEvent::Failed);
                        ChunkCompactMode::disabled()
                    } else {
                        Self::finalize_chunk_compact_active(
                            cg,
                            device,
                            self.uber_key,
                            &self.bind_layout,
                            self.format,
                            &self.extra,
                            want_lcd,
                            need_lcd,
                        )
                    }
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    transition_event = Some(if defer_bg {
                        CompactLifecycleEvent::ResetToInactive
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
                            Some(job) => CompactLifecycleEvent::BuildStarted(job),
                            None => CompactLifecycleEvent::Failed,
                        }
                    });
                    ChunkCompactMode::disabled()
                }
            } else {
                #[cfg(not(target_arch = "wasm32"))]
                if need_lcd
                    && cg.lcd_needs_build(true)
                    && !cg.try_ensure_lcd_cached(device, self.uber_key, self.format)
                    && !defer_bg
                    && cg.has_all_gray_formats(self.format, &self.extra)
                {
                    let extra_formats = collect_extra_formats(self.format, &self.extra, None);
                    start_active_build = spawn_compact_glyph_build(
                        device,
                        self.uber_key,
                        &self.bind_layout,
                        self.format,
                        extra_formats,
                        true,
                        self.frame_wake.clone(),
                        CompactGlyphPlan::default(),
                    );
                }
                #[cfg(target_arch = "wasm32")]
                if need_lcd
                    && cg.lcd_needs_build(true)
                    && !cg.try_ensure_lcd_cached(device, self.uber_key, self.format)
                {
                    let _ = cg.ensure_lcd_format(
                        device,
                        self.uber_key,
                        &self.bind_layout,
                        self.format,
                    );
                }
                Self::finalize_chunk_compact_active(
                    cg,
                    device,
                    self.uber_key,
                    &self.bind_layout,
                    self.format,
                    &self.extra,
                    want_lcd,
                    need_lcd,
                )
            }
        } else {
            ChunkCompactMode::disabled()
        };
        if let Some(event) = transition_event {
            self.apply_compact_lifecycle(event);
            return ChunkCompactMode::disabled();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(job) = start_active_build {
            self.apply_compact_lifecycle(CompactLifecycleEvent::FormatBuildStarted(job));
        }
        mode
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize_chunk_compact_active(
        cg: &mut CompactGlyphGpu,
        device: &rune_gpu::Device,
        uber_key: crate::pipelines::cache::UberKey,
        uber_bgl: &rune_gpu::BindGroupLayout,
        primary: rune_gpu::TextureFormat,
        extra: &[(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)],
        want_lcd: bool,
        need_lcd: bool,
    ) -> ChunkCompactMode {
        let mut allow_lcd = want_lcd
            && cg.can_draw_lcd(primary)
            && !cg.failed_formats.has_lcd_gray(primary, extra.iter().map(|&(f, _)| f));
        if allow_lcd && need_lcd {
            for &(fmt, _) in extra {
                if fmt != primary {
                    if cg.ensure_lcd_gray_fallback(device, uber_key, uber_bgl, fmt) {
                        cg.failed_formats.clear_lcd_gray(fmt);
                    } else {
                        cg.failed_formats.record_lcd_gray(fmt);
                        cg.sync_gauge();
                        allow_lcd = false;
                        break;
                    }
                }
            }
        }
        ChunkCompactMode::from_gpu(cg, allow_lcd)
    }
}

#[cfg(any(feature = "uber-shaders", test))]
mod draw_ops {
    use std::ops::Range;

    use super::super::CompactGlyphRun;
    use crate::draw::chunks::{
        ChunkCull, ResolvedSpatial, emit_culled_batch_runs, for_each_visible_span,
    };
    use crate::draw::runs::{RunKind, RunPipeline, SpanRunPolicy};
    use crate::upload::chunks::LocalBounds;
    use crate::upload::chunks::compact::MIXED_SPATIAL_ID;
    use crate::{SpatialNode, variant};

    /// One painter-order draw operation emitted for a batch span inside a cached chunk.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) enum ChunkDrawOp {
        /// Draw from `ChunkArena::buffer` at `slot.offset + wide_range` (packed non-compacted space),
        /// using `pipe_slot` classified against the unculled wide-segment `full_run` in `slot.kinds`.
        Wide {
            wide_range: Range<u32>,
            #[cfg_attr(not(test), allow(dead_code))]
            logical_run: Range<u32>,
            full_run: Range<u32>,
            pipe_slot: RunPipeline,
        },
        /// Draw from `CompactGlyphGpu::vertex_buffer` at `cslot.glyph_offset + compact_range` using
        /// `cslot.runs[run_idx]`'s style block, LCD flag, and `unfaded` state.
        Compact {
            run_idx: usize,
            #[cfg_attr(not(test), allow(dead_code))]
            logical_range: Range<u32>,
            compact_range: Range<u32>,
        },
    }

    /// Evaluates whether a chunk's compact glyph run can keep its SIMD32
    /// `glyph_compact*_unfaded.wgsl` pipeline under the active spatial fast-path flags.
    #[inline]
    pub(crate) fn resolve_chunk_compact_unfaded(
        run_unfaded: bool,
        unfaded_unsafe: bool,
        run_spatial_id: u16,
        uploads: &crate::upload::Uploads,
    ) -> bool {
        run_unfaded
            && (!unfaded_unsafe
                || (run_spatial_id != MIXED_SPATIAL_ID
                    && uploads.spatial_slot_allows_unfaded(run_spatial_id)))
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_wide_segment_ops(
        kinds: &[RunKind],
        seg: Range<u32>,
        skipped_before: u32,
        pinned_ready: Option<[bool; variant::PINNED_SLOTS]>,
        is_lcd_pass: bool,
        force_split: bool,
        policy: SpanRunPolicy,
        chunk_cull: ChunkCull,
        block_bounds: &[LocalBounds],
        nodes: &[SpatialNode],
        cache: &mut Option<(u16, ResolvedSpatial)>,
        emit: &mut impl FnMut(ChunkDrawOp),
    ) {
        emit_culled_batch_runs(
            kinds,
            seg,
            pinned_ready,
            is_lcd_pass,
            force_split,
            policy,
            chunk_cull,
            block_bounds,
            nodes,
            cache,
            |sub_run, full_run, pipe_slot| {
                emit(ChunkDrawOp::Wide {
                    wide_range: (sub_run.start - skipped_before)..(sub_run.end - skipped_before),
                    logical_run: sub_run,
                    full_run: full_run.clone(),
                    pipe_slot,
                });
            },
        );
    }

    /// Partitions logical batch `span` in exact painter order around sorted, disjoint, chunk-relative
    /// `runs` while preserving unculled wide-segment `full_run` classification and 64-instance
    /// sub-block spatial culling.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn for_each_chunk_draw_op(
        kinds: &[RunKind],
        span: Range<u32>,
        runs: &[CompactGlyphRun],
        pinned_ready: Option<[bool; variant::PINNED_SLOTS]>,
        is_lcd_pass: bool,
        force_split: bool,
        policy: SpanRunPolicy,
        chunk_cull: ChunkCull,
        block_bounds: &[LocalBounds],
        nodes: &[SpatialNode],
        cache: &mut Option<(u16, ResolvedSpatial)>,
        mut emit: impl FnMut(ChunkDrawOp),
    ) {
        if span.is_empty() || matches!(chunk_cull, ChunkCull::Skip) {
            return;
        }
        if runs.is_empty() {
            emit_wide_segment_ops(
                kinds,
                span,
                0,
                pinned_ready,
                is_lcd_pass,
                force_split,
                policy,
                chunk_cull,
                block_bounds,
                nodes,
                cache,
                &mut emit,
            );
            return;
        }
        let mut idx = runs.partition_point(|r| r.wide_end <= span.start);
        let mut skipped_before = if idx == 0 {
            0
        } else {
            let prev = runs[idx - 1];
            prev.compact_start + prev.len()
        };
        let mut cursor = span.start;
        while let Some(&r) = runs.get(idx)
            && r.wide_start < span.end
        {
            let o0 = cursor.max(r.wide_start);
            let o1 = span.end.min(r.wide_end);
            if o0 > cursor {
                emit_wide_segment_ops(
                    kinds,
                    cursor..o0,
                    skipped_before,
                    pinned_ready,
                    is_lcd_pass,
                    force_split,
                    policy,
                    chunk_cull,
                    block_bounds,
                    nodes,
                    cache,
                    &mut emit,
                );
            }
            if o1 > o0 {
                match chunk_cull {
                    ChunkCull::Skip => {}
                    ChunkCull::DrawAll => {
                        let c0 = r.compact_start + (o0 - r.wide_start);
                        emit(ChunkDrawOp::Compact {
                            run_idx: idx,
                            logical_range: o0..o1,
                            compact_range: c0..(c0 + (o1 - o0)),
                        });
                    }
                    ChunkCull::Blocks { single, cull } => {
                        for_each_visible_span(
                            o0..o1,
                            block_bounds,
                            single,
                            nodes,
                            cull,
                            cache,
                            |vis| {
                                let c0 = r.compact_start + (vis.start - r.wide_start);
                                let c1 = c0 + (vis.end - vis.start);
                                emit(ChunkDrawOp::Compact {
                                    run_idx: idx,
                                    logical_range: vis,
                                    compact_range: c0..c1,
                                });
                            },
                        );
                    }
                }
                cursor = o1;
            }
            skipped_before = r.compact_start + r.len();
            idx += 1;
        }
        if cursor < span.end {
            emit_wide_segment_ops(
                kinds,
                cursor..span.end,
                skipped_before,
                pinned_ready,
                is_lcd_pass,
                force_split,
                policy,
                chunk_cull,
                block_bounds,
                nodes,
                cache,
                &mut emit,
            );
        }
    }
}

#[cfg(any(feature = "uber-shaders", test))]
pub(crate) use draw_ops::{ChunkDrawOp, for_each_chunk_draw_op, resolve_chunk_compact_unfaded};
