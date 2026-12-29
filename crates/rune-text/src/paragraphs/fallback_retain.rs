//! Selective paragraph retention and partial refresh across additive system fallback font arrivals.
//!
//! When an additive system fallback font arrives (CJK, Arabic, emoji, symbols, math, or an
//! installed family loaded on demand), `TextSystem::invalidate_for_system_fallback` advances
//! `shaped_epoch` and extends `fallback_chain` while keeping `TextSystem::paragraphs`.
//!
//! On the next layout of a `ParagraphLayout`:
//! - **Tier 1 (`unclean_shaped == 0`):** Strict O(1) whole-layout promotion via interior-mutable
//!   `ParagraphLayout::shaped_epoch` (`Cell<u64>`) with zero `Vec<Paragraph>` clones (even when
//!   externally shared), zero `Entry::cost` re-scaling, and O(1) uncached cost lookup.
//! - **Tier 2 (`unclean_shaped > 0`):** Skips waiting and `base_clean` paragraphs in O(1),
//!   inspects only `!is_base_clean()` shaped paragraphs, and reshapes solely the dirty subset in
//!   place (or poisons their keys on an edit+arrival frame so `lay_out_paragraphs` keeps clean
//!   paragraphs while reshaping only edited and unclean ones).

mod settled;

use super::*;

/// Mask XOR'd into `!is_base_clean()` paragraph keys on an edit+arrival frame so
/// `lay_out_paragraphs` never reuses stale unclean paragraphs while keeping clean ones.
const FALLBACK_POISON_MASK: u64 = 0x9e37_79b9_7f4a_7c15;

/// Resolved primary face identity recorded on [`Keyed`] to prove an additive fallback arrival
/// did not change primary font selection, weight synthesis, or printable-ASCII coverage.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PrimaryFace {
    pub(super) blob_id: u64,
    pub(super) face_index: u32,
    pub(super) synthesis: crate::fonts::locale::Synthesis,
    pub(super) covers_printable_ascii: bool,
}

/// Resolves `PrimaryFace` before shaping a plain-block paragraph layout.
pub(super) fn resolve_layout_primary_face(ts: &mut TextSystem, no_pills_or_blocks: bool, style: TextStyle) -> Option<PrimaryFace> {
    if !no_pills_or_blocks || !ts.font_state.script_fallbacks.is_empty() || ts.has_measurer() {
        return None;
    }
    if ts.needs_system_mono(style.family, false) { ts.system_mono(); }
    if let Family::Named(list) = style.family { ts.load_installed(list); }
    resolve_stable_primary_face(ts, style.family, style.weight, style.italic)
}

/// Computes `(stamped_epoch, final_primary_face)` after shaping, preserving `epoch_start` if a
/// synchronous fallback fired mid-build so earlier paragraphs are refreshed on the next frame.
pub(super) fn finish_build_epoch(ts: &mut TextSystem, epoch_start: u64, primary_face: Option<PrimaryFace>, style: TextStyle) -> (u64, Option<PrimaryFace>) {
    if ts.shaped_epoch == epoch_start {
        return (ts.shaped_epoch, primary_face);
    }
    let kept = ts
        .is_system_fallback_epoch(epoch_start)
        .then(|| resolve_stable_primary_face(ts, style.family, style.weight, style.italic))
        .flatten()
        .filter(|&now| Some(now) == primary_face);
    (epoch_start, kept)
}

/// Computes `(newline, blank_box)` using the exact formula in `lay_out_paragraphs`.
pub(super) fn expected_blank_metrics(ts: &mut TextSystem, style: TextStyle, scale: f32) -> (f32, [f32; 3]) {
    let line = style.line_px() * scale;
    let (asc, desc) = ts.primary_extents(style.family, style.weight, style.italic).unwrap_or((0.8, 0.2));
    let (asc_px, desc_px) = (asc * style.size * scale, desc.abs() * style.size * scale);
    let newline = 0.25 * (asc_px + desc_px);
    let (qa, qd) = (asc_px.round(), desc_px.round());
    (newline, [qa + ((line - (qa + qd)) * 0.5).floor(), asc_px, desc_px])
}

/// Resolves the first currently-registered populated named family's selected face for
/// `(family, weight, italic)`.
///
/// Rejects `FontFamilyName::Generic(_)` prefixes before the first registered named family, and on
/// Windows mirrors DirectWrite's nearest-weight selection (`layout::shape::predict_stack_dw_face`)
/// while rejecting non-variable system faces requiring synthetic bold (`weight >= 600` with nearest
/// face `< 600`), so shared-family priority changes, DirectWrite weight shifts, and same-family
/// bold arrivals always force full invalidation.
pub(super) fn resolve_stable_primary_face(
    ts: &mut TextSystem,
    family: Family,
    weight: f32,
    italic: bool,
) -> Option<PrimaryFace> {
    let system = ts.font_state.system_mono.as_deref().unwrap_or_default();
    let candidates: Vec<FontFamilyName<'_>> = match family {
        Family::Sans => family_list(&ts.sans, system, &ts.sans),
        Family::Mono => family_list(&ts.mono, system, &ts.sans),
        Family::Named(list) => named_list(list, system).into_iter().chain(family_list(&ts.sans, system, &ts.sans)).collect(),
        Family::SystemMono => system.iter().map(|n| FontFamilyName::named(n.as_str())).chain(family_list(&ts.mono, system, &ts.sans)).collect(),
    };
    let mut first_id = None;
    for cand in candidates {
        match cand {
            FontFamilyName::Generic(_) => return None,
            FontFamilyName::Named(name) => {
                if let Some(id) = ts.font_state.family_aliases.resolve_id(&ts.font_state.fonts, &name)
                    && ts.font_state.fonts.family(id).is_some_and(|fam| !fam.fonts().is_empty())
                {
                    first_id = Some(id);
                    break;
                }
            }
        }
    }
    let id = first_id?;
    let mut query_weight = weight;
    if cfg!(target_os = "windows")
        && ts.font_state.font_files.family_ids().contains(&id)
        && let Some(fam) = ts.font_state.fonts.family(id)
        && !fam.fonts().iter().any(|f| f.has_weight_axis())
    {
        use crate::fonts::locale::{FontStyle as RuneStyle, FontWidth as RuneWidth};
        let has_italic = italic
            && fam.fonts().iter().any(|f| f.width() == RuneWidth::NORMAL && f.style() != RuneStyle::Normal);
        let lean = |w: f32| (w - 400.0) * (weight - 400.0);
        if let Some(near) = fam
            .fonts()
            .iter()
            .filter(|f| {
                f.width() == RuneWidth::NORMAL
                    && if has_italic { f.style() != RuneStyle::Normal } else { f.style() == RuneStyle::Normal }
            })
            .map(|f| f.weight().value())
            .min_by(|a, b| (a - weight).abs().total_cmp(&(b - weight).abs()).then_with(|| lean(*b).total_cmp(&lean(*a))))
        {
            if weight >= 600.0 && near < 600.0 {
                return None;
            }
            query_weight = near;
        }
    }
    use crate::fonts::locale::{Attributes as RuneAttrs, FontStyle as RuneStyle, FontWeight as RuneWeight, FontWidth as RuneWidth};
    let attrs = RuneAttrs::new(
        RuneWidth::NORMAL,
        if italic { RuneStyle::Italic } else { RuneStyle::Normal },
        RuneWeight::new(query_weight),
    );
    match ts.font_state.fonts.for_each_matching_face(id, attrs, |face| {
        let Some(charmap) = face.charmap_index().charmap(face.blob().as_ref()) else {
            return std::ops::ControlFlow::Continue(());
        };
        let (blob_id, face_index) = (face.blob().id(), face.index());
        let covers_printable_ascii = !face.has_unicode_ranges()
            && crate::layout::shape::printable_ascii_fully_covered_rune(blob_id, face_index, &charmap);
        let synthesis = crate::fonts::collection::matching::compute_synthesis(face, attrs);
        std::ops::ControlFlow::Break(PrimaryFace { blob_id, face_index, synthesis, covers_printable_ascii })
    }) {
        std::ops::ControlFlow::Break(primary) => Some(primary),
        std::ops::ControlFlow::Continue(()) => None,
    }
}

/// Whether `layout` for paragraph text `words` is proven immune to additive system fallback
/// registrations while `primary` remains the selected primary face.
pub(super) fn is_paragraph_base_clean(layout: &BrokenParagraph, words: &str, primary: PrimaryFace, no_overrides: bool) -> bool {
    if !no_overrides {
        return false;
    }
    if words.is_empty() {
        return !layout.lines().any(|line| {
            line.items().any(|item| match item {
                PositionedItem::GlyphRun(gr) => !crate::is_hidden_size(gr.run().font_size()),
                PositionedItem::InlineBox(_) => true,
            })
        });
    }
    let ascii_fast = words.bytes().all(|b| (0x20..=0x7E).contains(&b) || b == b'\t');
    if !ascii_fast {
        if words.chars().any(|c| c == '\u{2029}' || crate::fonts::needs_no_font(c)) {
            return false;
        }
        let mut routes = Vec::new();
        crate::fonts::fallback::routes_into(words, &mut routes);
        if !routes.is_empty() {
            return false;
        }
    }
    let mut saw_run = false;
    let mut non_ascii_font: Option<(crate::fonts::blob::FontBlob, u32)> = None;
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { return false };
            let run = gr.run();
            if crate::is_hidden_size(run.font_size()) {
                continue;
            }
            saw_run = true;
            let font = run.font();
            if font.blob.id() != primary.blob_id
                || font.index != primary.face_index
                || !synthesis_matches_fontique(font.synthesis, primary.synthesis)
            {
                return false;
            }
            if gr.glyphs().any(|g| g.id == 0) {
                return false;
            }
            if !ascii_fast && non_ascii_font.is_none() {
                non_ascii_font = Some((font.blob.clone(), font.index));
            }
        }
    }
    if !saw_run {
        return false;
    }
    if ascii_fast {
        return true;
    }
    if crate::fonts::WEB_PLATFORM_TEXT { return false; }
    let Some((blob, index)) = non_ascii_font else { return false };
    let Ok(face) = rune_font::FontRef::from_index(blob.as_ref(), index) else { return false };
    let Ok(charmap) = face.cmap() else { return false };
    words.chars().all(|ch| charmap.map(ch).is_some_and(|gid| gid != rune_font::GlyphId::NOTDEF))
}

/// Compares a run's `Synthesis` (which may originate from `parley`/`fontique 0.12`, where `slnt`
/// carries the inverted CSS sign) against `matching::compute_synthesis`'s `primary` synthesis.
pub(super) fn synthesis_matches_fontique(
    from_fontique: crate::fonts::locale::Synthesis,
    primary: crate::fonts::locale::Synthesis,
) -> bool {
    if from_fontique == primary {
        return true;
    }
    if from_fontique.embolden != primary.embolden
        || from_fontique.skew != primary.skew
        || from_fontique.len != primary.len
    {
        return false;
    }
    from_fontique
        .variation_settings()
        .iter()
        .zip(primary.variation_settings())
        .all(|(&(ftag, fval), &(ptag, pval))| {
            ftag == ptag && (fval == pval || (ftag == *b"slnt" && fval == -pval))
        })
}

fn ascii_line_eq(a: &AsciiLine, b: &AsciiLine) -> bool {
    a.fixed_pitch == b.fixed_pitch
        && a.height.to_bits() == b.height.to_bits()
        && a.widest.to_bits() == b.widest.to_bits()
        && a.advance.iter().zip(&b.advance).all(|(x, y)| x.to_bits() == y.to_bits())
}

fn refresh_keyed_hint(pl: &ParagraphLayout, spec: &TextInput<'_>) {
    if let Some(k) = pl.keyed.as_ref()
        && k.model_id.is_some()
        && let Some(h) = lookup_edit_hint(spec.content)
    {
        k.refresh_hint_rev(spec.content, spec.shape_key, h);
    }
}

/// Metadata describing a stale `self.paragraphs` hit being validated for promotion/refresh.
#[derive(Clone, Copy)]
pub(super) struct CachedHitMeta {
    pub(super) was_promoted: bool,
    pub(super) sole_owner: bool,
    pub(super) same_owned_prev: bool,
    pub(super) in_last: bool,
}

impl TextSystem {
    /// Checks document-level primary face, blank/newline metrics, and (when waiting) `AsciiLine`
    /// parity at the current `shaped_epoch`.
    fn verify_doc_invariants(&mut self, p: &ParagraphLayout, spec: &TextInput<'_>, scale: f32, expected: PrimaryFace) -> bool {
        if self.has_measurer()
            || !self.font_state.script_fallbacks.is_empty()
            || resolve_stable_primary_face(self, spec.style.family, spec.style.weight, spec.style.italic) != Some(expected)
        {
            return false;
        }
        let (newline, blank_box) = expected_blank_metrics(self, spec.style, scale);
        if p.newline.to_bits() != newline.to_bits()
            || p.blank_box[0].to_bits() != blank_box[0].to_bits()
            || p.blank_box[1].to_bits() != blank_box[1].to_bits()
            || p.blank_box[2].to_bits() != blank_box[2].to_bits()
        {
            return false;
        }
        if let Some(lz) = p.lazy.as_deref() {
            if !expected.covers_printable_ascii
                || lz.style != spec.style
                || lz.scale.to_bits() != scale.to_bits()
                || lz.wrap_anywhere != spec.wrap_anywhere
                || lz.mono_tab_columns != spec.mono_tab_columns
                || lz.byte_order != spec.is_byte_order()
                || &*lz.element_features != spec.element_features
            {
                return false;
            }
            let shaped = self.shaped;
            let fresh = self.ascii_line_with(lz.style, lz.scale, lz.wrap_anywhere, &lz.element_features);
            self.shaped = shaped;
            if !fresh.is_some_and(|f| ascii_line_eq(&f, &lz.ascii)) {
                return false;
            }
        }
        true
    }

    fn can_retain_across_fallback(&mut self, p: &ParagraphLayout, spec: &TextInput<'_>, scale: f32) -> Option<PrimaryFace> {
        if !self.is_system_fallback_epoch(p.shaped_epoch.get()) {
            return None;
        }
        let prev_primary = p.keyed.as_ref()?.primary_face?;
        self.verify_doc_invariants(p, spec, scale, prev_primary).then_some(prev_primary)
    }

    /// Computes sole-ownership metadata for a stale `self.paragraphs` hit and attempts promotion/refresh.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_refresh_cached_hit_across_fallback(
        &mut self, key: u64, prev: &mut layout::PrevLayout<'_>, spec: &TextInput<'_>, effective_proof: SpanProof,
        input: bool, scale: f32, max_width: Option<f32>, align: Alignment, trimmed_ll: &[LineLayout], whole: u64, g: u32,
    ) -> Option<Rc<ParagraphLayout>> {
        let (stale_rc, was_promoted) = { let e = self.paragraphs.get(&key)?; (e.value.clone(), e.is_promoted()) };
        let same_owned_prev = matches!(prev, layout::PrevLayout::Owned(TextLayout::Paragraphs(p)) if Rc::ptr_eq(p, &stale_rc));
        let in_last = self.last_paragraphs.as_ref().is_some_and(|l| Rc::ptr_eq(l, &stale_rc));
        let sole_owner = Rc::strong_count(&stale_rc) == 2 + usize::from(same_owned_prev) + usize::from(in_last) && Rc::weak_count(&stale_rc) == 0;
        drop(stale_rc);
        let meta = CachedHitMeta { was_promoted, sole_owner, same_owned_prev, in_last };
        self.try_refresh_same_key_across_fallback(key, Some(meta), prev, spec, effective_proof, input, scale, max_width, align, trimmed_ll, whole, g)
    }

    /// Promotes (Tier 1) or selectively refreshes (Tier 2) a stale same-key `ParagraphLayout`
    /// across additive system fallback arrivals without rebuilding unaffected paragraphs.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_refresh_same_key_across_fallback(
        &mut self,
        key: u64,
        cached_meta: Option<CachedHitMeta>,
        prev: &mut layout::PrevLayout<'_>,
        spec: &TextInput<'_>,
        effective_proof: SpanProof,
        input: bool,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        trimmed_ll: &[LineLayout],
        whole: u64,
        g: u32,
    ) -> Option<Rc<ParagraphLayout>> {
        let probe = match cached_meta {
            Some(_) => self.paragraphs.get(&key)?.value.clone(),
            None => match prev {
                layout::PrevLayout::Owned(TextLayout::Paragraphs(p)) => p.clone(),
                layout::PrevLayout::Borrowed(TextLayout::Paragraphs(p)) => p.clone(),
                _ => return None,
            },
        };
        if probe.whole != whole
            || probe.scale.to_bits() != scale.to_bits()
            || probe.max_width != max_width
            || probe.align != align
            || probe.text_indent != spec.text_indent
            || probe.hanging_indent != spec.hanging_indent
            || probe.code_block != spec.code_block
            || !crate::layout::indent::same_line_layouts(&probe.line_layouts, trimmed_ll)
        {
            return None;
        }
        let primary = self.can_retain_across_fallback(&probe, spec, scale)?;
        let unclean_count = probe.keyed.as_ref()?.unclean_shaped;
        let no_pills_or_blocks = trimmed_ll.is_empty()
            && spec.pills.is_empty()
            && spec.span_boxes.is_empty()
            && spec.inline_boxes.is_empty()
            && spec.line_widgets.is_empty()
            && spec.no_wrap_ranges.is_empty()
            && spec.span_styles.is_empty()
            && spec.text_indent == 0.0
            && spec.blocks.iter().all(|&b| b == Block::Paragraph);

        let mut layout_spans: Vec<Span> = Vec::new();
        let mut layout_disjoint = true;
        let mut dirty_indices = Vec::new();
        let mut newly_clean = Vec::new();
        if unclean_count > 0 {
            let (ls, ld, _) = span::resolve_layout_spans(spec.spans, effective_proof);
            layout_spans = ls;
            layout_disjoint = ld;
            let mut cur = probe.shift_cursor_at(0);
            for (i, p) in probe.paragraphs.iter().enumerate() {
                if !p.is_shaped() || p.is_base_clean() {
                    continue;
                }
                let (a, b) = p.byte_range_shifted(cur.delta_at(i));
                if a > b || b > spec.content.len() || !spec.content.is_char_boundary(a) || !spec.content.is_char_boundary(b) {
                    return None;
                }
                let words = &spec.content[a..b];
                let no_para_overrides = no_pills_or_blocks
                    && (layout_spans.is_empty() || spans_in(&layout_spans, a, b, &[], layout_disjoint).next().is_none());
                if is_paragraph_base_clean(&p.layout, words, primary, no_para_overrides) {
                    newly_clean.push(i);
                } else {
                    dirty_indices.push(i);
                }
            }
            if !dirty_indices.is_empty() && !no_pills_or_blocks {
                return None;
            }
        }

        let want_disjoint = if effective_proof.is_sorted_disjoint() {
            true
        } else if effective_proof != SpanProof::UNCERTIFIED {
            false
        } else {
            span::is_slice_sorted_disjoint(spec.spans)
        };
        let want_proof = SpanProof::from_resolved(probe.span_proof.is_paint_only(), want_disjoint);

        // Tier 1 / zero-dirty promotion: strictly O(1) via interior-mutable `shaped_epoch` and
        // shared `Rc<Vec<Paragraph>>` header cloning on proof changes — zero `Vec<Paragraph>`
        // copies, 100% immutable shared snapshots, zero `Entry::cost` re-scaling, and O(1) tracking.
        if dirty_indices.is_empty() {
            if let Some(meta) = cached_meta {
                let proof_changed = probe.disjoint_spans != want_disjoint || probe.span_proof != want_proof;
                if meta.sole_owner && (!newly_clean.is_empty() || proof_changed) {
                    drop(probe);
                    if meta.same_owned_prev { *prev = layout::PrevLayout::None; }
                    if meta.in_last { self.last_paragraphs = None; }
                    let pl_rc = {
                        let entry = self.paragraphs.get_mut(&key)?;
                        let pl = Rc::get_mut(&mut entry.value)?;
                        if !newly_clean.is_empty() {
                            let paras = Rc::make_mut(&mut pl.paragraphs);
                            for i in newly_clean { paras[i].set_base_clean(true); }
                            if let Some(k) = pl.keyed.as_mut() { k.unclean_shaped = 0; }
                        }
                        refresh_keyed_hint(pl, spec);
                        pl.shaped_epoch.set(self.shaped_epoch);
                        Lazy::roll_shaped_epoch(&pl.lazy, self.shaped_epoch);
                        if proof_changed {
                            let (old_id, new_id) = (pl.id, types::ParagraphLayoutId::next());
                            (pl.id, pl.disjoint_spans, pl.span_proof) = (new_id, want_disjoint, want_proof);
                            Lazy::roll_owner_id(&mut pl.lazy, old_id, new_id);
                        }
                        entry.value.clone()
                    };
                    if meta.in_last { self.last_paragraphs = Some(pl_rc.clone()); }
                    return Some(pl_rc);
                }
                probe.shaped_epoch.set(self.shaped_epoch);
                Lazy::roll_shaped_epoch(&probe.lazy, self.shaped_epoch);
                refresh_keyed_hint(&probe, spec);
                if !proof_changed {
                    return Some(probe);
                }
                let updated = Rc::new(probe.with_span_proof(want_disjoint, want_proof));
                self.paragraphs.replace_value_shared_paragraphs(&key, updated.clone());
                return Some(updated);
            }
            drop(probe);
            let mut pl_rc = match std::mem::replace(prev, layout::PrevLayout::None) {
                layout::PrevLayout::Owned(TextLayout::Paragraphs(p)) => p,
                layout::PrevLayout::Borrowed(TextLayout::Paragraphs(p)) => p.clone(),
                _ => return None,
            };
            pl_rc.shaped_epoch.set(self.shaped_epoch);
            Lazy::roll_shaped_epoch(&pl_rc.lazy, self.shaped_epoch);
            refresh_keyed_hint(&pl_rc, spec);
            if pl_rc.disjoint_spans != want_disjoint || pl_rc.span_proof != want_proof {
                if let Some(pl) = Rc::get_mut(&mut pl_rc) {
                    let (old_id, new_id) = (pl.id, types::ParagraphLayoutId::next());
                    (pl.id, pl.disjoint_spans, pl.span_proof) = (new_id, want_disjoint, want_proof);
                    Lazy::roll_owner_id(&mut pl.lazy, old_id, new_id);
                } else {
                    pl_rc = Rc::new(pl_rc.with_span_proof(want_disjoint, want_proof));
                }
            }
            let cost = pl_rc.keyed.as_ref().map(|k| k.cost_units.get() as usize).filter(|&c| c > 0).unwrap_or_else(|| {
                let c = pl_rc.cache_cost_fast();
                if let Some(k) = pl_rc.keyed.as_ref() { k.cost_units.set(c.min(u32::MAX as usize) as u32); }
                c
            });
            let pl_whole = pl_rc.whole;
            self.paragraphs.insert(key, Entry::new(pl_rc.clone(), g, cost, pl_whole).with_tracked_whole());
            return Some(pl_rc);
        }

        // Tier 2: reshape only `dirty_indices` in place.
        drop(probe);
        let (mut pl_rc, was_promoted, in_last) = match cached_meta {
            Some(meta) if meta.sole_owner => {
                if meta.same_owned_prev { *prev = layout::PrevLayout::None; }
                if meta.in_last { self.last_paragraphs = None; }
                (self.paragraphs.remove_for_inplace(&key)?.value, meta.was_promoted, meta.in_last)
            }
            Some(meta) => (self.paragraphs.remove(&key)?.value, meta.was_promoted, false),
            None => {
                let taken = match std::mem::replace(prev, layout::PrevLayout::None) {
                    layout::PrevLayout::Owned(TextLayout::Paragraphs(p)) => p,
                    layout::PrevLayout::Borrowed(TextLayout::Paragraphs(p)) => p.clone(),
                    _ => return None,
                };
                let in_last = self.last_paragraphs.as_ref().is_some_and(|l| Rc::ptr_eq(l, &taken));
                if in_last && Rc::strong_count(&taken) == 2 && Rc::weak_count(&taken) == 0 {
                    self.last_paragraphs = None;
                }
                (taken, false, in_last)
            }
        };

        let pl = Rc::make_mut(&mut pl_rc);
        pl.materialize_shifts();
        refresh_keyed_hint(pl, spec);
        if !newly_clean.is_empty() {
            let paras = Rc::make_mut(&mut pl.paragraphs);
            for i in newly_clean { paras[i].set_base_clean(true); }
        }

        let line = spec.style.line_px() * scale;
        let para_pretty = spec.by_line && spec.pretty && !input;
        let mut epoch_before = self.shaped_epoch;
        let mut attempts = 0usize;
        loop {
            for &i in &dirty_indices {
                let (a, b, flow, para_key) = {
                    let p = pl.paragraph(i).expect("dirty index");
                    (p.start_byte(), p.end_byte(), p.flow(), p.key)
                };
                let words = &spec.content[a..b];
                let spans_vec: Vec<Span> = if layout_spans.is_empty() {
                    Vec::new()
                } else {
                    spans_in(&layout_spans, a, b, &[], layout_disjoint).collect()
                };
                let para_dir = if spec.is_byte_order() { TextDir::ByteOrder } else { TextDir::Fixed(flow) };
                let para_in = TextInput {
                    shape_key: Some(para_key),
                    hanging_indent: spec.hanging_indent,
                    element_features: spec.element_features,
                    mono_tab_columns: spec.mono_tab_columns,
                    line_height_mode: spec.line_height_mode,
                    word_break: spec.word_break, word_spacing: spec.word_spacing, font_width: spec.font_width, font_synthesis: spec.font_synthesis,
                    wrap_anywhere: spec.wrap_anywhere,
                    wrap_trailing_spaces: spec.wrap_trailing_spaces,
                    pretty: para_pretty,
                    dir: para_dir, language: spec.language,
                    redacted: spec.redacted,
                    ..TextInput::plain(words, &spans_vec, spec.style)
                };
                self.reshape_dirty_para(pl, i, &para_in, scale, max_width, align, a == b, line, primary, spans_vec.is_empty());
            }
            if self.shaped_epoch == epoch_before { break; }
            attempts += 1;
            if !self.is_system_fallback_epoch(epoch_before) || !self.verify_doc_invariants(pl, spec, scale, primary) || attempts > 2 {
                *prev = layout::PrevLayout::None;
                return None;
            }
            epoch_before = self.shaped_epoch;
        }
        self.reflow_after_dirty(pl, dirty_indices[0], primary, spec.hanging_indent, spec.style, scale, max_width, spec.wrap_anywhere, spec.wrap_trailing_spaces, align, |a, b| Cow::Borrowed(&spec.content[a..b]));
        Lazy::roll_shaped_epoch(&pl.lazy, self.shaped_epoch);
        (pl.disjoint_spans, pl.span_proof) = (want_disjoint, want_proof);
        let (cost, sb, sc, extra_bytes) = pl.cache_cost_parts();
        if extra_bytes == 0 {
            if let Some(lz) = pl.lazy.as_mut() { Rc::make_mut(lz).cost_stats = (pl.id, sb, sc); }
            if let Some(k) = pl.keyed.as_ref() { k.cost_shaped.set(Some((sb, sc))); }
        }
        if let Some(k) = pl.keyed.as_ref() { k.cost_units.set(cost.min(u32::MAX as usize) as u32); }
        let pl_whole = pl_rc.whole;
        self.paragraphs.insert(key, Entry::new(pl_rc.clone(), g, cost, pl_whole).with_promoted(was_promoted));
        if in_last { self.last_paragraphs = Some(pl_rc.clone()); }
        Some(pl_rc)
    }

    fn reshape_dirty_para(&mut self, pl: &mut ParagraphLayout, i: usize, para_in: &TextInput<'_>, scale: f32, max_width: Option<f32>, align: Alignment, blank: bool, line: f32, primary: PrimaryFace, no_spans: bool) {
        let new_layout = self.layout_input(para_in, scale, max_width, align, Keep::Owned);
        let new_h = if blank { new_layout.height().max(line) } else { new_layout.height() };
        let new_w = [new_layout.width(), new_layout.full_width()];
        let clean = is_paragraph_base_clean(&new_layout, para_in.content, primary, no_spans);
        let paras = Rc::make_mut(&mut pl.paragraphs);
        let old_layout = std::mem::replace(&mut paras[i].layout, new_layout);
        if para_in.redacted {
            old_layout.redacted.set(true);
        }
        self.layouts.recycle_owned_layout(old_layout);
        let p = &mut paras[i];
        (p.height, p.widths, p.y_frac) = (new_h, new_w, 0.0);
        p.set_base_clean(clean);
        p.refresh_visual_lines();
    }

    fn reflow_after_dirty<'a>(&mut self, pl: &mut ParagraphLayout, first: usize, primary: PrimaryFace, hanging_indent: HangingIndent, style: TextStyle, scale: f32, max_width: Option<f32>, wrap_anywhere: bool, wrap_trailing_spaces: bool, align: Alignment, slice: impl Fn(usize, usize) -> Cow<'a, str>) {
        let (line, waiting_line_h) = (style.line_px() * scale, pl.lazy.as_deref().map(|l| l.ascii.height));
        let advance_y = |acc: f64, p: &Paragraph| lazy::advance_paragraph_y(acc, p, waiting_line_h);
        let mut y = if first == 0 { 0.0f64 } else if pl.keyed.as_ref().is_some_and(|k| k.exact_int_y) { f64::from(pl.paragraph(first).expect("first < len").y) } else { pl.paragraphs[..first].iter().fold(0.0f64, advance_y) };
        let mut line_offset = if first == 0 { 0u32 } else { let prev_p = pl.paragraph(first - 1).expect("first > 0"); prev_p.line_offset.saturating_add(flow::para_visual_lines(prev_p.raw).min(u32::MAX as usize) as u32) };
        for p in &mut Rc::make_mut(&mut pl.paragraphs)[first..] {
            let shaped = p.is_shaped();
            let multi = shaped && p.has_multiple_visual_lines();
            let want_frac = if multi { (y - y.floor()) as f32 } else { 0.0 };
            if multi && (want_frac - p.y_frac).abs() > 1e-5 {
                let (old_id, (ps, pe)) = (crate::layout::id::of(&p.layout), p.apply_byte_shift_and_get(0));
                let words = if hanging_indent.reads_text() { slice(ps, pe) } else { Cow::Borrowed("") };
                line_break::rebreak_rc_at_y_with_gaps(&mut self.engine_scratch, &mut self.layouts, &mut p.layout, &words, &[], crate::CodeBlockLayout::DEFAULT, 0.0, hanging_indent, &[], style.size, scale, max_width, wrap_anywhere, wrap_trailing_spaces, align, f64::from(want_frac), &[]);
                let new_id = crate::layout::id::stamp(&p.layout);
                if let Some(old_id) = old_id { self.rebind_incremental_layout_id(old_id, new_id); }
                (p.height, p.widths) = (if p.is_blank() { p.layout.height().max(line) } else { p.layout.height() }, [p.layout.width(), p.layout.full_width()]);
                p.refresh_visual_lines();
            }
            let (py, y_frac) = if !shaped { Paragraph::waiting_y_parts(y) } else { (if want_frac != 0.0 { y.floor() as f32 } else { y.round() as f32 }, want_frac) };
            p.set_placement(py, y_frac, line_offset);
            line_offset = line_offset.saturating_add(flow::para_visual_lines(p).min(u32::MAX as usize) as u32);
            y = advance_y(y, p);
        }
        let ((width_top2, full_width_top2), total_h) = (types::Top2Width::scan_paragraphs(&pl.paragraphs), y as f32);
        let exact_int_y = total_h < 16_777_216.0 && waiting_line_h.is_none_or(|lh| lh.fract() == 0.0) && pl.paragraphs.iter().all(|p| p.height.fract() == 0.0 && (!p.is_shaped() || p.height.to_bits() != p.layout.height.to_bits() || p.layout.exact_height().fract() == 0.0));
        let next_unclean = pl.paragraphs.iter().filter(|p| p.is_shaped() && !p.is_base_clean()).count().min(u32::MAX as usize) as u32;
        let (old_id, new_id) = (pl.id, types::ParagraphLayoutId::next());
        (pl.id, pl.width, pl.full_width, pl.height) = (new_id, width_top2.max, full_width_top2.max, total_h);
        pl.shaped_epoch.set(self.shaped_epoch);
        if let Some(k) = pl.keyed.as_mut() {
            k.set_metrics(width_top2, full_width_top2, exact_int_y);
            k.set_fallback_summary(Some(primary), next_unclean);
            k.cost_units.set(0);
            k.cost_shaped.set(None);
        }
        if let Some(lz) = pl.lazy.as_mut() && lz.waiting_stats.0 == old_id { Rc::make_mut(lz).waiting_stats.0 = new_id; }
    }

    /// Whether printable-ASCII `words` rendered strictly from unaffected boot faces without `.notdef`.
    fn is_boot_ascii_immune(&self, layout: &BrokenParagraph, words: &str, sys_fams: &[FamilyId]) -> bool {
        if words.is_empty() || !words.bytes().all(|b| (0x20..=0x7E).contains(&b) || b == b'\t') { return false; }
        let mut saw_run = false;
        for line in layout.lines() {
            for item in line.items() {
                let PositionedItem::GlyphRun(gr) = item else { return false };
                if crate::is_hidden_size(gr.run().font_size()) { continue; }
                saw_run = true;
                let bid = gr.run().font().blob.id();
                let boot = self.font_state.fallbacks.own_families.iter().any(|&id| !sys_fams.contains(&id) && self.font_state.fonts.family(id).is_some_and(|f| f.fonts().iter().any(|fc| fc.blob().id() == bid)));
                if !boot || gr.glyphs().any(|g| g.id == 0) { return false; }
            }
        }
        saw_run
    }

    /// Refreshes a stale waiting `ParagraphLayout` across additive fallback arrivals before filling.
    pub(super) fn refresh_waiting_for_fill(&mut self, laid: &mut Rc<ParagraphLayout>) -> bool {
        self.refresh_waiting_inner(laid, None, None).0
    }

    fn refresh_waiting_inner(&mut self, laid: &mut Rc<ParagraphLayout>, edit_range: Option<(usize, usize)>, verified_primary: Option<PrimaryFace>) -> (bool, bool) {
        if !self.is_system_fallback_epoch(laid.shaped_epoch.get()) { return (false, false); }
        let Some(lz) = laid.lazy.clone() else { return (false, false) };
        if laid.scale.to_bits() != lz.scale.to_bits() { return (false, false); }
        let check_dir = if lz.byte_order { TextDir::ByteOrder } else { TextDir::Fixed(lz.start_flow) };
        let check_spec = TextInput { wrap_anywhere: lz.wrap_anywhere, element_features: &lz.element_features, mono_tab_columns: lz.mono_tab_columns, dir: check_dir, redacted: lz.redacted, ..TextInput::plain("", &[], lz.style) };
        let primary = match verified_primary {
            Some(pf) => pf,
            None => match self.can_retain_across_fallback(laid, &check_spec, lz.scale) { Some(pf) => pf, None => return (false, false) },
        };
        let (mut dirty_indices, mut poison_indices) = (Vec::new(), Vec::new());
        if laid.keyed.as_ref().map_or(u32::MAX, |k| k.unclean_shaped) > 0 {
            let (sys_fams, mut cur) = (self.font_state.font_files.family_ids(), laid.shift_cursor_at(0));
            for (i, p) in laid.paragraphs.iter().enumerate() {
                if !p.is_shaped() || p.is_base_clean() { continue; }
                let (a, b) = p.byte_range_shifted(cur.delta_at(i));
                if a > b || b > lz.content.len() { return (false, false); }
                let words = lz.content.slice(a..b);
                if self.is_boot_ascii_immune(&p.layout, &words, &sys_fams) { continue; }
                if edit_range.is_some_and(|(es, ee)| es < b && if es < ee { a < ee } else { a < es }) { poison_indices.push(i); } else { dirty_indices.push(i); }
            }
            if !dirty_indices.is_empty() && (!laid.line_layouts.is_empty() || !laid.line_widgets.is_empty() || laid.text_indent != 0.0 || laid.code_block != crate::CodeBlockLayout::DEFAULT) {
                return (false, false);
            }
        }
        let poisoned = !poison_indices.is_empty();
        if dirty_indices.is_empty() {
            drop(lz);
            if poisoned {
                let paras = Rc::make_mut(&mut Rc::make_mut(laid).paragraphs);
                for i in poison_indices { paras[i].key ^= FALLBACK_POISON_MASK; }
            }
            laid.shaped_epoch.set(self.shaped_epoch);
            Lazy::roll_shaped_epoch(&laid.lazy, self.shaped_epoch);
            return (true, poisoned);
        }
        let mut pl = (**laid).clone();
        pl.materialize_shifts();
        let (line, max_width, align, hi, mut epoch_before, mut attempts) = (lz.style.line_px() * lz.scale, pl.max_width, pl.align, pl.hanging_indent, self.shaped_epoch, 0usize);
        loop {
            for &i in &dirty_indices {
                let (a, b, flow, para_key) = { let p = pl.paragraph(i).expect("dirty index"); (p.start_byte(), p.end_byte(), p.flow(), p.key) };
                let words = lz.content.slice(a..b);
                let spans_vec: Vec<Span> = if lz.spans.is_empty() { Vec::new() } else { spans_in(&lz.spans, a, b, &[], lz.disjoint_spans).collect() };
                let para_in = TextInput { shape_key: Some(para_key), hanging_indent: hi, dir: if lz.byte_order { TextDir::ByteOrder } else { TextDir::Fixed(flow) }, content: &words, spans: &spans_vec, ..check_spec };
                self.reshape_dirty_para(&mut pl, i, &para_in, lz.scale, max_width, align, a == b, line, primary, spans_vec.is_empty());
            }
            if self.shaped_epoch == epoch_before { break; }
            attempts += 1;
            if !self.is_system_fallback_epoch(epoch_before) || !self.verify_doc_invariants(&pl, &check_spec, lz.scale, primary) || attempts > 2 { return (false, false); }
            epoch_before = self.shaped_epoch;
        }
        if poisoned {
            let paras = Rc::make_mut(&mut pl.paragraphs);
            for i in poison_indices { paras[i].key ^= FALLBACK_POISON_MASK; }
        }
        self.reflow_after_dirty(&mut pl, dirty_indices[0], primary, hi, lz.style, lz.scale, max_width, lz.wrap_anywhere, false, align, |a, b| lz.content.slice(a..b));
        drop(lz);
        Lazy::roll_shaped_epoch(&pl.lazy, self.shaped_epoch);
        *laid = Rc::new(pl);
        (true, poisoned)
    }

    /// Validates a stale `prev` layout across additive fallback arrivals for an edit+arrival or
    /// width-change+arrival frame.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_prev_across_fallback(
        &mut self,
        p: Rc<ParagraphLayout>,
        was_owned: bool,
        same_params: impl Fn(&ParagraphLayout) -> bool,
        key_for_whole: impl Fn(u64) -> u64,
        whole: u64,
        input: bool,
        spec: &TextInput<'_>,
        scale: f32,
    ) -> (Option<Rc<ParagraphLayout>>, Option<u64>, bool) {
        if !self.is_system_fallback_epoch(p.shaped_epoch.get()) { return (None, None, false); }
        let mut cand = if same_params(&p) {
            p
        } else {
            let there = key_for_whole(p.whole);
            self.paragraphs
                .get(&there)
                .filter(|e| self.is_system_fallback_epoch(e.value.shaped_epoch.get()))
                .map_or(p, |e| e.value.clone())
        };
        let Some(primary) = self.can_retain_across_fallback(&cand, spec, scale) else { return (None, None, false) };
        let take_for = |c: &ParagraphLayout| (was_owned && same_params(c) && input && c.whole != whole && (c.waiting() || c.paragraphs.len() >= layout::INPLACE_SPLICE_MIN_PARAS)).then(|| key_for_whole(c.whole));
        if cand.keyed.as_ref().map_or(u32::MAX, |k| k.unclean_shaped) == 0 {
            let take = take_for(&cand);
            return (Some(cand), take, false);
        }
        if cand.lazy.is_some() {
            let edit_range = (cand.whole != whole).then(|| {
                let lz = cand.lazy.as_deref().expect("checked lazy");
                let (pref, suff) = lz.content.common_prefix_suffix(spec.content.as_bytes());
                (pref, lz.content.len().saturating_sub(suff))
            });
            let (ok, poisoned) = self.refresh_waiting_inner(&mut cand, edit_range, Some(primary));
            if ok {
                let take = take_for(&cand);
                return (Some(cand), take, poisoned);
            }
        } else if self.refresh_settled_for_edit(&mut cand, spec, scale, input, primary) {
            let take = take_for(&cand);
            return (Some(cand), take, false);
        }
        if !self.is_system_fallback_epoch(cand.shaped_epoch.get()) { return (None, None, false); }
        let mut poisoned = (*cand).clone();
        poisoned.materialize_shifts();
        for para in Rc::make_mut(&mut poisoned.paragraphs) {
            if para.is_shaped() && !para.is_base_clean() {
                para.key ^= FALLBACK_POISON_MASK;
            }
        }
        poisoned.keyed = None;
        (Some(Rc::new(poisoned)), None, true)
    }

    /// Matches clean interior paragraphs between a poisoned unclean paragraph and an edit on an
    /// edit+arrival frame, retaining surviving paragraphs cleanly.
    pub(super) fn match_poisoned_mid_and_retire(
        &mut self,
        found: &[Found],
        old: &[Paragraph],
        before: usize,
        after: usize,
    ) -> Vec<Option<usize>> {
        let n = found.len();
        let old_mid_end = old.len().saturating_sub(after);
        let mut used_old = vec![false; old_mid_end - before];
        let mut mid_kept = vec![None; n - after - before];
        for (idx, slot) in mid_kept.iter_mut().enumerate() {
            let k = before + idx;
            let fk = found[k].3;
            let matched_oi = if k < old_mid_end && old[k].key == fk {
                Some(k)
            } else {
                let from_end = n - k;
                (from_end <= old.len())
                    .then(|| old.len() - from_end)
                    .filter(|&oi| oi >= before && oi < old_mid_end && old[oi].key == fk)
            };
            if let Some(oi) = matched_oi {
                *slot = Some(oi);
                used_old[oi - before] = true;
            }
        }
        for (rel, superseded) in old[before..old_mid_end].iter().enumerate() {
            if !used_old[rel] && !superseded.is_blank() {
            }
        }
        mid_kept
    }
}