//! Zero-`Weak` bounded [`IncrementalEditCache`] and `TextSystem` integration for Stage-1
//! incremental shaping (`#8115`) and Stage-2 prefix/suffix-converging line breaking (`#8116`).
//!
//! Never stores `Rc<BrokenParagraph>` or `Weak<BrokenParagraph>` (`Rc::weak_count > 0` blocks
//! `Rc::get_mut` and `BrokenParagraphPool` recycling); binds to previous layouts strictly via
//! `(shape_key, last_key, LayoutId)` for `Keep::Cached` or caller-borrowed `Option<&BrokenParagraph>`
//! for `Keep::Owned`.

#![forbid(unsafe_code)]

use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::Arc;

use rune_core::tok::{Family, OpticalSize};
use rune_core::zeroize::Zeroizing;

use crate::engine::breaker::splice::{
    IncrementalBreakDiff, rebreak_incremental_from, scan_broken_top2,
};
use crate::engine::incremental::{IncrementalShapeParams, VerifiedFace, face_is_window_safe, scan_text_flags};
use crate::engine::{
    Alignment, AnalysisMode, BaseDirection, BreakParams as EngineBreakParams, BrokenParagraph,
    FamilyStack, Feature, LineHeight, SpanInput, Variation, VerticalAlign,
};
use crate::fonts::fallback;
use crate::fonts::locale::{FontStyle, FontWeight, Language};
use crate::layout::cache::CacheLease;
use crate::layout::id::LayoutId;
use crate::paragraphs::Top2Width;
use crate::paragraphs::keying::hints::{fx_hash_bytes, lookup_edit_hint};
use crate::{CodeBlockLayout, Keep, LineHeightMode, TextInput, TextSystem};

use super::{LINE_BREAK_CONFIG, justify, line_break};

#[path = "incremental_budget.rs"]
mod budget;

pub(crate) use budget::{MAX_INCR_TEXT_BYTES, MIN_INCR_TEXT_BYTES};
use budget::{INCR_SLOTS, TEXT_GROWTH_HEADROOM};

#[cfg(test)]
thread_local! {
    static INCR_SHAPE_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static INCR_SAME_COMMIT_REBREAK_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_incremental_hits() -> (usize, usize) {
    (
        INCR_SHAPE_HITS.with(|c| c.replace(0)),
        INCR_SAME_COMMIT_REBREAK_HITS.with(|c| c.replace(0)),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IncrementalConfigKey {
    shaped_epoch: u64,
    family_features_hash: u64,
    family: Family,
    size_bits: u32,
    weight_bits: u32,
    italic: bool,
    tracking_bits: u32,
    line_height_bits: u32,
    optical_size_bits: u32,
    style_variations: &'static str,
    style_features: &'static str,
    element_features: Box<[([u8; 4], u16)]>,
    line_height_mode: LineHeightMode,
    scale_bits: u32,
    base: BaseDirection,
    byte_order: bool,
    no_wrap_analysis: bool,
    wrap_anywhere: bool,
    text_indent_bits: u32,
    hanging_indent_bits: (u8, u32),
    allow_keyboard_route: bool,
    chosen_language: Option<Language>,
    explicit_language: bool,
}

impl IncrementalConfigKey {
    #[allow(clippy::too_many_arguments)]
    fn build(
        shaped_epoch: u64,
        family_features_hash: u64,
        spec: &TextInput<'_>,
        scale: f32,
        base: BaseDirection,
        byte_order: bool,
        no_wrap_analysis: bool,
        allow_keyboard_route: bool,
        chosen_language: Option<Language>,
    ) -> Self {
        let style = spec.style;
        let optical_size_bits = match style.optical_size {
            OpticalSize::Fixed(o) if o.is_finite() && o > 0.0 => o.to_bits(),
            _ => 0,
        };
        Self {
            shaped_epoch,
            family_features_hash,
            family: style.family,
            size_bits: style.size.to_bits(),
            weight_bits: style.weight.to_bits(),
            italic: style.italic,
            tracking_bits: style.tracking.to_bits(),
            line_height_bits: style.line_height.to_bits(),
            optical_size_bits,
            style_variations: style.variations,
            style_features: style.features,
            element_features: if spec.element_features.is_empty() {
                Box::default()
            } else {
                Box::from(spec.element_features)
            },
            line_height_mode: spec.line_height_mode,
            scale_bits: scale.to_bits(),
            base,
            byte_order,
            no_wrap_analysis,
            wrap_anywhere: spec.wrap_anywhere,
            text_indent_bits: if spec.text_indent.is_finite() && spec.text_indent != 0.0 {
                spec.text_indent.to_bits()
            } else {
                0
            },
            hanging_indent_bits: spec.hanging_indent.hash_bits(),
            allow_keyboard_route,
            chosen_language,
            explicit_language: spec.language.is_some(),
        }
    }

    #[inline]
    fn heap_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.element_features)
    }
}

/// Owned snapshot of the verified default [`SpanInput`] (including macOS AAT `trak` spacing +
/// `liga`/`clig` features, Windows `synthetic_bold::ADVANCE` + weight/optical overrides, and
/// variations) stored inside an [`IncrementalSlot`].
pub(crate) struct OwnedDefaultSpan {
    pub(crate) families: FamilyStack,
    pub(crate) font_size: f32,
    pub(crate) weight: FontWeight,
    pub(crate) font_style: FontStyle,
    pub(crate) line_height: LineHeight,
    pub(crate) vertical_align: VerticalAlign,
    pub(crate) letter_spacing: f32,
    pub(crate) synth_bold: bool,
    pub(crate) locale: Option<Language>,
    pub(crate) features: Box<[Feature]>,
    pub(crate) variations: Box<[Variation]>,
    pub(crate) overflow_wrap: bool,
    pub(crate) default_style_index: u32,
    pub(crate) ascii_font_hint: Option<crate::engine::shaper::AsciiFontHint>,
}

impl OwnedDefaultSpan {
    pub(crate) fn from_span_input(
        span: &SpanInput<'_>,
        default_style_index: u32,
        ascii_font_hint: Option<crate::engine::shaper::AsciiFontHint>,
    ) -> Self {
        Self {
            families: span.families.clone(),
            font_size: span.font_size,
            weight: span.weight,
            font_style: span.font_style,
            line_height: span.line_height,
            vertical_align: span.vertical_align,
            letter_spacing: span.letter_spacing,
            synth_bold: span.synth_bold,
            locale: span.locale,
            features: if span.features.is_empty() { Box::default() } else { Box::from(span.features) },
            variations: if span.variations.is_empty() { Box::default() } else { Box::from(span.variations) },
            overflow_wrap: span.overflow_wrap,
            default_style_index,
            ascii_font_hint,
        }
    }

    fn as_span_input(&self) -> SpanInput<'_> {
        let mut s = SpanInput::plain(self.families.clone(), self.font_size);
        s.weight = self.weight;
        s.font_style = self.font_style;
        s.line_height = self.line_height;
        s.vertical_align = self.vertical_align;
        s.letter_spacing = self.letter_spacing;
        s.synth_bold = self.synth_bold;
        s.locale = self.locale;
        s.features = &self.features;
        s.variations = &self.variations;
        s.overflow_wrap = self.overflow_wrap;
        s
    }

    fn heap_bytes(&self) -> usize {
        let fam_bytes = match &self.families {
            FamilyStack::Inline { .. } => 0,
            FamilyStack::Heap { items, .. } => items.capacity() * std::mem::size_of::<crate::FamilyId>(),
        };
        fam_bytes + std::mem::size_of_val(&*self.features) + std::mem::size_of_val(&*self.variations)
    }
}

/// Same-commit Stage-1 diff record enabling two-pass Taffy `MinContent (Some(0.0)) -> Definite(w)`
/// layouts to hit Stage-2 incremental line breaking inside `try_rebreak_cached`.
#[derive(Clone, Copy)]
struct SameCommitDiff {
    generation: u32,
    new_shape_key: u64,
    prev_definite_key: u64,
    prev_definite_layout_id: LayoutId,
    prev_top2: Option<[Top2Width; 2]>,
    diff: IncrementalBreakDiff,
}

struct IncrementalSlot {
    config: IncrementalConfigKey,
    default_span: OwnedDefaultSpan,
    verified_default_faces: Vec<VerifiedFace>,
    shape_key: u64,
    last_key: u64,
    layout_id: LayoutId,
    text: Zeroizing<String>,
    text_hash: u64,
    model_id: Option<u64>,
    is_plain_ascii: bool,
    has_bidi: bool,
    has_brackets_or_explicit: bool,
    top2_width: Option<[Top2Width; 2]>,
    same_commit_diff: Option<SameCommitDiff>,
    certified_ascii_table: Option<NonZeroU64>,
}

impl IncrementalSlot {
    fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.text.capacity()
            + self.config.heap_bytes()
            + self.default_span.heap_bytes()
            + self.verified_default_faces.capacity() * std::mem::size_of::<VerifiedFace>()
    }
}

/// 2-slot zero-`Weak`, zero-`Rc` cache backing incremental single-paragraph edits, accounted to
/// `rune.text.caches` (`CACHES_GAUGE`) and retaining `0 B` on `Keep::Secret` / `spec.redacted`.
#[derive(Default)]
pub(crate) struct IncrementalEditCache {
    slots: [Option<IncrementalSlot>; INCR_SLOTS],
    next_evict: usize,
    lease: CacheLease,
}

impl IncrementalEditCache {
    pub(crate) fn clear(&mut self) {
        self.slots = [None, None];
        self.next_evict = 0;
        self.lease.set(0);
    }

    fn sync_gauge(&mut self) {
        let bytes: usize = self.slots.iter().flatten().map(IncrementalSlot::heap_bytes).sum();
        self.lease.set(bytes);
    }

    #[cfg(test)]
    pub(crate) fn gauge_bytes(&self) -> usize { self.lease.bytes() }

    #[cfg(test)]
    pub(crate) fn slot_count(&self) -> usize { self.slots.iter().flatten().count() }

    #[cfg(test)]
    pub(super) fn slot_lens(&self) -> Vec<usize> { self.slots.iter().flatten().map(|s| s.text.len()).collect() }

    #[cfg(test)]
    pub(super) fn text_capacity_bytes(&self) -> usize { self.slots.iter().flatten().map(|s| s.text.capacity()).sum() }
}

fn collect_verified_default_faces(bp: &BrokenParagraph, default_style_idx: u32) -> Vec<VerifiedFace> {
    let mut faces: Vec<VerifiedFace> = Vec::new();
    for (ri, run) in bp.shaped.runs.iter().enumerate() {
        if bp.shaped.run_style_indices.get(ri).copied().unwrap_or(0) != default_style_idx {
            continue;
        }
        let f = &bp.shaped.faces[run.face_id as usize];
        let (blob_id, face_index) = (f.blob.id(), f.index);
        if !faces.iter().any(|vf| vf.blob_id == blob_id && vf.face_index == face_index) {
            let window_safe = face_is_window_safe(f.blob.data(), face_index);
            faces.push(VerifiedFace { blob_id, face_index, window_safe });
        }
    }
    faces
}

fn tight_edit_bounds(
    old_text: &str,
    new_text: &str,
    slot_model_id: Option<u64>,
    slot_text_hash: u64,
    incoming_shape_key: Option<u64>,
) -> (usize, usize, usize, Option<u64>, u64) {
    let (old_b, new_b) = (old_text.as_bytes(), new_text.as_bytes());
    let hint = lookup_edit_hint(new_text);
    let hint_model = hint.map(|h| h.model_id);
    if let Some(h) = hint
        && h.preedit.is_none()
        && slot_model_id == Some(h.model_id)
        && let Some(le) = h.last_edit
        && le.prev_hash == slot_text_hash
        && le.new_hash == h.content_hash()
        && matches!((h.certified_shape_key, incoming_shape_key), (Some(c), Some(sk)) if c == sk)
    {
        let (at, old_end, new_end) = (
            le.at as usize,
            (le.at as usize).saturating_add(le.removed as usize),
            (le.at as usize).saturating_add(le.inserted as usize),
        );
        if at <= old_b.len()
            && old_end <= old_b.len()
            && new_end <= new_b.len()
            && old_b.len() - old_end == new_b.len() - new_end
            && old_text.is_char_boundary(at)
            && old_text.is_char_boundary(old_end)
            && new_text.is_char_boundary(at)
            && new_text.is_char_boundary(new_end)
        {
            let pre_chk = at.saturating_sub(4096);
            let suf_chk = (old_b.len() - old_end).min(4096);
            if old_b[pre_chk..at] == new_b[pre_chk..at]
                && old_b[old_end..old_end + suf_chk] == new_b[new_end..new_end + suf_chk]
            {
                let mut s = at + crate::paragraphs::common_start(&old_b[at..old_end], &new_b[at..new_end]);
                while s > at && (!old_text.is_char_boundary(s) || !new_text.is_char_boundary(s)) { s -= 1; }
                let max_suf = (old_end - s).min(new_end - s);
                let mut suf = crate::paragraphs::common_end(&old_b[s..old_end], &new_b[s..new_end]).min(max_suf);
                while suf > 0 && (!old_text.is_char_boundary(old_end - suf) || !new_text.is_char_boundary(new_end - suf)) { suf -= 1; }
                return (s, old_end - suf, new_end - suf, hint_model, le.new_hash);
            }
        }
    }

    let mut edit_start = crate::paragraphs::common_start(old_b, new_b);
    while edit_start > 0 && (!old_text.is_char_boundary(edit_start) || !new_text.is_char_boundary(edit_start)) {
        edit_start -= 1;
    }
    let max_suf = (old_b.len() - edit_start).min(new_b.len() - edit_start);
    let mut suf = crate::paragraphs::common_end(&old_b[edit_start..], &new_b[edit_start..]).min(max_suf);
    while suf > 0 && (!old_text.is_char_boundary(old_b.len() - suf) || !new_text.is_char_boundary(new_b.len() - suf)) {
        suf -= 1;
    }
    let new_hash = hint.map_or_else(|| fx_hash_bytes(new_b), |h| h.content_hash());
    (edit_start, old_b.len() - suf, new_b.len() - suf, hint_model, new_hash)
}

#[inline]
fn build_incremental_break_params(
    shaped: &crate::engine::ShapedParagraph,
    text: &str,
    spec: &TextInput<'_>,
    scale: f32,
    max_width: Option<f32>,
    align: Alignment,
) -> Option<EngineBreakParams<'static>> {
    let first_indent = crate::layout::indent::indent_px(spec.text_indent, scale);
    let hanging = crate::layout::indent::resolve_hanging(
        shaped, text, &[], CodeBlockLayout::DEFAULT, first_indent,
        spec.hanging_indent, &[], spec.style.size, scale, max_width,
    );
    if !hanging.is_none() && (first_indent != 0.0 || hanging.uniform().is_none()) {
        return None;
    }
    Some(EngineBreakParams {
        max_width,
        alignment: align,
        alignment_options: justify::alignment(false),
        first_indent,
        hanging_indent: hanging.uniform().unwrap_or(0.0),
        wrap_anywhere: spec.wrap_anywhere,
        ..EngineBreakParams::default()
    })
}

#[inline]
fn inserted_may_change_cjk_lang(inserted: &str, current_locale: Option<Language>) -> bool {
    let scan = super::prepare::TextScanFlags::scan(inserted);
    scan.may_have_cjk_lang && crate::fonts::language::of_text_non_ascii(inserted, None) != current_locale
}

struct MatchedEdit {
    edit_start: usize,
    old_edit_end: usize,
    new_edit_end: usize,
    new_model_id: Option<u64>,
    new_text_hash: u64,
    whole_plain_ascii: bool,
    has_bidi_now: bool,
    has_brackets_now: bool,
    old_slot_top2: Option<[Top2Width; 2]>,
    old_layout_id: LayoutId,
    old_was_definite: bool,
}

impl TextSystem {
    /// Records an eligible non-secret cold layout in [`Self::incremental_edit`] without storing
    /// any `Rc` or `Weak` handle.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_incremental_slot(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        keep: Keep,
        stamp_id: bool,
        base: BaseDirection,
        byte_order: bool,
        no_wrap_analysis: bool,
        allow_keyboard_route: bool,
        shape_key: u64,
        key: u64,
        layout: &BrokenParagraph,
        default_span: OwnedDefaultSpan,
        certified_ascii_table: Option<NonZeroU64>,
    ) {
        let text = spec.content;
        if keep == Keep::Secret || spec.redacted || !stamp_id || text.len() < MIN_INCR_TEXT_BYTES || text.len() > MAX_INCR_TEXT_BYTES {
            if text.len() > MAX_INCR_TEXT_BYTES && keep != Keep::Secret && !spec.redacted && self.incremental_edit.slots.iter().any(Option::is_some) {
                self.incremental_edit.release_owned(lookup_edit_hint(text).map(|h| h.model_id), None);
            }
            return;
        }
        let hint = lookup_edit_hint(text);
        if keep != Keep::Owned && hint.is_none() {
            return;
        }
        let Some(layout_id) = crate::layout::id::of(layout) else { return };
        let verified_default_faces = collect_verified_default_faces(layout, default_span.default_style_index);
        if verified_default_faces.is_empty() { return; }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
        if verified_default_faces.iter().any(|vf| crate::fonts::platform_face::is_blob(vf.blob_id)) { return; }

        let config = IncrementalConfigKey::build(
            self.shaped_epoch, self.font_state.family_features_hash, spec, scale, base,
            byte_order, no_wrap_analysis, allow_keyboard_route, spec.language.or(self.font_state.language),
        );
        let model_id = hint.map(|h| h.model_id);
        let text_hash = hint.map_or_else(|| fx_hash_bytes(text.as_bytes()), |h| h.content_hash());
        let (is_plain_ascii, has_bidi, has_brackets_or_explicit) = scan_text_flags(text);
        let top2_width = max_width.filter(|w| w.is_finite() && *w >= 0.0).map(|_| scan_broken_top2(layout));

        let owned_idx = self.incremental_edit.slots.iter().position(|s| {
            s.as_ref().is_some_and(|sl| {
                (model_id.is_some() && sl.model_id == model_id)
                    || (shape_key != 0 && sl.shape_key == shape_key && sl.config == config)
            })
        });
        let Some((target_idx, max_cap)) = self.incremental_edit.prepare_insert(owned_idx, text.len()) else {
            return;
        };
        let mut owned = String::with_capacity((text.len() + TEXT_GROWTH_HEADROOM).min(max_cap));
        owned.push_str(text);
        if owned.capacity() > max_cap {
            if owned_idx == Some(target_idx) { self.incremental_edit.slots[target_idx] = None; }
            self.incremental_edit.sync_gauge();
            return;
        }

        self.incremental_edit.slots[target_idx] = Some(IncrementalSlot {
            config, default_span, verified_default_faces, shape_key, last_key: key, layout_id,
            text: Zeroizing::new(owned), text_hash, model_id, is_plain_ascii, has_bidi,
            has_brackets_or_explicit, top2_width, same_commit_diff: None, certified_ascii_table,
        });
        self.incremental_edit.sync_gauge();
    }

    fn find_matching_incremental_slot(
        &self,
        cfg: &IncrementalConfigKey,
        hint_model: Option<u64>,
        cache: bool,
        prev_hint: Option<&BrokenParagraph>,
    ) -> Option<(usize, Option<u64>)> {
        if hint_model.is_none() && prev_hint.is_none() {
            return None;
        }
        for (idx, slot_opt) in self.incremental_edit.slots.iter().enumerate() {
            let Some(slot) = slot_opt else { continue };
            if slot.config != *cfg { continue; }
            if let Some(prev_bp) = prev_hint {
                if crate::layout::id::of(prev_bp) == Some(slot.layout_id) {
                    return Some((idx, None));
                }
            } else if cache && hint_model.is_some() && slot.model_id == hint_model {
                let is_match = |e: &crate::Entry<Rc<BrokenParagraph>>| {
                    e.shape() == slot.shape_key && crate::layout::id::of(&e.value) == Some(slot.layout_id)
                };
                if self.layouts.get(&slot.last_key).is_some_and(is_match) {
                    return Some((idx, Some(slot.last_key)));
                }
                if let Some(&sk_key) = self.shape_index.get(&slot.shape_key)
                    && self.layouts.get(&sk_key).is_some_and(is_match)
                {
                    return Some((idx, Some(sk_key)));
                }
            }
        }
        None
    }

    /// Attempts the two-stage incremental edit fast path (`Stage-1` windowed shaping + `Stage-2`
    /// prefix/suffix-converging line break + inline `PackedMask` splice) before cold shaping.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_layout_incremental(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        keep: Keep,
        no_wrap_analysis: bool,
        stamp_id: bool,
        allow_keyboard_route: bool,
        byte_order: bool,
        base: BaseDirection,
        has_indented_blocks: bool,
        fit: bool,
        pretty: bool,
        cache: bool,
        no_inline_extras: bool,
        plain_single: bool,
        shape_key: u64,
        key: u64,
        g: u32,
        prev_hint: Option<&BrokenParagraph>,
    ) -> Option<Rc<BrokenParagraph>> {
        let text = spec.content;
        if text.len() > MAX_INCR_TEXT_BYTES && keep != Keep::Secret && !spec.redacted && self.incremental_edit.slots.iter().any(Option::is_some) {
            self.incremental_edit.release_owned(lookup_edit_hint(text).map(|h| h.model_id), prev_hint.and_then(crate::layout::id::of));
            return None;
        }
        if keep == Keep::Secret || spec.redacted || !stamp_id
            || text.len() < MIN_INCR_TEXT_BYTES || text.len() > MAX_INCR_TEXT_BYTES
            || self.incremental_edit.slots.iter().all(Option::is_none)
            || !spec.spans.is_empty()
            || !spec.span_styles.is_empty() || !no_inline_extras || !spec.inline_boxes.is_empty()
            || fit || has_indented_blocks || pretty || !spec.line_layouts.is_empty()
            || spec.code_block != CodeBlockLayout::DEFAULT || spec.style.size <= 0.0
            || !self.font_state.script_fallbacks.is_empty()
            || (matches!(spec.style.family, Family::Mono | Family::SystemMono) && !text.is_ascii())
        {
            return None;
        }
        let hint_model = lookup_edit_hint(text).map(|h| h.model_id);
        if hint_model.is_none() && prev_hint.is_none() {
            return None;
        }
        let base_lang = spec.language.or(self.font_state.language);
        let cfg = IncrementalConfigKey::build(
            self.shaped_epoch, self.font_state.family_features_hash, spec, scale, base,
            byte_order, no_wrap_analysis, allow_keyboard_route, base_lang,
        );
        let (slot_idx, old_cache_key) =
            self.find_matching_incremental_slot(&cfg, hint_model, cache, prev_hint)?;

        let matched = {
            let slot = self.incremental_edit.slots[slot_idx].as_ref()?;
            let (edit_start, old_edit_end, new_edit_end, new_model_id, new_text_hash) =
                tight_edit_bounds(slot.text.as_str(), text, slot.model_id, slot.text_hash, spec.shape_key);
            if edit_start == old_edit_end && edit_start == new_edit_end { return None; }
            let removed = &slot.text.as_str()[edit_start..old_edit_end];
            if !removed.is_ascii()
                && base_lang.is_none()
                && slot.default_span.locale.is_some()
                && super::prepare::TextScanFlags::scan(removed).may_have_cjk_lang
            {
                return None;
            }
            let inserted = &text[edit_start..new_edit_end];
            if !inserted.is_ascii() {
                if slot.is_plain_ascii
                    || (base_lang.is_none() && inserted_may_change_cjk_lang(inserted, slot.default_span.locale))
                {
                    return None;
                }
                let mut routes = Vec::new();
                fallback::routes_into(inserted, &mut routes);
                if !routes.is_empty() { return None; }
            }
            let (ins_ascii, ins_bidi, ins_brack) = scan_text_flags(inserted);
            let whole_plain_ascii = slot.is_plain_ascii && ins_ascii;
            let has_bidi_now = slot.has_bidi || ins_bidi;
            let has_brackets_now = slot.has_brackets_or_explicit || ins_brack;
            if has_bidi_now && has_brackets_now { return None; }
            let old_bp_ref: &BrokenParagraph = match prev_hint {
                Some(bp) => bp,
                None => &self.layouts.get(&old_cache_key?)?.value,
            };
            MatchedEdit {
                edit_start, old_edit_end, new_edit_end, new_model_id, new_text_hash,
                whole_plain_ascii, has_bidi_now, has_brackets_now,
                old_slot_top2: slot.top2_width, old_layout_id: slot.layout_id,
                old_was_definite: old_cache_key.is_some() && old_bp_ref.max_width.is_some_and(|w| w > 0.0),
            }
        };

        let s1 = {
            let slot = self.incremental_edit.slots[slot_idx].as_ref()?;
            let old_bp: &BrokenParagraph = match prev_hint {
                Some(bp) => bp,
                None => &self.layouts.get(&old_cache_key?)?.value,
            };
            let span_input = slot.default_span.as_span_input();
            let params = IncrementalShapeParams {
                old_shaped: &old_bp.shaped,
                old_text: slot.text.as_str(),
                new_text: text,
                edit_start: matched.edit_start,
                old_edit_end: matched.old_edit_end,
                new_edit_end: matched.new_edit_end,
                default_span: &span_input,
                default_style_idx: slot.default_span.default_style_index,
                base_direction: base,
                mode: AnalysisMode { byte_order_ltr: byte_order, no_wrap: no_wrap_analysis },
                line_break: LINE_BREAK_CONFIG,
                whole_text_is_plain_ascii: matched.whole_plain_ascii,
                has_bidi: matched.has_bidi_now,
                has_brackets_or_explicit: matched.has_brackets_now,
                verified_faces: Some(&slot.verified_default_faces),
                old_certified_ascii_table: slot.certified_ascii_table,
            };
            self.engine_scratch.shaper.ascii_font_hint = slot.default_span.ascii_font_hint;
            let res = self.engine_scratch.try_shape_incremental(&self.font_state.fonts, &params);
            self.engine_scratch.shaper.ascii_font_hint = None;
            res?
        };
        if keep != Keep::Secret
            && text.len() > crate::layout::shaper_gauge::OVERSIZED_SCRATCH_TEXT_BYTES
            && self.engine_scratch.is_oversized()
        {
            self.engine_scratch.note_oversized_shape();
        }

        let diff = IncrementalBreakDiff {
            diff_start_byte: s1.diff_start_byte,
            diff_end_old_byte: s1.diff_end_old_byte,
            diff_end_new_byte: s1.diff_end_new_byte,
            byte_delta: s1.byte_delta,
            cluster_delta: s1.cluster_delta,
            run_delta: s1.run_delta,
        };

        let (mut layout_rc, recycled_cap, _) = self.layouts.take_recycled(text.len(), keep == Keep::Owned);
        let target = Rc::get_mut(&mut layout_rc).expect("exclusive BrokenParagraph");
        let inc_break_out = if let Some(bp) =
            build_incremental_break_params(&s1.shaped, text, spec, scale, max_width, align)
        {
            let old_bp_opt: Option<&BrokenParagraph> = match prev_hint {
                Some(b) => Some(b),
                None => old_cache_key.and_then(|k| self.layouts.get(&k).map(|e| &*e.value)),
            };
            old_bp_opt.and_then(|old_bp| {
                rebreak_incremental_from(
                    old_bp,
                    target,
                    &s1.shaped,
                    diff,
                    &bp,
                    matched.old_slot_top2,
                    &mut self.engine_scratch.breaker_scratch,
                )
            })
        } else {
            None
        };

        let new_top2 = if let Some(out) = inc_break_out {
            Some(out.top2)
        } else {
            line_break::break_new(
                &mut self.engine_scratch, target, Arc::clone(&s1.shaped), text, spec.blocks,
                spec.code_block, spec.text_indent, spec.hanging_indent, spec.line_layouts, false,
                spec.style.size, scale, max_width, spec.wrap_anywhere, false, &[], None, align,
            );
            max_width.filter(|w| w.is_finite() && *w >= 0.0).map(|_| scan_broken_top2(target))
        };

        let window_has_notdef = s1.window_has_notdef;
        let certified_ascii_table = s1.certified_ascii_table;
        // Drop `s1.shaped` before caching so `Arc::strong_count` is 1 and `layout_cost` counts Stage-1 bytes.
        drop(s1);
        if !self.font_state.has_unresolved_fallback && window_has_notdef {
            self.font_state.has_unresolved_fallback = true;
        }
        let finished = self.finish_cold_layout(
            layout_rc, recycled_cap, text, max_width, keep, stamp_id, plain_single,
            cache, shape_key, key, g,
        );
        let new_layout_id = crate::layout::id::of(&finished).unwrap_or(0);

        let mut drop_slot = false;
        if let Some(max_cap) = self.incremental_edit.prepare_update(slot_idx, text.len())
            && let Some(slot) = self.incremental_edit.slots[slot_idx].as_mut()
        {
            let inserted = &text[matched.edit_start..matched.new_edit_end];
            if budget::update_slot_text(&mut slot.text, matched.edit_start, matched.old_edit_end, inserted, text.len(), max_cap) {
                slot.text_hash = matched.new_text_hash;
                slot.model_id = matched.new_model_id;
                slot.is_plain_ascii = matched.whole_plain_ascii;
                slot.has_bidi = matched.has_bidi_now;
                slot.has_brackets_or_explicit = matched.has_brackets_now;
                slot.shape_key = shape_key;
                slot.last_key = key;
                slot.layout_id = new_layout_id;
                slot.certified_ascii_table = certified_ascii_table;
                if cache && max_width == Some(0.0) && matched.old_was_definite
                    && let Some(prev_def_key) = old_cache_key
                {
                    slot.same_commit_diff = Some(SameCommitDiff {
                        generation: g, new_shape_key: shape_key, prev_definite_key: prev_def_key,
                        prev_definite_layout_id: matched.old_layout_id, prev_top2: matched.old_slot_top2, diff,
                    });
                    slot.top2_width = None;
                } else {
                    slot.same_commit_diff = None;
                    slot.top2_width = new_top2;
                }
            } else {
                drop_slot = true;
            }
        }
        if drop_slot { self.incremental_edit.slots[slot_idx] = None; }
        self.incremental_edit.sync_gauge();
        #[cfg(test)]
        INCR_SHAPE_HITS.with(|c| c.set(c.get() + 1));
        Some(finished)
    }

    /// Attempts Stage-2 incremental line breaking inside `try_rebreak_cached` for two-pass Taffy
    /// `MinContent (Some(0.0)) -> Definite(w)` layouts using the same commit's `same_commit_diff`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_rebreak_incremental_same_commit(
        &mut self,
        g: u32,
        shape_key: u64,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        shaped: &Arc<crate::engine::ShapedParagraph>,
        target: &mut BrokenParagraph,
    ) -> Option<(usize, [Top2Width; 2])> {
        let (slot_idx, scd) = self.incremental_edit.slots.iter().enumerate().find_map(|(i, s)| {
            let scd = s.as_ref()?.same_commit_diff?;
            (scd.generation == g && scd.new_shape_key == shape_key).then_some((i, scd))
        })?;
        let break_params = build_incremental_break_params(shaped, spec.content, spec, scale, max_width, align)?;
        let old_entry = self.layouts.get(&scd.prev_definite_key)?;
        if crate::layout::id::of(&old_entry.value) != Some(scd.prev_definite_layout_id) {
            return None;
        }
        let out = rebreak_incremental_from(
            &old_entry.value, target, shaped, scd.diff, &break_params, scd.prev_top2,
            &mut self.engine_scratch.breaker_scratch,
        )?;
        #[cfg(test)]
        INCR_SAME_COMMIT_REBREAK_HITS.with(|c| c.set(c.get() + 1));
        Some((slot_idx, out.top2))
    }

    /// Updates slot metadata after a successful two-pass `MinContent -> Definite(w)` incremental
    /// rebreak inside `try_rebreak_cached` once the fresh `LayoutId` has been stamped.
    pub(super) fn finish_same_commit_rebreak(
        &mut self,
        slot_idx: usize,
        definite_key: u64,
        layout_id: LayoutId,
        top2: [Top2Width; 2],
    ) {
        if let Some(slot) = self.incremental_edit.slots[slot_idx].as_mut() {
            slot.last_key = definite_key;
            slot.layout_id = layout_id;
            slot.top2_width = Some(top2);
            slot.same_commit_diff = None;
        }
    }

    /// Rebinds an evicted `Source::Moved` slot `(old_key, old_id)` to `(new_key, new_id)` when
    /// `eligible`, clearing stale `top2_width` and any `same_commit_diff` referencing it.
    pub(super) fn rebind_moved_rebreak(&mut self, old_key: u64, old_id: LayoutId, new_key: u64, new_id: LayoutId, eligible: bool) {
        for slot in self.incremental_edit.slots.iter_mut().flatten() {
            let hit = slot.layout_id == old_id || slot.last_key == old_key;
            if hit || slot.same_commit_diff.is_some_and(|s| s.prev_definite_key == old_key || s.prev_definite_layout_id == old_id) { slot.same_commit_diff = None; }
            if eligible && old_id != 0 && new_id != 0 && slot.layout_id == old_id { slot.last_key = new_key; slot.layout_id = new_id; slot.top2_width = None; }
        }
    }

    /// Rebinds any [`IncrementalEditCache`] slot referencing `old` to `new` after a fractional-`y`
    /// re-break restamps a paragraph's [`LayoutId`].
    pub(crate) fn rebind_incremental_layout_id(&mut self, old: LayoutId, new: LayoutId) {
        if old == 0 || new == 0 || old == new { return; }
        for slot in self.incremental_edit.slots.iter_mut().flatten() {
            if slot.layout_id == old { slot.layout_id = new; }
            if let Some(scd) = slot.same_commit_diff.as_mut() && scd.prev_definite_layout_id == old {
                scd.prev_definite_layout_id = new;
            }
        }
    }
}

#[cfg(test)]
#[path = "incremental_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "incremental_budget_tests.rs"]
mod budget_tests;