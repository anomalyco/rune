//! Phase 1 emitted-draw and upload telemetry for the compact gray-glyph (`128 B → 24 B`)
//! measurement gate.
//!
//! Measures at the output of `emit_span_draws` (draw-weighted, after batching and occlusion
//! culling) without altering any shader ABI, vertex layout, draw call count, or pixel output.
//! When disabled (default in ordinary builds), the hot draw/upload paths execute a single relaxed
//! atomic load and perform zero per-glyph work or heap allocations.

use std::fmt::{self, Write as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use super::classify::{GlyphInstanceClass, GlyphStyleKey, classify_glyph_instance};
use super::{RunKind, RunPipeline};
use crate::{Instance, Kind};

pub use super::classify::{
    COMPACT_GLYPH_BYTES, COMPACT_MAX_STYLES, COMPACT_STYLE_ENTRY_BYTES,
    GLYPH_PACK_SAVED_BYTES_PER_GLYPH, LogicalGlyphStats, WIDE_INSTANCE_BYTES,
    classify_logical_instances,
};

const FLAG_SUBPIXEL_LCD: u8 = 1 << 0;
const FLAG_ROTATED_TRANSFORMED: u8 = 1 << 1;
const FLAG_COLOR_EMOJI: u8 = 1 << 2;
const FLAG_GRADIENT_CLIP_FADE: u8 = 1 << 3;
const FLAG_MIXED_NON_GLYPH: u8 = 1 << 4;
const FLAG_INVALID_GLYPH: u8 = 1 << 5;

/// Count of non-eligible emitted glyph draws and affected `Kind::Glyph` instances attributed to
/// one disqualification reason.
///
/// A single mixed draw with multiple disqualifiers increments each matching bucket so secondary
/// causes remain visible.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GlyphPackReasonBucket {
    /// Non-eligible emitted draws hitting this reason.
    pub draws: u64,
    /// Total `Kind::Glyph` instances inside those non-eligible draws.
    pub glyphs: u64,
}

impl GlyphPackReasonBucket {
    pub const fn new() -> Self {
        Self {
            draws: 0,
            glyphs: 0,
        }
    }

    #[inline]
    pub fn record(&mut self, glyphs: u64) {
        self.draws += 1;
        self.glyphs += glyphs;
    }

    #[inline]
    pub fn merge(&mut self, other: Self) {
        self.draws += other.draws;
        self.glyphs += other.glyphs;
    }
}

/// Breakdown of why emitted draws containing `Kind::Glyph` could not be replaced as a whole `24 B`
/// compact gray-glyph draw without splitting draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GlyphPackRejectReasons {
    /// Subpixel / dual-source LCD glyphs (`radii[0] != 0` atlas mask or `OUTLINE_MODE_RGB`).
    pub subpixel_lcd: GlyphPackReasonBucket,
    /// Rotated (`params[0] != 0`), scaled/filtered (`uv[2..4] != 0`), or non-RGB outline glyphs.
    pub rotated_transformed: GlyphPackReasonBucket,
    /// `Kind::Image` instances (color emoji, gradient-shaded text glyphs, or inline images) mixed
    /// into a draw containing `Kind::Glyph`.
    pub color_emoji: GlyphPackReasonBucket,
    /// Soft clip-fade / rounded-clip glyphs (`fade != [0; 4]`), or `Kind::Gradient` /
    /// `Kind::Radial` instances mixed into a glyph draw.
    pub gradient_clip_fade: GlyphPackReasonBucket,
    /// Any non-`Kind::Glyph` primitive mixed into the same emitted draw.
    pub mixed_with_non_glyph: GlyphPackReasonBucket,
    /// Exceeded the per-draw deduplicated uniform style-table cap (`COMPACT_MAX_STYLES == 64`).
    pub style_table_overflow: GlyphPackReasonBucket,
    /// Emitted on an ineligible pass (isolated layer target, extra format, or non-plain VS).
    pub non_plain_pass: GlyphPackReasonBucket,
    /// Negative gamma (atlas-fill), non-finite inputs, invalid UV origin, mismatched atlas page,
    /// or non-zero omitted fields (`radii[1..3]`, `border`).
    pub invalid_or_other_glyph: GlyphPackReasonBucket,
}

impl GlyphPackRejectReasons {
    pub const fn new() -> Self {
        Self {
            subpixel_lcd: GlyphPackReasonBucket::new(),
            rotated_transformed: GlyphPackReasonBucket::new(),
            color_emoji: GlyphPackReasonBucket::new(),
            gradient_clip_fade: GlyphPackReasonBucket::new(),
            mixed_with_non_glyph: GlyphPackReasonBucket::new(),
            style_table_overflow: GlyphPackReasonBucket::new(),
            non_plain_pass: GlyphPackReasonBucket::new(),
            invalid_or_other_glyph: GlyphPackReasonBucket::new(),
        }
    }

    pub fn merge(&mut self, other: &Self) {
        self.subpixel_lcd.merge(other.subpixel_lcd);
        self.rotated_transformed.merge(other.rotated_transformed);
        self.color_emoji.merge(other.color_emoji);
        self.gradient_clip_fade.merge(other.gradient_clip_fade);
        self.mixed_with_non_glyph.merge(other.mixed_with_non_glyph);
        self.style_table_overflow.merge(other.style_table_overflow);
        self.non_plain_pass.merge(other.non_plain_pass);
        self.invalid_or_other_glyph
            .merge(other.invalid_or_other_glyph);
    }
}

/// Emitted-draw and upload telemetry for the Phase 1 compact gray-glyph (`128 B → 24 B`)
/// measurement gate.
///
/// Emitted totals are measured at the output of `emit_span_draws` (draw-weighted, right before
/// `pass.draw`) so whole-draw eligibility accurately reflects what can be replaced without
/// splitting mixed spans into extra draw calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GlyphPackStats {
    // -- Logical (pre-cull) painter input counts --
    /// Logical (pre-cull) counts recorded during `prepare` when telemetry is active.
    pub logical: LogicalGlyphStats,

    // -- Emitted (draw-weighted) totals --
    /// Total logical draw segments recorded in `draw_instances` (before post-hoist contiguous GPU draw coalescing).
    pub emitted_draws: u64,
    /// Total emitted instances across all draws (draw-weighted).
    pub emitted_instances: u64,
    /// Total emitted `Kind::Glyph` instances across all draws (draw-weighted).
    pub emitted_glyph_instances: u64,
    /// Emitted `Kind::Glyph` instances that individually satisfy the `24 B` gray-mask predicate
    /// (including glyphs trapped inside mixed/ineligible draws).
    pub eligible_gray_glyph_instances: u64,

    // -- Whole-draw eligibility (zero extra draws) --
    /// Emitted draws where the entire draw is replaceable by one `24 B` compact gray-glyph draw.
    pub eligible_whole_draw_runs: u64,
    /// Total glyph instances inside `eligible_whole_draw_runs`.
    pub eligible_whole_draw_glyphs: u64,
    /// Subset of `eligible_whole_draw_runs` on `PinnedGlyph` or `PinnedGlyphAtlas`.
    pub eligible_pinned_glyph_runs: u64,
    /// Subset of `eligible_whole_draw_glyphs` on `PinnedGlyph` or `PinnedGlyphAtlas`.
    pub eligible_pinned_glyphs: u64,
    /// Total deduplicated `64 B` style-table entries required across `eligible_whole_draw_runs`.
    pub compact_style_entries: u64,
    /// Run-length histogram of `eligible_whole_draw_runs`:
    /// `[1, 2..=4, 5..=8, 9..=16, 17..=32, 33..=64, 65..=256, 257+]`.
    pub eligible_run_len_histogram: [u64; 8],

    // -- Non-eligible glyph draws (draws containing >= 1 `Kind::Glyph` that cannot pack) --
    /// Emitted draws containing at least one `Kind::Glyph` that are not whole-draw eligible.
    pub non_eligible_glyph_draws: u64,
    /// Total `Kind::Glyph` instances inside `non_eligible_glyph_draws`.
    pub non_eligible_glyph_instances: u64,
    /// Disqualification reason buckets for `non_eligible_glyph_draws`.
    pub reject_reasons: GlyphPackRejectReasons,
    // -- Shadow-absent emitted draws (`Baseline::Hashes` / `Baseline::Empty`) --
    /// Emitted draws skipped by classification because no CPU `Instance` shadow was retained.
    pub unmeasured_shadow_absent_draws: u64,
    /// Total emitted instances inside `unmeasured_shadow_absent_draws`.
    pub unmeasured_shadow_absent_instances: u64,
    /// Emitted `Kind::Glyph` instances (from `RunKind`) inside `unmeasured_shadow_absent_draws`.
    pub unmeasured_shadow_absent_glyphs: u64,

    // -- Planner split & bind telemetry --
    /// Visible spans split into per-pipeline runs by `emit_span_draws`.
    pub split_spans: u64,
    /// Visible spans drawn unsplit on the fallback pipeline.
    pub unsplit_spans: u64,
    /// `pass.set_pipeline` calls inside `draw_instances`.
    pub pipeline_binds: u64,
    /// `pass.set_bind_group` calls inside `draw_instances`.
    pub bind_group_binds: u64,
    /// `pass.set_vertex_buffer` calls inside `draw_instances`.
    pub vertex_buffer_binds: u64,

    // -- Emitted byte comparison (128 B wide vs hypothetical 24 B compact) --
    /// Wide bytes for all emitted instances (`emitted_instances * 128`).
    pub current_emitted_instance_bytes: u64,
    /// Wide bytes for all emitted glyph instances (`emitted_glyph_instances * 128`).
    pub current_emitted_glyph_bytes: u64,
    /// Hypothetical glyph vertex bytes if eligible whole draws use `24 B`/glyph and non-eligible
    /// glyph draws stay `128 B`/glyph.
    pub hypothetical_compact_glyph_bytes: u64,
    /// Style-table uniform bytes for eligible whole draws (`compact_style_entries * 64`).
    pub hypothetical_style_table_bytes: u64,
    /// Gross vertex-byte reduction (`eligible_whole_draw_glyphs * 104`).
    pub gross_glyph_bytes_saved: u64,

    // -- Actual GPU instance upload traffic & capacities (from `upload.rs`) --
    /// Actual wide `128 B` instance-buffer writes staged to `Renderer::instances` (excluding
    /// skipped compact runs, including compact-exit repairs and 1:1 image promotion splits; zero
    /// on unchanged or pure-compact frames).
    pub actual_upload_spans: u64,
    /// Actual wide `128 B` instances staged to `Renderer::instances` (excluding skipped compact
    /// runs, including compact-exit repairs).
    pub actual_upload_instances: u64,
    /// Actual wide bytes staged to `Renderer::instances` (`actual_upload_instances * 128`).
    pub actual_upload_bytes: u64,
    /// Peak observed CPU shadow `Uploads::instances` capacity in bytes.
    pub cpu_instances_cap_bytes: u64,
    /// Peak observed GPU `Renderer::instances` vertex buffer capacity in bytes.
    pub gpu_instances_cap_bytes: u64,
    /// Staging direct writes observed across tracked instance uploads.
    pub staging_direct_writes: u64,
    /// Staging non-direct writes observed across tracked instance uploads.
    pub staging_staged_writes: u64,

    // -- Actual Phase 2 compact gray-glyph draws & uploads --
    /// Logical compact `24 B` glyph segments dispatched via `vs_glyph_compact` (adjacent hoisted contiguous segments may coalesce into fewer physical GPU `draw` calls).
    pub compact_drawn_runs: u64,
    /// Total gray-glyph instances drawn through the `24 B` compact GPU stream.
    pub compact_drawn_glyphs: u64,
    /// Actual `24 B` compact glyph records written to the compact GPU vertex buffer.
    pub compact_upload_glyphs: u64,
    /// Actual bytes written to the compact GPU glyph vertex buffer (`compact_upload_glyphs * 24`).
    pub compact_upload_bytes: u64,
    /// Actual bytes written to the compact GPU style uniform buffer (`styles * 64`).
    pub compact_style_upload_bytes: u64,
}

#[inline]
fn run_len_bucket(len: u64) -> usize {
    match len {
        0 | 1 => 0,
        2..=4 => 1,
        5..=8 => 2,
        9..=16 => 3,
        17..=32 => 4,
        33..=64 => 5,
        65..=256 => 6,
        _ => 7,
    }
}

impl GlyphPackStats {
    pub const fn new() -> Self {
        Self {
            logical: LogicalGlyphStats::new(),
            emitted_draws: 0,
            emitted_instances: 0,
            emitted_glyph_instances: 0,
            eligible_gray_glyph_instances: 0,
            eligible_whole_draw_runs: 0,
            eligible_whole_draw_glyphs: 0,
            eligible_pinned_glyph_runs: 0,
            eligible_pinned_glyphs: 0,
            compact_style_entries: 0,
            eligible_run_len_histogram: [0; 8],
            non_eligible_glyph_draws: 0,
            non_eligible_glyph_instances: 0,
            reject_reasons: GlyphPackRejectReasons::new(),
            unmeasured_shadow_absent_draws: 0,
            unmeasured_shadow_absent_instances: 0,
            unmeasured_shadow_absent_glyphs: 0,
            split_spans: 0,
            unsplit_spans: 0,
            pipeline_binds: 0,
            bind_group_binds: 0,
            vertex_buffer_binds: 0,
            current_emitted_instance_bytes: 0,
            current_emitted_glyph_bytes: 0,
            hypothetical_compact_glyph_bytes: 0,
            hypothetical_style_table_bytes: 0,
            gross_glyph_bytes_saved: 0,
            actual_upload_spans: 0,
            actual_upload_instances: 0,
            actual_upload_bytes: 0,
            cpu_instances_cap_bytes: 0,
            gpu_instances_cap_bytes: 0,
            staging_direct_writes: 0,
            staging_staged_writes: 0,
            compact_drawn_runs: 0,
            compact_drawn_glyphs: 0,
            compact_upload_glyphs: 0,
            compact_upload_bytes: 0,
            compact_style_upload_bytes: 0,
        }
    }

    /// Whole-draw eligible glyph percentage (`100 * eligible_whole_draw_glyphs /
    /// emitted_glyph_instances`), or `None` when no glyphs were emitted.
    pub fn eligible_glyph_pct(&self) -> Option<f64> {
        if self.emitted_glyph_instances == 0 {
            return None;
        }
        Some(100.0 * self.eligible_whole_draw_glyphs as f64 / self.emitted_glyph_instances as f64)
    }

    /// Hypothetical net glyph bytes including deduplicated `64 B` uniform style-table entries.
    pub const fn hypothetical_net_glyph_bytes(&self) -> u64 {
        self.hypothetical_compact_glyph_bytes
            .saturating_add(self.hypothetical_style_table_bytes)
    }

    /// Hypothetical fixed `4 KiB` uniform block bytes if every eligible draw binds a full
    /// `COMPACT_MAX_STYLES × 64 B` block.
    pub const fn hypothetical_fixed_block_style_bytes(&self) -> u64 {
        self.eligible_whole_draw_runs
            .saturating_mul(COMPACT_MAX_STYLES as u64 * COMPACT_STYLE_ENTRY_BYTES)
    }

    /// Net glyph byte savings after subtracting packed `64 B` uniform style-table bytes.
    pub const fn net_glyph_bytes_saved(&self) -> u64 {
        self.current_emitted_glyph_bytes
            .saturating_sub(self.hypothetical_net_glyph_bytes())
    }

    /// Classifies and records one emitted draw `(run, slot)` right before `pass.draw(0..4, run)`.
    ///
    /// Performs zero heap allocations: deduplicates up to `COMPACT_MAX_STYLES` unique styles in a
    /// stack array with an `O(1)` consecutive-glyph fast hit.
    pub fn record_emitted_draw(
        &mut self,
        instances: &[Instance],
        run: std::ops::Range<u32>,
        slot: RunPipeline,
        eligible_window_pass: bool,
        expected_page: u32,
    ) {
        let len = run.len() as u64;
        if len == 0 {
            return;
        }
        self.emitted_draws += 1;
        self.emitted_instances += len;
        self.current_emitted_instance_bytes += len * WIDE_INSTANCE_BYTES;

        let start = run.start as usize;
        let end = run.end as usize;
        let in_bounds = start.min(instances.len())..end.min(instances.len());

        let mut draw_glyphs = 0u64;
        let mut draw_eligible_gray = 0u64;
        let mut draw_eligible_lcd = 0u64;
        let mut flags = 0u8;
        let mut styles = [GlyphStyleKey::ZERO; COMPACT_MAX_STYLES];
        let mut style_count = 0usize;
        let mut style_overflow = false;

        let mut push_style = |key: GlyphStyleKey| {
            if !style_overflow {
                if style_count > 0 && styles[style_count - 1] == key {
                    // Common fast path: adjacent glyphs share fill, clip, fade, and gamma.
                } else if !styles[..style_count].contains(&key) {
                    if style_count < COMPACT_MAX_STYLES {
                        styles[style_count] = key;
                        style_count += 1;
                    } else {
                        style_overflow = true;
                    }
                }
            }
        };

        for inst in &instances[in_bounds] {
            match classify_glyph_instance(inst, Some(expected_page)) {
                GlyphInstanceClass::EligibleGrayGlyph(key) => {
                    draw_glyphs += 1;
                    draw_eligible_gray += 1;
                    push_style(key);
                }
                GlyphInstanceClass::EligibleLcdGlyph(key) => {
                    draw_glyphs += 1;
                    if slot == RunPipeline::Lcd {
                        draw_eligible_lcd += 1;
                        push_style(key);
                    } else {
                        flags |= FLAG_SUBPIXEL_LCD;
                    }
                }
                GlyphInstanceClass::SubpixelLcd => {
                    draw_glyphs += 1;
                    flags |= FLAG_SUBPIXEL_LCD;
                }
                GlyphInstanceClass::RotatedOrTransformed => {
                    draw_glyphs += 1;
                    flags |= FLAG_ROTATED_TRANSFORMED;
                }
                GlyphInstanceClass::ClipFade => {
                    draw_glyphs += 1;
                    flags |= FLAG_GRADIENT_CLIP_FADE;
                }
                GlyphInstanceClass::InvalidOrOtherGlyph => {
                    draw_glyphs += 1;
                    flags |= FLAG_INVALID_GLYPH;
                }
                GlyphInstanceClass::NonGlyph(kind) => {
                    flags |= FLAG_MIXED_NON_GLYPH;
                    if kind == Some(Kind::Image) {
                        flags |= FLAG_COLOR_EMOJI;
                    } else if matches!(kind, Some(Kind::Gradient | Kind::Radial)) {
                        flags |= FLAG_GRADIENT_CLIP_FADE;
                    }
                }
            }
        }
        if draw_eligible_gray > 0 && draw_eligible_lcd > 0 {
            flags |= FLAG_SUBPIXEL_LCD;
        }
        if end > instances.len() {
            flags |= FLAG_MIXED_NON_GLYPH;
        }

        if draw_glyphs == 0 {
            return;
        }

        self.emitted_glyph_instances += draw_glyphs;
        self.eligible_gray_glyph_instances += draw_eligible_gray;
        self.current_emitted_glyph_bytes += draw_glyphs * WIDE_INSTANCE_BYTES;

        let whole_draw_eligible =
            eligible_window_pass && flags == 0 && !style_overflow && draw_glyphs == len;
        if whole_draw_eligible {
            self.eligible_whole_draw_runs += 1;
            self.eligible_whole_draw_glyphs += draw_glyphs;
            if matches!(
                slot,
                RunPipeline::PinnedGlyph | RunPipeline::PinnedGlyphAtlas | RunPipeline::Lcd
            ) {
                self.eligible_pinned_glyph_runs += 1;
                self.eligible_pinned_glyphs += draw_glyphs;
            }
            let styles_u64 = style_count as u64;
            self.compact_style_entries += styles_u64;
            self.eligible_run_len_histogram[run_len_bucket(draw_glyphs)] += 1;
            self.hypothetical_compact_glyph_bytes += draw_glyphs * COMPACT_GLYPH_BYTES;
            self.hypothetical_style_table_bytes += styles_u64 * COMPACT_STYLE_ENTRY_BYTES;
            self.gross_glyph_bytes_saved += draw_glyphs * GLYPH_PACK_SAVED_BYTES_PER_GLYPH;
        } else {
            self.non_eligible_glyph_draws += 1;
            self.non_eligible_glyph_instances += draw_glyphs;
            self.hypothetical_compact_glyph_bytes += draw_glyphs * WIDE_INSTANCE_BYTES;
            let r = &mut self.reject_reasons;
            for (cond, bucket) in [
                ((flags & FLAG_SUBPIXEL_LCD) != 0, &mut r.subpixel_lcd),
                (
                    (flags & FLAG_ROTATED_TRANSFORMED) != 0,
                    &mut r.rotated_transformed,
                ),
                ((flags & FLAG_COLOR_EMOJI) != 0, &mut r.color_emoji),
                (
                    (flags & FLAG_GRADIENT_CLIP_FADE) != 0,
                    &mut r.gradient_clip_fade,
                ),
                (
                    (flags & FLAG_MIXED_NON_GLYPH) != 0,
                    &mut r.mixed_with_non_glyph,
                ),
                (style_overflow, &mut r.style_table_overflow),
                (!eligible_window_pass, &mut r.non_plain_pass),
                (
                    (flags & FLAG_INVALID_GLYPH) != 0,
                    &mut r.invalid_or_other_glyph,
                ),
            ] {
                if cond {
                    bucket.record(draw_glyphs);
                }
            }
        }
    }

    /// Records one emitted draw when `Uploads::baseline` holds `Hashes` or `Empty` (no CPU
    /// `Instance` shadow available), without misclassifying its glyphs as eligible or mixed.
    pub fn record_shadow_absent_draw(
        &mut self,
        kinds: &[RunKind],
        run: std::ops::Range<u32>,
    ) {
        let len = run.len() as u64;
        if len == 0 {
            return;
        }
        self.emitted_draws += 1;
        self.emitted_instances += len;
        self.current_emitted_instance_bytes += len * WIDE_INSTANCE_BYTES;
        self.unmeasured_shadow_absent_draws += 1;
        self.unmeasured_shadow_absent_instances += len;
        let slice = &kinds
            [run.start.min(kinds.len() as u32) as usize..run.end.min(kinds.len() as u32) as usize];
        self.unmeasured_shadow_absent_glyphs += slice
            .iter()
            .filter(|k| {
                matches!(
                    k,
                    RunKind::AtlasGlyph
                        | RunKind::OutlineGlyph
                        | RunKind::LcdGlyph
                        | RunKind::LcdOutlineGlyph
                )
            })
            .count() as u64;
    }

    /// Merges another [`GlyphPackStats`] snapshot into `self`.
    pub fn merge(&mut self, o: &Self) {
        self.logical.merge(o.logical);
        self.reject_reasons.merge(&o.reject_reasons);
        for (d, s) in self
            .eligible_run_len_histogram
            .iter_mut()
            .zip(o.eligible_run_len_histogram)
        {
            *d += s;
        }
        macro_rules! add {
            ($($f:ident),+ $(,)?) => { $(self.$f += o.$f;)+ };
        }
        add!(
            emitted_draws,
            emitted_instances,
            emitted_glyph_instances,
            eligible_gray_glyph_instances,
            eligible_whole_draw_runs,
            eligible_whole_draw_glyphs,
            eligible_pinned_glyph_runs,
            eligible_pinned_glyphs,
            compact_style_entries,
            non_eligible_glyph_draws,
            non_eligible_glyph_instances,
            unmeasured_shadow_absent_draws,
            unmeasured_shadow_absent_instances,
            unmeasured_shadow_absent_glyphs,
            split_spans,
            unsplit_spans,
            pipeline_binds,
            bind_group_binds,
            vertex_buffer_binds,
            current_emitted_instance_bytes,
            current_emitted_glyph_bytes,
            hypothetical_compact_glyph_bytes,
            hypothetical_style_table_bytes,
            gross_glyph_bytes_saved,
            actual_upload_spans,
            actual_upload_instances,
            actual_upload_bytes,
            staging_direct_writes,
            staging_staged_writes,
            compact_drawn_runs,
            compact_drawn_glyphs,
            compact_upload_glyphs,
            compact_upload_bytes,
            compact_style_upload_bytes,
        );
        self.cpu_instances_cap_bytes = self.cpu_instances_cap_bytes.max(o.cpu_instances_cap_bytes);
        self.gpu_instances_cap_bytes = self.gpu_instances_cap_bytes.max(o.gpu_instances_cap_bytes);
    }

    /// Formats a single-line telemetry summary suitable for `frame-profile` logs.
    pub fn format_summary(&self) -> String {
        struct FmtPct(Option<f64>);
        impl fmt::Display for FmtPct {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self.0 {
                    Some(p) => write!(f, "{p:.1}%"),
                    None => f.write_str("n/a"),
                }
            }
        }
        struct FmtBucket(GlyphPackReasonBucket);
        impl fmt::Display for FmtBucket {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}/{}", self.0.draws, self.0.glyphs)
            }
        }
        let pct = FmtPct(self.eligible_glyph_pct());
        let r = &self.reject_reasons;
        let (d, i, g, ge) = (
            self.emitted_draws,
            self.emitted_instances,
            self.emitted_glyph_instances,
            self.eligible_gray_glyph_instances,
        );
        let (wr, wg, nd, ng) = (
            self.eligible_whole_draw_runs,
            self.eligible_whole_draw_glyphs,
            self.non_eligible_glyph_draws,
            self.non_eligible_glyph_instances,
        );
        let (ud, ug) = (
            self.unmeasured_shadow_absent_draws,
            self.unmeasured_shadow_absent_glyphs,
        );
        let (cb, hb, sb, gs, ns) = (
            self.current_emitted_glyph_bytes,
            self.hypothetical_compact_glyph_bytes,
            self.hypothetical_style_table_bytes,
            self.gross_glyph_bytes_saved,
            self.net_glyph_bytes_saved(),
        );
        let (sp, un, pb, bg, vb) = (
            self.split_spans,
            self.unsplit_spans,
            self.pipeline_binds,
            self.bind_group_binds,
            self.vertex_buffer_binds,
        );
        let (us, ub, cc, gc) = (
            self.actual_upload_spans,
            self.actual_upload_bytes,
            self.cpu_instances_cap_bytes,
            self.gpu_instances_cap_bytes,
        );
        let (cr, cg, cub, csb) = (
            self.compact_drawn_runs,
            self.compact_drawn_glyphs,
            self.compact_upload_bytes,
            self.compact_style_upload_bytes,
        );
        let mut out = String::with_capacity(320);
        write!(
            out,
            "draws={d} inst={i} glyphs={g} gray_elig={ge} whole_runs={wr}/{wg} ({pct}) \
             non_elig={nd}/{ng} [lcd={} rot={} emoji={} fade={} mixed={} style_ovf={} pass={} other={}] \
             unmeasured={ud}/{ug} bytes={cb}B->{hb}B+{sb}B(style) save={gs}B(gross)/{ns}B(net) \
             compact={cr}/{cg}/up:{cub}B+{csb}B \
             spans=split:{sp}/unsplit:{un} binds=pipe:{pb}/bg:{bg}/vb:{vb} \
             upload={us}spans/{ub}B cap=cpu:{cc}B/gpu:{gc}B",
            FmtBucket(r.subpixel_lcd),
            FmtBucket(r.rotated_transformed),
            FmtBucket(r.color_emoji),
            FmtBucket(r.gradient_clip_fade),
            FmtBucket(r.mixed_with_non_glyph),
            FmtBucket(r.style_table_overflow),
            FmtBucket(r.non_plain_pass),
            FmtBucket(r.invalid_or_other_glyph),
        )
        .ok();
        out
    }
}

/// Per-renderer telemetry holder gated by a single relaxed atomic flag so disabled renderers
/// never acquire locks or inspect instance slices.
pub struct GlyphPackRecorder {
    enabled: AtomicBool,
    stats: Mutex<GlyphPackStats>,
}

impl Default for GlyphPackRecorder {
    fn default() -> Self {
        #[cfg(feature = "frame-profile")]
        let enabled = crate::glyph_pack_env_enabled();
        #[cfg(not(feature = "frame-profile"))]
        let enabled = false;
        Self {
            enabled: AtomicBool::new(enabled),
            stats: Mutex::new(GlyphPackStats::new()),
        }
    }
}

impl GlyphPackRecorder {
    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn merge(&self, local: &GlyphPackStats) {
        let mut guard = self.stats.lock().unwrap_or_else(PoisonError::into_inner);
        guard.merge(local);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_upload(
        &self,
        before: rune_staging::Stats,
        after: rune_staging::Stats,
        instances: &[Instance],
        uploaded_spans: u64,
        uploaded_instances: u64,
        cpu_cap_bytes: u64,
        gpu_cap_bytes: u64,
        compact_upload_glyphs: u64,
        compact_style_upload_bytes: u64,
    ) {
        let direct = after.direct.saturating_sub(before.direct);
        let staged = after
            .writes
            .saturating_sub(before.writes)
            .saturating_sub(direct);
        let mut local = GlyphPackStats::new();
        local.logical = classify_logical_instances(instances);
        local.actual_upload_spans = uploaded_spans;
        local.actual_upload_instances = uploaded_instances;
        local.actual_upload_bytes = uploaded_instances * WIDE_INSTANCE_BYTES;
        local.cpu_instances_cap_bytes = cpu_cap_bytes;
        local.gpu_instances_cap_bytes = gpu_cap_bytes;
        local.staging_direct_writes = direct;
        local.staging_staged_writes = staged;
        local.compact_upload_glyphs = compact_upload_glyphs;
        local.compact_upload_bytes = compact_upload_glyphs * COMPACT_GLYPH_BYTES;
        local.compact_style_upload_bytes = compact_style_upload_bytes;
        self.merge(&local);
        #[cfg(feature = "frame-profile")]
        crate::record_glyph_pack_report(&local);
    }

    pub fn snapshot(&self) -> GlyphPackStats {
        *self.stats.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn take(&self) -> GlyphPackStats {
        let mut guard = self.stats.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *guard)
    }

    pub fn reset(&self) {
        let mut guard = self.stats.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = GlyphPackStats::new();
    }
}
