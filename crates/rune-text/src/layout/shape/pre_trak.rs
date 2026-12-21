//! Conditional fallback-`trak` face pre-selection for eligible plain non-ASCII paragraphs.
//!
//! When a primary face has `base_trak == 0.0` and a fallback face carries an AAT `STAT` + `trak`
//! table, [`SpanLetterSpacings::exact_spacings`] otherwise discovers the mismatch only after a full
//! Stage-1 shaping pass and Stage-2 line break, discarding the layout for a second full pass.
//! After the first eligible paragraph in a `(shaped_epoch, collection_epoch)` pair retries for
//! fallback `trak`, subsequent eligible paragraphs in the same epoch run a lightweight
//! face-selection dry-run ([`crate::engine::Shaper::select_face_runs`]) over the already-analyzed
//! text to feed logical `(Range<usize>, f32)` spacings into the first `build_into` pass, then
//! verify every shaped run bit-for-bit via [`SpanLetterSpacings::matches_preselected`] and fall back
//! to the existing retry path on any gap, missing face, signed-zero spacing, or disagreement. The
//! hint lives on [`crate::engine::Shaper::fallback_trak_retry_epoch`] and resets on
//! [`crate::engine::Shaper::clear_caches`] as well as any `shaped_epoch` or
//! `FontCollection::mutation_epoch` change (including `drop_shaped_if_unresolved` paths that leave
//! `shaped_epoch` unchanged).

use crate::engine::{FamilyStack, SpanInput};
use crate::fonts::locale::{FontStyle, FontWeight, Language};
use crate::layout::shape_styles::SpanLetterSpacings;

use super::super::compose::{Prop, SpanArena, resolve_family_stack, resolve_family_stack_split};
use super::super::prepare::TextScanFlags;
use super::super::*;

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreTrakStats {
    attempts: usize,
    hits: usize,
    fallbacks: usize,
}

#[cfg(test)]
impl PreTrakStats {
    const ZERO: Self = Self {
        attempts: 0,
        hits: 0,
        fallbacks: 0,
    };
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreTrakFault {
    None,
    DropLastEntry,
    PerturbFirstNonZero,
    PerturbTiny,
    ZeroOut,
    InjectBogusWhenClean,
}

#[cfg(test)]
thread_local! {
    static PRE_TRAK_STATS: std::cell::Cell<PreTrakStats> = const { std::cell::Cell::new(PreTrakStats::ZERO) };
    static PRE_TRAK_FAULT: std::cell::Cell<PreTrakFault> = const { std::cell::Cell::new(PreTrakFault::None) };
}

#[cfg(test)]
fn take_stats() -> PreTrakStats {
    PRE_TRAK_STATS.with(|c| c.replace(PreTrakStats::ZERO))
}

#[inline(always)]
fn note_attempt() {
    #[cfg(test)]
    PRE_TRAK_STATS.with(|c| {
        let mut s = c.get();
        s.attempts += 1;
        c.set(s);
    });
}

#[inline(always)]
fn note_hit() {
    #[cfg(test)]
    PRE_TRAK_STATS.with(|c| {
        let mut s = c.get();
        s.hits += 1;
        c.set(s);
    });
}

#[inline(always)]
fn note_fallback() {
    #[cfg(test)]
    PRE_TRAK_STATS.with(|c| {
        let mut s = c.get();
        s.fallbacks += 1;
        c.set(s);
    });
}

#[cfg(test)]
fn apply_test_fault(text_len: usize, base_spacing: f32, out: &mut Vec<(Range<usize>, f32)>) {
    match PRE_TRAK_FAULT.with(std::cell::Cell::get) {
        PreTrakFault::None => {}
        PreTrakFault::DropLastEntry => {
            out.pop();
        }
        PreTrakFault::PerturbFirstNonZero => {
            if let Some((_, v)) = out.iter_mut().find(|(_, v)| *v != base_spacing) {
                *v += 0.5;
            }
        }
        PreTrakFault::PerturbTiny => {
            if let Some((_, v)) = out.iter_mut().find(|(_, v)| *v != base_spacing) {
                *v += 1e-5;
            }
        }
        PreTrakFault::ZeroOut => {
            out.clear();
            if text_len > 0 {
                out.push((0..text_len, base_spacing));
            }
        }
        PreTrakFault::InjectBogusWhenClean => {
            if out.is_empty() && text_len > 0 {
                out.push((0..text_len, base_spacing + 0.5));
            }
        }
    }
}

#[inline]
fn is_neg_zero(v: f32) -> bool {
    v == 0.0 && v.is_sign_negative()
}

impl TextSystem {
    #[inline]
    fn pre_trak_epoch(&self) -> (u64, u64) {
        (self.shaped_epoch, self.font_state.fonts.mutation_epoch())
    }

    /// Checks whether the current paragraph is eligible for conditional fallback-`trak`
    /// pre-selection and, when armed for the current `shaped_epoch`, populates and returns a
    /// reused logical `(Range<usize>, f32)` spacing map covering `0..text.len()`.
    ///
    /// Returns `(eligible, pre_exact)`. When `pre_exact.capacity() > 0`, the caller must return it
    /// via [`crate::engine::Shaper::put_pre_trak_scratch`] once finished.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_pre_trak(
        &mut self,
        scan: TextScanFlags,
        text: &str,
        is_secret: bool,
        first_tab: Option<usize>,
        spans: &[Span],
        flat_styles: &[crate::SpanStyle],
        no_inline_extras: bool,
        inline_boxes: &[crate::InlineBoxRun],
        system: bool,
        mono_style: bool,
        base_trak: f32,
        base_spacing: f32,
        style: TextStyle,
        scale: f32,
        fit: bool,
        wrap_anywhere: bool,
        engine_lang: Option<Language>,
        predicted_tracked: bool,
        sans_ids: &FamilyStack,
        pua_stacks: &[Vec<FontFamilyName<'_>>],
        pua_routed: &[(Range<usize>, usize)],
        span_ls: &SpanLetterSpacings,
        given_map: &SpanMap<(f32, f32)>,
        scratch: &ShapeScratch,
        arena: &mut SpanArena,
        trak_spacing: impl Fn(Option<Rc<Trak>>, f32, bool) -> f32,
    ) -> (bool, Vec<(Range<usize>, f32)>) {
        let dev_size = style.size * scale;
        let eligible = !scan.is_ascii
            && !text.is_empty()
            && !is_secret
            && first_tab.is_none()
            && spans.is_empty()
            && flat_styles.is_empty()
            && no_inline_extras
            && inline_boxes.is_empty()
            && !system
            && !mono_style
            && base_trak == 0.0
            && scratch.zero_spacing.is_empty()
            && !scan.may_have_guarded_symbol
            && self.font_state.family_features.is_empty()
            && span_ls.is_empty()
            && given_map.is_empty()
            && scratch.resolved_styles.families.is_empty()
            && scratch.resolved_styles.features.is_empty()
            && scratch.resolved_styles.locales.is_empty()
            && style.size > 0.0
            && scale.is_finite()
            && scale > 0.0
            && dev_size.is_finite()
            && dev_size > 0.0
            && style.tracking.is_finite()
            && !is_neg_zero(style.tracking)
            && !is_neg_zero(base_trak)
            && !is_neg_zero(base_spacing);
        if !eligible
            || self.engine_scratch.shaper.fallback_trak_retry_epoch != Some(self.pre_trak_epoch())
        {
            return (eligible, Vec::new());
        }
        note_attempt();
        let fonts = &self.font_state.fonts;
        let aliases = &self.font_state.family_aliases;
        let traks = &mut self.font_state.traks;
        arena.clear();
        let mut default_span = SpanInput::plain(sans_ids.clone(), dev_size);
        default_span.weight = FontWeight::new(style.weight);
        default_span.font_style = if style.italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        };
        default_span.letter_spacing = base_spacing * scale;
        default_span.word_spacing = if fit {
            -justify::BASE_EM * dev_size
        } else {
            0.0
        };
        default_span.locale = engine_lang;
        default_span.overflow_wrap = wrap_anywhere;

        for (range, lang) in &scratch.lang_overrides {
            arena.push(range.clone(), Prop::Locale(*lang));
        }
        for (i, (range, stack)) in scratch.resolved_styles.scripts.iter().enumerate() {
            let primary_len = scratch
                .resolved_styles
                .script_primary_lens
                .get(i)
                .copied()
                .unwrap_or(stack.len());
            let fi = arena.intern_families(resolve_family_stack_split(
                fonts,
                aliases,
                stack,
                primary_len,
            ));
            arena.push(range.clone(), Prop::Families(fi));
        }
        for (range, stack) in &scratch.routed {
            let fi = arena.intern_families(resolve_family_stack_split(
                fonts,
                aliases,
                &scratch.stacks[*stack],
                scratch.stack_primary_lens[*stack],
            ));
            arena.push(range.clone(), Prop::Families(fi));
        }
        for (range, stack) in pua_routed {
            let fi =
                arena.intern_families(resolve_family_stack(fonts, aliases, &pua_stacks[*stack]));
            arena.push(range.clone(), Prop::Families(fi));
        }

        let engine: &mut crate::engine::EngineScratch = &mut *self.engine_scratch;
        engine.analysis.ensure_info(text);
        let mut out = engine.shaper.take_pre_trak_scratch();
        {
            let override_spans = arena.compose(text, &default_span);
            let flattened = crate::engine::spans::flatten_spans(
                text,
                &default_span,
                &override_spans,
                &mut engine.span_scratch,
            );
            let mut cursor = 0usize;
            let mut has_diff = false;
            let mut last_face: Option<(u64, u32, u32, f32)> = None;
            let ok = engine.shaper.select_face_runs(
                text,
                &engine.analysis,
                &flattened,
                fonts,
                |range, font_size, blob, index| {
                    if range.is_empty() {
                        return true;
                    }
                    if range.start != cursor || range.end > text.len() {
                        return false;
                    }
                    let run_size = font_size / scale;
                    let key = (blob.id(), index, font_size.to_bits());
                    let trak = match last_face {
                        Some((id, idx, sz, t)) if (id, idx, sz) == key => t,
                        _ => {
                            let t = font_trak(traks, blob, index).map_or(0.0, |tr| {
                                trak_spacing(Some(tr), run_size, predicted_tracked)
                            });
                            last_face = Some((key.0, key.1, key.2, t));
                            t
                        }
                    };
                    let default_tracking = if run_size <= 0.0 { 0.0 } else { style.tracking };
                    let needed = default_tracking + trak;
                    if !needed.is_finite() || is_neg_zero(trak) || is_neg_zero(needed) {
                        return false;
                    }
                    has_diff |= (needed - base_spacing).abs() > 1e-4;
                    let end = range.end;
                    match out.last_mut() {
                        Some((last, v)) if last.end == range.start && *v == needed => {
                            last.end = end;
                        }
                        _ => out.push((range, needed)),
                    }
                    cursor = end;
                    true
                },
            );
            if !ok || cursor != text.len() || !has_diff {
                out.clear();
            }
        }
        #[cfg(test)]
        apply_test_fault(text.len(), base_spacing, &mut out);
        if out.is_empty() {
            engine.shaper.put_pre_trak_scratch(out);
            return (true, Vec::new());
        }
        (true, out)
    }

    /// Verifies `pre_exact` when it was fed into the active `layout`, or computes exact fallback
    /// `trak` spacing overrides via [`SpanLetterSpacings::exact_spacings`].
    ///
    /// Returns `(exact, rebuild_exact)` where `rebuild_exact` is `true` whenever `applied_pre_exact`
    /// failed verification (including when `exact` is empty so the layout rebuilds cleanly without
    /// the stale pre-selected spacing).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn resolve_exact_spacings(
        &mut self,
        layout: &BrokenParagraph,
        text_len: usize,
        zero_spacing: &[Range<usize>],
        style: TextStyle,
        base_trak: f32,
        base_spacing: f32,
        scale: f32,
        predicted_tracked: bool,
        explicit_trak: Option<bool>,
        span_ls: &SpanLetterSpacings,
        given_map: &SpanMap<(f32, f32)>,
        pre_trak_eligible: bool,
        applied_pre_exact: bool,
        has_font_scales: bool,
        pre_exact: &[(Range<usize>, f32)],
        trak_spacing: impl Fn(Option<Rc<Trak>>, f32, bool) -> f32,
    ) -> (Vec<(Range<usize>, f32)>, bool) {
        if applied_pre_exact {
            if span_ls.matches_preselected(
                layout,
                text_len,
                zero_spacing,
                style.tracking,
                base_spacing,
                scale,
                pre_exact,
                |face, sz| {
                    font_trak(&mut self.font_state.traks, &face.blob, face.index)
                        .map_or(0.0, |trak| trak_spacing(Some(trak), sz, predicted_tracked))
                },
            ) {
                note_hit();
                return (Vec::new(), false);
            }
            note_fallback();
        } else {
            let can_skip = given_map.is_empty()
                && base_trak == 0.0
                && style.size > 0.0
                && scale.is_finite()
                && scale > 0.0;
            if can_skip && !self.runs_need_exact_spacing(layout, base_spacing, scale) {
                #[cfg(test)]
                {
                    self.family_stacks.exact_skips += 1;
                }
                return (Vec::new(), false);
            }
        }
        #[cfg(test)]
        {
            self.family_stacks.exact_runs += 1;
        }
        let exact = span_ls.exact_spacings(
            layout,
            zero_spacing,
            style.tracking,
            scale,
            |at| given_map.get(at).map_or(base_spacing, |v| v.0),
            |face, sz| {
                let Some(trak) = font_trak(&mut self.font_state.traks, &face.blob, face.index)
                else {
                    return 0.0;
                };
                let run_feats = self.face_family_features(&face.blob, face.index);
                let on = crate::fonts::family_features::resolve_tracked(
                    run_feats.as_deref(),
                    explicit_trak,
                );
                trak_spacing(Some(trak), sz, on)
            },
        );
        if pre_trak_eligible && !applied_pre_exact && !has_font_scales && !exact.is_empty() {
            let epoch = self.pre_trak_epoch();
            self.engine_scratch.shaper.fallback_trak_retry_epoch = Some(epoch);
        }
        (exact, applied_pre_exact)
    }
}

#[cfg(test)]
mod tests {
    use rune_core::tok::{Family, TextStyle};
    use rune_font::FontRef;

    use crate::engine::{Alignment, BrokenParagraph};
    use crate::fonts::blob::FontBlob;
    use crate::fonts::system_fonts::register_blob;
    use crate::fonts::trak::Traks;
    use crate::fonts_tests::system_fonts::tests::make_test_font;
    use crate::layout::shape_styles::SpanLetterSpacings;
    use crate::{FontConfig, Keep, RichLayoutOptions, TextInput, TextSystem, font_trak};

    use super::{PRE_TRAK_FAULT, PreTrakFault, PreTrakStats, is_neg_zero, take_stats};

    const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
    const FAMILY_STACK: &str = "PreTrakLatin, PreTrakHebr, PreTrakArab, PreTrakCjk, PreTrakEmoji";
    const HEBR_VALS: [i16; 5] = [0, -12, -22, 6, 28];
    const ARAB_VALS: [i16; 5] = [0, 8, 16, -10, -24];

    struct FaultGuard;

    impl FaultGuard {
        fn set(fault: PreTrakFault) -> Self {
            PRE_TRAK_FAULT.with(|c| c.set(fault));
            Self
        }
    }

    impl Drop for FaultGuard {
        fn drop(&mut self) {
            PRE_TRAK_FAULT.with(|c| c.set(PreTrakFault::None));
        }
    }

    fn minimal_stat_table() -> Vec<u8> {
        let mut t = Vec::with_capacity(20);
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&8u16.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&0u32.to_be_bytes());
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&0u32.to_be_bytes());
        t.extend_from_slice(&2u16.to_be_bytes());
        t
    }

    fn system_like_trak_table(vals: [i16; 5]) -> Vec<u8> {
        let sizes: [f32; 5] = [12.0, 13.0, 14.0, 24.0, 28.0];
        let fixed = |v: f32| ((v * 65536.0) as i32).to_be_bytes();
        let size_table = 12 + 8 + 8;
        let values = size_table + sizes.len() * 4;
        let mut t = vec![0, 1, 0, 0, 0, 0, 0, 12, 0, 0, 0, 0];
        t.extend_from_slice(&1u16.to_be_bytes());
        t.extend_from_slice(&(sizes.len() as u16).to_be_bytes());
        t.extend_from_slice(&(size_table as u32).to_be_bytes());
        t.extend_from_slice(&fixed(0.0));
        t.extend_from_slice(&0u16.to_be_bytes());
        t.extend_from_slice(&(values as u16).to_be_bytes());
        for s in sizes {
            t.extend_from_slice(&fixed(s));
        }
        for v in vals {
            t.extend_from_slice(&v.to_be_bytes());
        }
        t
    }

    fn inject_sfnt_tables(base: &[u8], extra: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
        let num = u16::from_be_bytes([base[4], base[5]]) as usize;
        let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num + extra.len());
        for rec in base[12..12 + num * 16].as_chunks::<16>().0 {
            let tag: [u8; 4] = rec[0..4].try_into().unwrap();
            let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
            let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
            if !extra.iter().any(|(t, _)| *t == tag) {
                tables.push((tag, base[off..off + len].to_vec()));
            }
        }
        for (tag, data) in extra {
            tables.push((*tag, data.clone()));
        }
        tables.sort_by_key(|(tag, _)| *tag);

        let count = tables.len() as u16;
        let mut entry_sel = 0u16;
        while (1u16 << (entry_sel + 1)) <= count {
            entry_sel += 1;
        }
        let search_range = (1u16 << entry_sel) * 16;
        let range_shift = count * 16 - search_range;

        let mut out = Vec::new();
        out.extend_from_slice(&base[0..4]);
        out.extend_from_slice(&count.to_be_bytes());
        out.extend_from_slice(&search_range.to_be_bytes());
        out.extend_from_slice(&entry_sel.to_be_bytes());
        out.extend_from_slice(&range_shift.to_be_bytes());

        let mut offset = 12 + tables.len() * 16;
        for (tag, data) in &tables {
            out.extend_from_slice(tag);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&(offset as u32).to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            offset += (data.len() + 3) & !3;
        }
        for (_, data) in tables {
            out.extend_from_slice(&data);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        out
    }

    fn make_trak_blob(family: &str, codepoints: &[char], vals: [i16; 5]) -> FontBlob {
        let base = make_test_font(family, codepoints, false);
        let bytes = inject_sfnt_tables(
            &base,
            &[
                (*b"STAT", minimal_stat_table()),
                (*b"trak", system_like_trak_table(vals)),
            ],
        );
        let face = FontRef::from_index(&bytes, 0).expect("valid synthetic trak font");
        assert!(face.table_data(rune_font::tags::STAT).is_some());
        let blob = FontBlob::from_vec(bytes);
        assert!(
            Traks::new().has_trak(&blob, 0),
            "synthetic font must expose STAT + trak"
        );
        blob
    }

    struct SharedBlobs([FontBlob; 5]);

    impl SharedBlobs {
        fn build() -> Self {
            let mut latin = vec!['\u{001F}'];
            latin.extend(' '..='~');
            latin.push('é');

            let mut hebr = vec!['\u{00A1}'];
            hebr.extend('\u{05D0}'..='\u{05EA}');

            let mut arab = vec!['\u{00A2}'];
            arab.extend('\u{0627}'..='\u{064A}');
            arab.extend(['\u{064E}', '\u{064F}', '\u{0650}', '\u{0652}']);

            let cjk = ['\u{00A3}', '今', '日', 'は', '文', '字', '世', '界'];
            let emoji = ['\u{00A4}', '😀', '🚀', '🎉'];

            Self([
                FontBlob::from_vec(make_test_font("PreTrakLatin", &latin, false)),
                make_trak_blob("PreTrakHebr", &hebr, HEBR_VALS),
                make_trak_blob("PreTrakArab", &arab, ARAB_VALS),
                FontBlob::from_vec(make_test_font("PreTrakCjk", &cjk, false)),
                FontBlob::from_vec(make_test_font("PreTrakEmoji", &emoji, true)),
            ])
        }

        fn text_system(&self) -> TextSystem {
            let mut ts = TextSystem::with_config(
                FontConfig::new()
                    .fonts(&[INTER])
                    .bundled_fonts(false)
                    .families("Inter", "Inter")
                    .system_fonts(false),
            );
            for blob in &self.0 {
                let added = register_blob(
                    &mut ts.font_state.fonts,
                    &mut ts.font_state.family_aliases,
                    blob.clone(),
                );
                assert_eq!(added.len(), 1);
            }
            ts
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    struct LayoutSig {
        lines: usize,
        width: u32,
        full_width: u32,
        height: u32,
        rtl: bool,
        line_metrics: Vec<(usize, usize, u32, u32, u32, u32, u32, u32)>,
        runs: Vec<(u64, u32, u32, usize, usize, bool)>,
        clusters: Vec<(usize, usize, u32, bool, bool)>,
        glyphs: Vec<(u32, u32, u32, u32)>,
    }

    fn layout_sig(layout: &BrokenParagraph) -> LayoutSig {
        let mut line_metrics = Vec::new();
        let mut runs = Vec::new();
        let mut clusters = Vec::new();
        let mut glyphs = Vec::new();
        for line in layout.lines() {
            let m = line.metrics();
            let tr = line.text_range();
            line_metrics.push((
                tr.start,
                tr.end,
                m.baseline.to_bits(),
                m.advance.to_bits(),
                m.offset.to_bits(),
                m.inline_min_coord.to_bits(),
                m.block_min_coord.to_bits(),
                m.block_max_coord.to_bits(),
            ));
            for run in line.runs() {
                let f = run.font();
                let rtr = run.text_range();
                runs.push((
                    f.blob.id(),
                    f.index,
                    run.font_size().to_bits(),
                    rtr.start,
                    rtr.end,
                    run.is_rtl(),
                ));
                for cl in run.visual_clusters() {
                    let ctr = cl.text_range();
                    clusters.push((
                        ctr.start,
                        ctr.end,
                        cl.advance().to_bits(),
                        cl.is_word_boundary(),
                        cl.is_rtl(),
                    ));
                    for g in cl.glyphs() {
                        glyphs.push((g.id, g.x.to_bits(), g.y.to_bits(), g.advance.to_bits()));
                    }
                }
            }
        }
        LayoutSig {
            lines: layout.len(),
            width: layout.width().to_bits(),
            full_width: layout.full_width().to_bits(),
            height: layout.height().to_bits(),
            rtl: layout.is_rtl(),
            line_metrics,
            runs,
            clusters,
            glyphs,
        }
    }

    fn per_byte_applied_spacing_bits(layout: &BrokenParagraph, text_len: usize) -> Vec<u32> {
        let mut out = vec![u32::MAX; text_len];
        for (ri, run) in layout.shaped.runs.iter().enumerate() {
            let si = layout
                .shaped
                .run_style_indices
                .get(ri)
                .copied()
                .unwrap_or(0) as usize;
            let ls = layout.shaped.span_metrics[si].letter_spacing.to_bits();
            for slot in &mut out[run.byte_range()] {
                *slot = ls;
            }
        }
        out
    }

    fn per_byte_expected_spacing_bits(
        layout: &BrokenParagraph,
        ts: &mut TextSystem,
        text_len: usize,
        style: TextStyle,
        scale: f32,
        explicit_trak: Option<bool>,
    ) -> Vec<u32> {
        let on = crate::fonts::family_features::resolve_tracked(None, explicit_trak);
        let exact = SpanLetterSpacings::new(&[], |_| 0.0).exact_spacings(
            layout,
            &[],
            style.tracking,
            scale,
            |_| style.tracking,
            |face, sz| {
                font_trak(&mut ts.font_state.traks, &face.blob, face.index)
                    .map_or(0.0, |tr| tr.spacing(sz * scale, sz, on) / scale)
            },
        );
        let mut out = vec![(style.tracking * scale).to_bits(); text_len];
        for (r, v) in exact {
            for slot in &mut out[r] {
                *slot = (v * scale).to_bits();
            }
        }
        out
    }

    fn mixed_row(idx: usize) -> String {
        format!("{idx:06} שלום and café شَمس 今日は 文字 😀 finite")
    }

    fn clean_cjk_emoji_row(idx: usize) -> String {
        format!("{idx:06} and café 今日は 文字 😀 finite")
    }

    const HIT: PreTrakStats = PreTrakStats {
        attempts: 1,
        hits: 1,
        fallbacks: 0,
    };

    fn hint(ts: &TextSystem) -> Option<(u64, u64)> {
        ts.engine_scratch.shaper.fallback_trak_retry_epoch
    }

    fn shape_one(
        ts: &mut TextSystem,
        text: &str,
        style: TextStyle,
        scale: f32,
        width: Option<f32>,
    ) -> std::rc::Rc<BrokenParagraph> {
        ts.layout_rich_styled(
            text,
            &[],
            &[],
            style,
            scale,
            width,
            RichLayoutOptions::new(),
        )
    }

    fn measure_one(
        ts: &mut TextSystem,
        text: &str,
        style: TextStyle,
        scale: f32,
        width: Option<f32>,
    ) -> (std::rc::Rc<BrokenParagraph>, usize, PreTrakStats) {
        let _ = take_stats();
        let before = ts.engine_scratch.shape_passes();
        let layout = shape_one(ts, text, style, scale, width);
        (
            layout,
            ts.engine_scratch.shape_passes() - before,
            take_stats(),
        )
    }

    fn register_one(ts: &mut TextSystem, blob: FontBlob) {
        let added = register_blob(
            &mut ts.font_state.fonts,
            &mut ts.font_state.family_aliases,
            blob,
        );
        assert_eq!(added.len(), 1);
    }

    fn assert_same_layout(a: &BrokenParagraph, b: &BrokenParagraph, text_len: usize, msg: &str) {
        assert_eq!(layout_sig(a), layout_sig(b), "{msg}");
        assert_eq!(a.shaped.runs.len(), b.shaped.runs.len(), "{msg}: run count");
        assert_eq!(
            per_byte_applied_spacing_bits(a, text_len),
            per_byte_applied_spacing_bits(b, text_len),
            "{msg}: spacing bits",
        );
    }

    fn mixed_style(features: &'static str, tracking: f32) -> TextStyle {
        TextStyle::new(14.0, 400.0)
            .lh(22.4)
            .family(Family::Named(FAMILY_STACK))
            .features(features)
            .tracking(tracking)
    }

    #[test]
    fn mixed_script_rows_match_two_pass_bit_for_bit_across_scales() {
        let blobs = SharedBlobs::build();
        let configs = [
            (1.0_f32, "", None, 0.0_f32, false),
            (1.0_f32, "'trak' 0", Some(false), 0.0_f32, true),
            (1.333_f32, "", None, 0.0_f32, true),
            (1.333_f32, "", None, 0.25_f32, true),
            (2.0_f32, "", None, 0.0_f32, true),
        ];
        let mut next_idx = 0usize;
        for (scale, features, explicit_trak, tracking, expect_hit) in configs {
            let style = mixed_style(features, tracking);
            let mut armed = blobs.text_system();

            // Row 0 runs unarmed: discovers fallback `trak` and arms the current epoch.
            let seed = mixed_row(next_idx);
            next_idx += 1;
            let _ = take_stats();
            let p0 = armed.engine_scratch.shape_passes();
            let seed_layout = armed.layout_rich_styled(
                &seed,
                &[],
                &[],
                style,
                scale,
                None,
                RichLayoutOptions::new(),
            );
            let s0 = take_stats();
            assert_eq!(s0.attempts, 0, "seed row must not pre-scan before arming");
            assert_eq!(
                armed.engine_scratch.shape_passes() - p0,
                if expect_hit { 2 } else { 1 }
            );
            assert_eq!(
                armed.engine_scratch.shaper.fallback_trak_retry_epoch,
                expect_hit.then(|| armed.pre_trak_epoch()),
            );
            drop(seed_layout);

            let mut saved_cap = None;
            let mut saved_ptr = None;
            for width in [None, Some(173.0_f32), Some(1100.0_f32)] {
                let row = mixed_row(next_idx);
                next_idx += 1;
                let _ = take_stats();
                let p_before = armed.engine_scratch.shape_passes();
                let got = armed.layout_rich_styled(
                    &row,
                    &[],
                    &[],
                    style,
                    scale,
                    width,
                    RichLayoutOptions::new(),
                );
                let stats = take_stats();
                assert_eq!(
                    armed.engine_scratch.shape_passes() - p_before,
                    1,
                    "armed row must shape once (scale={scale}, features={features:?}, width={width:?})"
                );
                if expect_hit {
                    assert_eq!(
                        stats,
                        PreTrakStats {
                            attempts: 1,
                            hits: 1,
                            fallbacks: 0
                        }
                    );
                    assert!(armed.engine_scratch.shaper.pre_trak_scratch.is_empty());
                    let cap = armed.engine_scratch.shaper.pre_trak_scratch.capacity();
                    let ptr = armed.engine_scratch.shaper.pre_trak_scratch.as_ptr();
                    assert!(cap > 0);
                    match (saved_cap, saved_ptr) {
                        (Some(prev_cap), Some(prev_ptr)) => {
                            assert_eq!(cap, prev_cap, "pre_trak_scratch capacity must be reused");
                            assert_eq!(ptr, prev_ptr, "pre_trak_scratch allocation must be reused");
                        }
                        _ => {
                            saved_cap = Some(cap);
                            saved_ptr = Some(ptr);
                        }
                    }
                } else {
                    assert_eq!(stats, PreTrakStats::ZERO);
                }
                if width == Some(173.0) {
                    assert!(
                        got.len() >= 2,
                        "narrow width must wrap mixed row (scale={scale})"
                    );
                }

                let mut reference = blobs.text_system();
                let _ = take_stats();
                let ref_layout = reference.layout_rich_styled(
                    &row,
                    &[],
                    &[],
                    style,
                    scale,
                    width,
                    RichLayoutOptions::new(),
                );
                assert_eq!(
                    reference.engine_scratch.shape_passes(),
                    if expect_hit { 2 } else { 1 }
                );
                assert_eq!(
                    layout_sig(&got),
                    layout_sig(&ref_layout),
                    "layout mismatch (scale={scale}, features={features:?}, width={width:?})"
                );

                let got_bits = per_byte_applied_spacing_bits(&got, row.len());
                let ref_bits = per_byte_applied_spacing_bits(&ref_layout, row.len());
                let exp_bits = per_byte_expected_spacing_bits(
                    &ref_layout,
                    &mut reference,
                    row.len(),
                    style,
                    scale,
                    explicit_trak,
                );
                assert!(!got_bits.contains(&u32::MAX));
                assert_eq!(got_bits, ref_bits);
                assert_eq!(got_bits, exp_bits);
                if expect_hit {
                    assert!(got_bits.iter().any(|&b| b != (tracking * scale).to_bits()));
                }
            }

            armed.rest();
            assert_eq!(armed.engine_scratch.shaper.fallback_trak_retry_epoch, None);
            assert_eq!(armed.engine_scratch.shaper.pre_trak_scratch.capacity(), 0);
            assert_eq!(armed.engine_scratch.shaper.retained_bytes(), 0);
        }
    }

    #[test]
    fn unarmed_cjk_and_emoji_rows_pay_zero_prescan() {
        let blobs = SharedBlobs::build();
        let style = mixed_style("", 0.0);
        let mut ts = blobs.text_system();
        let mut idx = 0usize;
        for scale in [1.0_f32, 1.333_f32, 2.0_f32] {
            for _ in 0..2 {
                let row = clean_cjk_emoji_row(idx);
                idx += 1;
                let _ = take_stats();
                let before = ts.engine_scratch.shape_passes();
                let _ = ts.layout_rich_styled(
                    &row,
                    &[],
                    &[],
                    style,
                    scale,
                    Some(1100.0),
                    RichLayoutOptions::new(),
                );
                assert_eq!(ts.engine_scratch.shape_passes() - before, 1);
                assert_eq!(take_stats(), PreTrakStats::ZERO);
            }
        }
        assert_eq!(ts.engine_scratch.shaper.fallback_trak_retry_epoch, None);
        assert_eq!(ts.engine_scratch.shaper.pre_trak_scratch.capacity(), 0);
    }

    #[test]
    fn deliberate_mismatch_faults_fall_back_to_bit_exact_two_pass() {
        let blobs = SharedBlobs::build();
        let style = mixed_style("", 0.0);
        let scale = 1.333_f32;
        let mut ts = blobs.text_system();
        let _ = ts.layout_rich_styled(
            &mixed_row(0),
            &[],
            &[],
            style,
            scale,
            None,
            RichLayoutOptions::new(),
        );
        assert_eq!(
            ts.engine_scratch.shaper.fallback_trak_retry_epoch,
            Some(ts.pre_trak_epoch())
        );

        for (i, fault) in [
            PreTrakFault::DropLastEntry,
            PreTrakFault::PerturbFirstNonZero,
            PreTrakFault::PerturbTiny,
            PreTrakFault::ZeroOut,
        ]
        .into_iter()
        .enumerate()
        {
            let row = mixed_row(i + 1);
            let _ = take_stats();
            let before = ts.engine_scratch.shape_passes();
            let got = {
                let _guard = FaultGuard::set(fault);
                ts.layout_rich_styled(
                    &row,
                    &[],
                    &[],
                    style,
                    scale,
                    Some(173.0),
                    RichLayoutOptions::new(),
                )
            };
            assert_eq!(
                take_stats(),
                PreTrakStats {
                    attempts: 1,
                    hits: 0,
                    fallbacks: 1
                }
            );
            assert_eq!(
                ts.engine_scratch.shape_passes() - before,
                2,
                "fault {fault:?} must retry"
            );

            let mut reference = blobs.text_system();
            let ref_layout = reference.layout_rich_styled(
                &row,
                &[],
                &[],
                style,
                scale,
                Some(173.0),
                RichLayoutOptions::new(),
            );
            assert_eq!(
                layout_sig(&got),
                layout_sig(&ref_layout),
                "fault {fault:?} parity"
            );
            assert_eq!(
                per_byte_applied_spacing_bits(&got, row.len()),
                per_byte_applied_spacing_bits(&ref_layout, row.len()),
            );
        }

        let clean = clean_cjk_emoji_row(99);
        let _ = take_stats();
        let before = ts.engine_scratch.shape_passes();
        let got = {
            let _guard = FaultGuard::set(PreTrakFault::InjectBogusWhenClean);
            ts.layout_rich_styled(
                &clean,
                &[],
                &[],
                style,
                scale,
                None,
                RichLayoutOptions::new(),
            )
        };
        assert_eq!(
            take_stats(),
            PreTrakStats {
                attempts: 1,
                hits: 0,
                fallbacks: 1
            }
        );
        assert_eq!(ts.engine_scratch.shape_passes() - before, 2);

        let mut reference = blobs.text_system();
        let ref_layout = reference.layout_rich_styled(
            &clean,
            &[],
            &[],
            style,
            scale,
            None,
            RichLayoutOptions::new(),
        );
        assert_eq!(layout_sig(&got), layout_sig(&ref_layout));
        assert_eq!(
            per_byte_applied_spacing_bits(&got, clean.len()),
            per_byte_applied_spacing_bits(&ref_layout, clean.len()),
        );
    }

    #[test]
    fn font_epoch_reset_disarms_and_rearms_cleanly() {
        let blobs = SharedBlobs::build();
        let style = mixed_style("", 0.0);
        let scale = 1.333_f32;
        let mut ts = blobs.text_system();
        let e0 = ts.pre_trak_epoch();
        let (_, p, s) = measure_one(&mut ts, &mixed_row(0), style, scale, None);
        assert_eq!((p, s, hint(&ts)), (2, PreTrakStats::ZERO, Some(e0)));
        let (_, p, s) = measure_one(&mut ts, &mixed_row(1), style, scale, None);
        assert_eq!((p, s), (1, HIT));

        ts.drop_shaped();
        let e1 = ts.pre_trak_epoch();
        assert_ne!(e1.0, e0.0);
        let (_, p, s) = measure_one(&mut ts, &clean_cjk_emoji_row(2), style, scale, None);
        assert_eq!((p, s, hint(&ts)), (1, PreTrakStats::ZERO, Some(e0)));
        let (_, p, s) = measure_one(&mut ts, &mixed_row(3), style, scale, None);
        assert_eq!((p, s, hint(&ts)), (2, PreTrakStats::ZERO, Some(e1)));
        let (_, p, s) = measure_one(&mut ts, &mixed_row(4), style, scale, None);
        assert_eq!((p, s), (1, HIT));

        assert!(ts.set_script_fallback(*b"Hebr", "PreTrakHebr"));
        let e2 = ts.pre_trak_epoch();
        assert_ne!(e2.0, e1.0);
        let (_, p, s) = measure_one(&mut ts, &mixed_row(5), style, scale, None);
        assert_eq!((p, s, hint(&ts)), (2, PreTrakStats::ZERO, Some(e2)));
        let row6 = mixed_row(6);
        let (got6, p, s) = measure_one(&mut ts, &row6, style, scale, Some(173.0));
        assert_eq!((p, s), (1, HIT));
        let mut reference = blobs.text_system();
        assert!(reference.set_script_fallback(*b"Hebr", "PreTrakHebr"));
        let ref6 = shape_one(&mut reference, &row6, style, scale, Some(173.0));
        assert_same_layout(&got6, &ref6, row6.len(), "script fallback parity");

        // Direct `FontCollection` mutation without bumping `shaped_epoch` (e.g. `dispatch.rs`
        // when `has_unresolved_fallback == false`) must still disarm via `mutation_epoch()`.
        let extra = FontBlob::from_vec(make_test_font("PreTrakExtraEpoch", &['\u{00A5}'], false));
        let shaped_before = ts.text_epoch();
        register_one(&mut ts, extra);
        assert_eq!(ts.text_epoch(), shaped_before);
        let e3 = ts.pre_trak_epoch();
        assert_ne!(e3.1, e2.1);
        let (_, p, s) = measure_one(&mut ts, &clean_cjk_emoji_row(7), style, scale, None);
        assert_eq!((p, s, hint(&ts)), (1, PreTrakStats::ZERO, Some(e2)));
        let (_, p, s) = measure_one(&mut ts, &mixed_row(8), style, scale, None);
        assert_eq!((p, s, hint(&ts)), (2, PreTrakStats::ZERO, Some(e3)));
        let (_, p, s) = measure_one(&mut ts, &mixed_row(9), style, scale, None);
        assert_eq!((p, s), (1, HIT));

        // Scratch-only `clear_caches()` resets the hint while leaving `shaped_epoch` unchanged.
        ts.engine_scratch.shaper.clear_caches();
        assert_eq!((ts.pre_trak_epoch(), hint(&ts)), (e3, None));
        let (_, p, s) = measure_one(&mut ts, &mixed_row(12), style, scale, None);
        assert_eq!((p, s, hint(&ts)), (2, PreTrakStats::ZERO, Some(e3)));
        ts.engine_scratch.clear_caches();
        assert_eq!(hint(&ts), None);
    }

    #[test]
    fn signed_zero_spacing_bails_out_with_exact_two_pass_parity() {
        let blobs = SharedBlobs::build();
        let (scale, pos_style, neg_style) =
            (1.333_f32, mixed_style("", 0.0), mixed_style("", -0.0));

        let mut unarmed = blobs.text_system();
        let (_, p0, s0) = measure_one(&mut unarmed, &mixed_row(200), neg_style, scale, None);
        assert_eq!((p0, s0, hint(&unarmed)), (2, PreTrakStats::ZERO, None));

        let mut armed = blobs.text_system();
        let _ = shape_one(&mut armed, &mixed_row(201), pos_style, scale, None);
        assert_eq!(hint(&armed), Some(armed.pre_trak_epoch()));
        let row = mixed_row(202);
        let (got, p, s) = measure_one(&mut armed, &row, neg_style, scale, Some(173.0));
        assert_eq!((p, s), (2, PreTrakStats::ZERO));
        let mut reference = blobs.text_system();
        let ref_l = shape_one(&mut reference, &row, neg_style, scale, Some(173.0));
        assert_same_layout(&got, &ref_l, row.len(), "tracking -0.0 parity");

        // A fallback `trak` producing `-0.0` (negative fractional trunc minus positive round)
        // must bail out to the original two-pass retry.
        let neg_cjk = make_trak_blob(
            "PreTrakNegZeroCjk",
            &['\u{00A3}', '今', '日', 'は', '文', '字', '世', '界'],
            [-1, -1, -1, 1, 1],
        );
        let nz_scale = 21.0_f32 / 18.0_f32;
        let nz_run = (18.0_f32 * nz_scale) / nz_scale;
        let nz_trak = font_trak(&mut Traks::new(), &neg_cjk, 0).unwrap().spacing(
            nz_run * nz_scale,
            nz_run,
            true,
        ) / nz_scale;
        assert!(is_neg_zero(nz_trak), "expected -0.0 trak, got {nz_trak:?}");
        let nz_style = TextStyle::new(18.0, 400.0).lh(26.0).family(Family::Named(
            "PreTrakLatin, PreTrakHebr, PreTrakArab, PreTrakNegZeroCjk, PreTrakEmoji",
        ));
        let (mut ts_nz, mut ref_nz) = (blobs.text_system(), blobs.text_system());
        register_one(&mut ts_nz, neg_cjk.clone());
        register_one(&mut ref_nz, neg_cjk);
        let _ = shape_one(&mut ts_nz, "000203 שלום", nz_style, nz_scale, None);
        assert_eq!(hint(&ts_nz), Some(ts_nz.pre_trak_epoch()));
        let row_nz = mixed_row(204);
        let (got_nz, p, s) = measure_one(&mut ts_nz, &row_nz, nz_style, nz_scale, Some(173.0));
        let bailed = PreTrakStats {
            attempts: 1,
            hits: 0,
            fallbacks: 0,
        };
        assert_eq!((p, s), (2, bailed));
        let ref_nz_l = shape_one(&mut ref_nz, &row_nz, nz_style, nz_scale, Some(173.0));
        assert_same_layout(&got_nz, &ref_nz_l, row_nz.len(), "trak -0.0 parity");
        assert!(ts_nz.engine_scratch.shaper.pre_trak_scratch.is_empty());

        let sls = SpanLetterSpacings::new(&[], |_| 0.0);
        let n = row_nz.len();
        assert!(
            sls.matches_preselected(&got_nz, n, &[], 0.0, 0.0, 1.0, &[(0..n, 0.5)], |_, _| 0.5)
        );
        assert!(!sls.matches_preselected(
            &got_nz,
            n,
            &[],
            -0.0,
            0.0,
            1.0,
            &[(0..n, 0.5)],
            |_, _| 0.5
        ));
        assert!(!sls.matches_preselected(
            &got_nz,
            n,
            &[],
            0.0,
            -0.0,
            1.0,
            &[(0..n, 0.5)],
            |_, _| 0.5
        ));
        assert!(!sls.matches_preselected(
            &got_nz,
            n,
            &[],
            0.0,
            0.5,
            1.0,
            &[(0..n, -0.0)],
            |_, _| 0.0
        ));
        assert!(!sls.matches_preselected(
            &got_nz,
            n,
            &[],
            0.0,
            0.5,
            1.0,
            &[(0..n, 0.0)],
            |_, _| -0.0
        ));
    }

    #[test]
    fn secret_and_redacted_rows_are_isolated_from_pre_trak() {
        let blobs = SharedBlobs::build();
        let style = mixed_style("", 0.0);
        let scale = 2.0_f32;
        let mut ts = blobs.text_system();

        let _ = take_stats();
        let s_row = mixed_row(10);
        let _ = ts.layout_input(
            &TextInput::plain(&s_row, &[], style),
            scale,
            None,
            Alignment::Start,
            Keep::Secret,
        );
        let r_row = mixed_row(11);
        let redacted_input = TextInput {
            redacted: true,
            ..TextInput::plain(&r_row, &[], style)
        };
        let _ = ts.layout_input(&redacted_input, scale, None, Alignment::Start, Keep::Owned);
        assert_eq!(take_stats(), PreTrakStats::ZERO);
        assert_eq!(ts.engine_scratch.shaper.fallback_trak_retry_epoch, None);

        let _ = ts.layout_rich_styled(
            &mixed_row(12),
            &[],
            &[],
            style,
            scale,
            None,
            RichLayoutOptions::new(),
        );
        assert_eq!(
            ts.engine_scratch.shaper.fallback_trak_retry_epoch,
            Some(ts.pre_trak_epoch())
        );

        let _ = take_stats();
        let s_row2 = mixed_row(13);
        let got_secret = ts.layout_input(
            &TextInput::plain(&s_row2, &[], style),
            scale,
            None,
            Alignment::Start,
            Keep::Secret,
        );
        let r_row2 = mixed_row(14);
        let redacted_input2 = TextInput {
            redacted: true,
            ..TextInput::plain(&r_row2, &[], style)
        };
        let got_redacted =
            ts.layout_input(&redacted_input2, scale, None, Alignment::Start, Keep::Owned);
        assert_eq!(take_stats(), PreTrakStats::ZERO);

        let mut reference = blobs.text_system();
        let ref_secret = reference.layout_rich_styled(
            &s_row2,
            &[],
            &[],
            style,
            scale,
            None,
            RichLayoutOptions::new(),
        );
        let ref_redacted = reference.layout_rich_styled(
            &r_row2,
            &[],
            &[],
            style,
            scale,
            None,
            RichLayoutOptions::new(),
        );
        assert_eq!(layout_sig(&got_secret), layout_sig(&ref_secret));
        assert_eq!(layout_sig(&got_redacted), layout_sig(&ref_redacted));
    }
}
