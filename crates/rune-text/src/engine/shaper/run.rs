//! Outlined cold HarfRust (`rune-font`), deferred ASCII table build, segmented ASCII, and browser
//! platform-face shaping fallback for [`Shaper::shape_single_run`].

#![forbid(unsafe_code)]

use std::ops::Range;
use std::str::FromStr;
use std::sync::Arc;

use rune_font::{
    BufferClusterLevel, Direction, Feature, FontRef, Language as FontLanguage, ShapeOptions,
    ShapePlan, ShaperData, ShaperInstance, Tag,
};

use crate::fonts::locale::{Language, Script};

use super::super::analyze::Analysis;
use super::super::ascii_table::{AsciiShapeTable, PUNCT_VIRTUAL_MASK, SegmentPlan};
use super::super::shaped::ShapedParagraphBuilder;
use super::super::spans::{FlattenedSpans, SpanInput};
use super::super::BidiLevel;
use super::cache::{AsciiHotKeyRef, DataKey, InstanceKeyRef, LookupKey, PlanKeyRef, resolve_metrics_in};
use super::cluster_map::{emit_ascii_run_with_hint, emit_segmented_ascii_run, emit_shaped_run};
use super::emit_punct::{CharFlags, RunStyles};
use super::face_select::CachedFace;
use super::{AsciiTableState, Shaper, segmented};

/// Variation-invariant key for [`ShapePlan`]: `ShapePlan::for_shaper` depends on axis coordinates
/// solely through resolved `GSUB`/`GPOS` `FeatureVariations` indices, so weights/optical sizes
/// matching the same variation record share one compiled plan and its lazy digests/LUTs.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct ShapePlanKey {
    blob_id: u64,
    index: u32,
    gsub_var: Option<u32>,
    gpos_var: Option<u32>,
    dir: u8,
    script: [u8; 4],
    lang: Option<String>,
    features: Vec<([u8; 4], u32)>,
}

impl ShapePlanKey {
    pub(super) fn heap_bytes(&self) -> usize {
        self.lang.as_ref().map_or(0, String::capacity)
            + self.features.capacity() * std::mem::size_of::<([u8; 4], u32)>()
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ShapePlanKeyRef<'a> {
    blob_id: u64,
    index: u32,
    gsub_var: Option<u32>,
    gpos_var: Option<u32>,
    dir: u8,
    script: [u8; 4],
    lang: Option<&'a str>,
    features: &'a [Feature],
}

impl<'a> ShapePlanKeyRef<'a> {
    #[inline]
    pub(super) const fn from_plan(plan: PlanKeyRef<'a>, instance: &ShaperInstance) -> Self {
        Self {
            blob_id: plan.instance.blob_id,
            index: plan.instance.index,
            gsub_var: instance.gsub_feature_variations_index(),
            gpos_var: instance.gpos_feature_variations_index(),
            dir: plan.dir,
            script: plan.script,
            lang: plan.lang,
            features: plan.features,
        }
    }
}

impl LookupKey<ShapePlanKey> for ShapePlanKeyRef<'_> {
    #[inline]
    fn matches(self, stored: &ShapePlanKey) -> bool {
        self.dir == stored.dir
            && self.script == stored.script
            && self.gsub_var == stored.gsub_var
            && self.gpos_var == stored.gpos_var
            && self.blob_id == stored.blob_id
            && self.index == stored.index
            && self.lang == stored.lang.as_deref()
            && self.features.len() == stored.features.len()
            && self
                .features
                .iter()
                .zip(stored.features.iter())
                .all(|(f, &(st, sv))| f.tag.to_bytes() == st && f.value == sv)
    }

    fn to_owned_key(self) -> ShapePlanKey {
        #[cfg(test)]
        super::cache::test_counters::note_plan_owned();
        ShapePlanKey {
            blob_id: self.blob_id,
            index: self.index,
            gsub_var: self.gsub_var,
            gpos_var: self.gpos_var,
            dir: self.dir,
            script: self.script,
            lang: self.lang.map(str::to_owned),
            features: self.features.iter().map(|f| (f.tag.to_bytes(), f.value)).collect(),
        }
    }
}

pub(super) struct RunContext<'a, 'b, 'c, 'd> {
    pub(super) text: &'a str,
    pub(super) analysis: &'a Analysis,
    pub(super) flattened: &'a FlattenedSpans<'b, 'c>,
    pub(super) style: &'a SpanInput<'d>,
    pub(super) run_style_idx: u32,
    pub(super) byte_range: Range<usize>,
    pub(super) char_range: Range<usize>,
    pub(super) script: Script,
    pub(super) hb_script: Tag,
    pub(super) direction: Direction,
    pub(super) bidi_level: BidiLevel,
    pub(super) is_latn: bool,
    pub(super) is_emoji: bool,
    pub(super) face_id: u32,
    pub(super) face_index: u32,
    pub(super) whole_text: bool,
    pub(super) single_style: bool,
    pub(super) run_ascii_mask: Option<u128>,
    pub(super) hot_key: Option<AsciiHotKeyRef<'a>>,
    pub(super) inst_key: InstanceKeyRef<'a>,
    pub(super) selected: &'a CachedFace,
    pub(super) allow_segmented_ascii: bool,
    pub(super) require_ascii_table: bool,
    pub(super) build_ascii: bool,
    pub(super) ensure_punct: bool,
}

impl Shaper {
    #[inline(never)]
    pub(super) fn shape_single_run_cold(
        &mut self,
        ctx: &RunContext<'_, '_, '_, '_>,
        mut seg_plan: Option<SegmentPlan>,
        builder: &mut ShapedParagraphBuilder,
        grew: &mut bool,
    ) -> bool {
        let blob = ctx.selected.as_ref(self.face_buckets.first_face()).face.blob();
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
        if cfg!(feature = "web-platform-text") || crate::fonts::platform_face::is_blob(blob.id()) {
            let (_, metrics, _) = resolve_metrics_in(
                &mut self.metrics_cache, &mut self.ascii_hot, blob, ctx.face_index,
                ctx.style.font_size, &[], grew,
            );
            let metrics_index = builder.intern_metrics(metrics);
            if ctx.require_ascii_table { return false; }
            emit_platform_run(builder, ctx, metrics_index);
            return true;
        }
        let Ok(font_ref) = FontRef::from_index(blob.data(), ctx.face_index) else {
            return !ctx.require_ascii_table;
        };
        let hb_lang = ctx.style.locale.and_then(|l| FontLanguage::from_str(l.as_str()).ok());
        let plan_key = PlanKeyRef {
            instance: ctx.inst_key,
            dir: u8::from(ctx.bidi_level.is_rtl()),
            script: ctx.script.to_bytes(),
            lang: ctx.style.locale.as_ref().map(Language::as_str),
            features: &self.features_scratch,
        };
        let (shaper_data, d_new) = self.data_cache.get_or_insert_with(
            DataKey { blob_id: blob.id(), index: ctx.face_index },
            || ShaperData::new(&font_ref),
        );
        *grew |= d_new;
        let (instance, i_new) = self.instance_cache.get_or_insert_with(ctx.inst_key, || {
            ShaperInstance::from_coords(&font_ref, ctx.inst_key.coords)
        });
        *grew |= i_new;
        let shape_plan_key = ShapePlanKeyRef::from_plan(plan_key, instance);
        let harf_shaper = shaper_data.shaper(&font_ref).instance(Some(instance)).build();
        let Ok((plan, p_new)) = self.plan_cache.try_get_or_insert_with(shape_plan_key, || {
            #[cfg(test)]
            super::note_plan_compile();
            ShapePlan::for_shaper(&harf_shaper, ctx.direction, Some(ctx.hb_script), hb_lang.as_ref(), &self.features_scratch)
        }) else {
            return !ctx.require_ascii_table;
        };
        *grew |= p_new;

        let mut buffer = self.buffer.take().unwrap_or_default();
        if ctx.build_ascii {
            let include_punct = ctx.run_ascii_mask.is_some_and(|m| (m & PUNCT_VIRTUAL_MASK) != 0);
            let (built, returned) = AsciiShapeTable::build_deferred(
                blob.data(), ctx.face_index, &harf_shaper, plan, hb_lang.as_ref(),
                &self.features_scratch, include_punct, Some((blob.id(), &mut self.face_audit_cache)), buffer,
            );
            buffer = returned;
            if self.ascii_cache.insert(
                plan_key,
                built.map_or(AsciiTableState::Ineligible, |(t, seed)| AsciiTableState::Ready(Arc::from(t), seed)),
            ) { self.ascii_hot.clear(); }
            *grew = true;
        } else if ctx.ensure_punct
            && let Some(AsciiTableState::Ready(table, punct_seed)) = self.ascii_cache.get_mut(plan_key)
            && let Some(seed) = punct_seed.take()
        {
            table.ensure_punct(
                &font_ref, ctx.face_index, &harf_shaper, plan, hb_lang.as_ref(),
                &self.features_scratch, &seed, Some((blob.id(), &mut self.face_audit_cache)), &mut buffer,
            );
            self.ascii_cache.mark_dirty();
            *grew = true;
        }
        if ctx.build_ascii || ctx.ensure_punct {
            if let Some(used_mask) = ctx.run_ascii_mask {
                if let Some((ascii_slot, AsciiTableState::Ready(t, _))) = self.ascii_cache.get_mut_with_slot(plan_key) {
                    if t.can_shape_or_punct_in_context(
                        ctx.text.as_bytes(), ctx.byte_range.clone(), used_mask,
                        ctx.analysis.is_plain_ascii, ctx.analysis.is_plain_ascii_or_ui_punct,
                        ctx.whole_text || ctx.require_ascii_table,
                    ) {
                        let (metrics_slot, metrics, upem) = resolve_metrics_in(
                            &mut self.metrics_cache, &mut self.ascii_hot, blob, ctx.face_index,
                            ctx.style.font_size, t.normalized_coords(), grew,
                        );
                        if let Some(hk) = &ctx.hot_key { self.ascii_hot.insert(hk, ascii_slot, metrics_slot); }
                        if self.capture_last_ascii_table { self.last_ascii_table = Some((Arc::clone(t), ctx.style.font_size / upem)); }
                        if ctx.whole_text && ctx.analysis.is_plain_ascii && !ctx.bidi_level.is_rtl() && ctx.is_latn && !ctx.require_ascii_table {
                            self.last_certified_ascii_table = t.id();
                        }
                        let metrics_index = builder.intern_metrics(metrics);
                        emit_ascii_run_with_hint(
                            builder, ctx.text, ctx.byte_range.clone(), ctx.char_range.clone(),
                            CharFlags::Info(ctx.analysis.char_info()),
                            RunStyles::from_slice(ctx.flattened.char_style_indices), ctx.style,
                            ctx.run_style_idx, ctx.face_id, metrics_index, upem, ctx.bidi_level, t,
                            used_mask, ctx.single_style,
                        );
                        self.ascii_hits += 1;
                        self.buffer = Some(buffer);
                        return true;
                    }
                    if ctx.allow_segmented_ascii && ctx.byte_range.len() == ctx.char_range.len() {
                        seg_plan = t.plan_segments_in_context(
                            ctx.text.as_bytes(), ctx.byte_range.clone(), used_mask, ctx.analysis.is_plain_ascii,
                        );
                    }
                }
            }
        }

        if let Some(splan) = seg_plan
            && let Some(AsciiTableState::Ready(table, _)) = self.ascii_cache.get_mut(plan_key)
        {
            let seg_ctx = segmented::SegmentedShapeCtx {
                text: ctx.text,
                text_is_plain_ascii: ctx.analysis.is_plain_ascii,
                byte_range: ctx.byte_range.clone(),
                font_size: ctx.style.font_size,
                direction: ctx.direction,
                hb_script: ctx.hb_script,
                language: hb_lang.as_ref(),
                features: &self.features_scratch,
                harf_shaper: &harf_shaper,
                shaper_plan: plan,
                table,
            };
            let (result, returned_buf) = self.seg_scratch.try_shape(
                &seg_ctx, plan_key, &splan, buffer, &mut self.peak_buffer_chars, grew,
            );
            buffer = returned_buf;
            if !matches!(result, segmented::SegmentedShapeResult::Fallback) {
                let (_, metrics, upem) = resolve_metrics_in(
                    &mut self.metrics_cache, &mut self.ascii_hot, blob, ctx.face_index,
                    ctx.style.font_size, table.normalized_coords(), grew,
                );
                if self.capture_last_ascii_table { self.last_ascii_table = Some((Arc::clone(table), ctx.style.font_size / upem)); }
                let metrics_index = builder.intern_metrics(metrics);
                let (sg, gi, gp) = match &result {
                    segmented::SegmentedShapeResult::Retained => self.seg_scratch.output(),
                    segmented::SegmentedShapeResult::Transient { span_glyphs, glyph_infos, glyph_positions } => {
                        (span_glyphs.as_slice(), glyph_infos.as_slice(), glyph_positions.as_slice())
                    }
                    segmented::SegmentedShapeResult::Fallback => unreachable!(),
                };
                emit_segmented_ascii_run(
                    builder, ctx.text, ctx.byte_range.clone(), ctx.char_range.clone(),
                    ctx.analysis.char_info(), ctx.flattened.char_style_indices, ctx.style,
                    ctx.run_style_idx, ctx.face_id, metrics_index, upem, ctx.bidi_level, table,
                    ctx.run_ascii_mask.unwrap_or(0), sg, gi, gp,
                );
                self.ascii_hits += 1;
                self.buffer = Some(buffer);
                return true;
            }
        }
        if ctx.require_ascii_table {
            self.buffer = Some(buffer);
            return false;
        }

        // Standard rune-font shaping pass.
        let run_text = &ctx.text[ctx.byte_range.clone()];
        buffer.clear();
        buffer.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
        let run_chars = ctx.char_range.len();
        buffer.reserve(run_chars);
        if run_chars > self.peak_buffer_chars {
            self.peak_buffer_chars = run_chars;
            *grew = true;
        }
        for (char_idx, ch) in run_text.chars().enumerate() { buffer.add(ch, char_idx as u32); }
        // Must run after `buffer.add(...)` because `UnicodeBuffer::add` resets post-context.
        buffer.set_pre_context(&ctx.text[..ctx.byte_range.start]);
        buffer.set_post_context(&ctx.text[ctx.byte_range.end..]);
        buffer.set_direction(ctx.direction);
        buffer.set_script(ctx.hb_script);
        if let Some(lang) = hb_lang { buffer.set_language(lang); }
        self.harf_bytes_submitted = self.harf_bytes_submitted.saturating_add(run_text.len());
        let gbuf = harf_shaper.shape(
            buffer,
            ShapeOptions::new()
                .plan(Some(plan))
                .features(&self.features_scratch)
                .point_size(Some(ctx.style.font_size)),
        );
        let coords = harf_shaper.coords();
        let (_, metrics, upem) = resolve_metrics_in(
            &mut self.metrics_cache, &mut self.ascii_hot, blob, ctx.face_index, ctx.style.font_size,
            coords, grew,
        );
        if self.capture_last_ascii_table
            && ctx.run_ascii_mask.is_some()
            && let Some(AsciiTableState::Ready(table, _)) = self.ascii_cache.get_mut(plan_key)
        {
            self.last_ascii_table = Some((Arc::clone(table), ctx.style.font_size / upem));
        }
        let metrics_index = builder.intern_metrics(metrics);
        let letter_spacing = if super::is_cursive_script(ctx.script) { 0.0 } else { ctx.style.letter_spacing };
        let prev_runs = builder.runs.len();
        emit_shaped_run(
            builder, ctx.text, ctx.byte_range.clone(), ctx.char_range.clone(),
            ctx.analysis.char_info(), ctx.flattened.char_style_indices, ctx.style,
            letter_spacing, self.per_glyph_letter_spacing,
            ctx.run_style_idx, ctx.face_id, metrics_index, upem, ctx.bidi_level, ctx.is_emoji,
            gbuf.glyph_infos(), gbuf.glyph_positions(), coords, &mut self.char_bytes_scratch,
        );
        if builder.runs.len() > prev_runs
            && let Some(last) = builder.runs.last_mut()
        {
            let sc = ctx.script.to_bytes();
            let is_cjk_common = &sc == b"Zyyy"
                && run_text.chars().any(|c| super::super::unicode::is_cjk_common_char(c, rune_unicode::Script::Common));
            if matches!(&sc, b"Hani" | b"Hira" | b"Kana" | b"Hang" | b"Bopo" | b"Yiii") || is_cjk_common {
                last.flags |= super::super::shaped::RUN_FLAG_IS_CJK;
            }
            last.flags |= crate::atlas::baseline_cal::ScriptClass::from_iso15924(&sc, is_cjk_common).to_run_flag_bits();
            // Skip the post-shaping bbox mark-stacking guard when the plan already carries both
            // GPOS mark-to-base/ligature and mark-to-mark lookups, or for Thai/Lao/Myanmar (where
            // marks sit beside tall stems such as ป ฝ ฟ or tuck under descenders such as ฎ ฏ and ည
            // via GPOS, GSUB, AAT morx/kerx, or legacy PUA glyphs, including decomposed SARA AM).
            // Gate Latn/Zyyy on non-ASCII combining marks so ASCII and UI-punct runs keep identical
            // flags to the ASCII and segmented fast paths.
            let has_mark_pos = matches!(&sc, b"Thai" | b"Laoo" | b"Mymr")
                || (plan.has_mark_positioning()
                    && (!matches!(&sc, b"Latn" | b"Zyyy")
                        || (ctx.byte_range.len() != ctx.char_range.len()
                            && gbuf.glyph_positions().iter().any(|p| p.x_advance == 0)
                            && run_text.chars().any(|c| {
                                !c.is_ascii()
                                    && matches!(
                                        rune_unicode::general_category(c),
                                        rune_unicode::GeneralCategory::NonspacingMark
                                            | rune_unicode::GeneralCategory::EnclosingMark
                                    )
                            }))));
            if has_mark_pos {
                last.flags |= super::super::shaped::RUN_FLAG_HAS_MARK_POS;
            }
        }
        self.buffer = Some(gbuf.clear());
        true
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
#[inline(never)]
fn emit_platform_run(
    builder: &mut ShapedParagraphBuilder,
    ctx: &RunContext<'_, '_, '_, '_>,
    metrics_index: u32,
) {
    let text = ctx.text;
    let byte_range = &ctx.byte_range;
    let char_range = &ctx.char_range;
    let infos = ctx.analysis.char_info();
    let char_style_indices = ctx.flattened.char_style_indices;
    let style = ctx.style;
    let run_style_idx = ctx.run_style_idx;
    let face_id = ctx.face_id;
    let bidi_level = ctx.bidi_level;
    let run_text = &text[byte_range.clone()];
    if run_text.is_empty() { return; }
    let mut graphemes: Vec<u32> = Vec::new();
    let mut g_char_starts: Vec<usize> = Vec::new();
    let mut units: Vec<u32> = Vec::new();
    for (ci_rel, (bi_rel, _)) in run_text.char_indices().enumerate() {
        let info = infos[char_range.start + ci_rel];
        if ci_rel == 0 || info.is_grapheme_start() {
            graphemes.push(bi_rel as u32);
            g_char_starts.push(ci_rel);
        }
        if ci_rel == 0 || info.is_soft_wrap_before() {
            units.push(bi_rel as u32);
        }
    }
    let glyphs = crate::fonts::platform_face::shape_engine_run(
        run_text, style.font_size, style.weight.value(),
        style.font_style != crate::fonts::locale::FontStyle::Normal, bidi_level.is_rtl(),
        style.locale.as_ref().map(|l| l.as_str()), &units, &graphemes,
    );
    let (cluster_start, glyph_start) = (builder.clusters.len() as u32, builder.glyphs.len() as u32);
    let letter_spacing = if super::is_cursive_script(ctx.script) { 0.0 } else { style.letter_spacing };
    let (mut run_advance, mut run_multi_span) = (0.0_f32, false);
    for (gi, &g_rel) in graphemes.iter().enumerate() {
        let b_start = byte_range.start + g_rel as usize;
        let b_end = graphemes.get(gi + 1).map_or(byte_range.end, |&n| byte_range.start + n as usize);
        let info = infos[char_range.start + g_char_starts[gi]];
        let c_style = if char_style_indices.is_empty() { 0 } else { char_style_indices[char_range.start + g_char_starts[gi]] };
        builder.push_cluster_style(!char_style_indices.is_empty(), builder.clusters.len(), run_style_idx, c_style, &mut run_multi_span);
        let (gid, adv, _x_off) = glyphs.get(gi).copied().unwrap_or((1, 0.0, 0.0));
        let is_nl = info.whitespace == super::super::unicode::Whitespace::Newline;
        builder.has_notdef |= !is_nl && gid == 0;
        let first_ch = text[b_start..].chars().next().unwrap_or('\0');
        super::cluster_map::record_cluster_l1(builder, builder.clusters.len() as u32, info, first_ch);
        let spacing_extra = if is_nl { 0.0 } else {
            let mut extra = 0.0_f32;
            if letter_spacing != 0.0 && !super::super::unicode::is_zero_width_format_control(first_ch) { extra += letter_spacing; }
            if style.word_spacing != 0.0 && info.whitespace.is_space_or_nbsp() { extra += style.word_spacing; }
            extra
        };
        let final_adv = if is_nl { 0.0 } else { adv + spacing_extra };
        run_advance += final_adv;
        builder.clusters.push(super::super::shaped::ShapedCluster::new(
            b_start as u32, (b_end - b_start).min(u16::MAX as usize) as u16, final_adv, gid,
            if is_nl { 0 } else { 1 }, !is_nl, info.whitespace, info.is_soft_wrap_before(),
            info.is_word_boundary(), false, true,
        ));
    }
    let flags = if run_multi_span { super::super::shaped::RUN_FLAG_HAS_MULTI_SPAN } else { 0 };
    builder.run_style_indices.push(run_style_idx);
    builder.runs.push(super::super::shaped::ShapedRun {
        byte_start: byte_range.start as u32, byte_end: byte_range.end as u32,
        cluster_start, cluster_end: builder.clusters.len() as u32,
        glyph_start, glyph_end: builder.glyphs.len() as u32,
        face_id, span_id: style.span_id, font_size: style.font_size, advance: run_advance,
        mono_shift_px: style.mono_shift_px, metrics_index, coords_start: 0, coords_len: 0,
        bidi_level, synth_bold: style.synth_bold, flags,
    });
}
