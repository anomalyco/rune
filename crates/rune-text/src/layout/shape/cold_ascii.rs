//! Plain-ASCII (and UI-punctuation) direct shaping fast path for `TextSystem::layout_with_scratch`.

use super::super::*;
use crate::layout::shape_styles::{
    FamilyStack, PlainAsciiPlan, PlainAsciiPlanCache, PlainAsciiPlanEntry,
    PlainAsciiPlanKey, PlainAsciiReadyPlan, family_slice_bytes,
};

#[cfg(test)]
thread_local! {
    static PLAIN_ASCII_FAST_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_plain_ascii_fast_hits() -> usize {
    PLAIN_ASCII_FAST_HITS.with(|c| c.replace(0))
}

const ASCII_CMAP_CACHE_SLOTS: usize = 16;
const MAX_PLAIN_ASCII_PLANS: usize = 32;
const MAX_CACHED_PLAN_FEATURES: usize = 16;
const MAX_PLAN_CACHE_BYTES: usize = 32 << 10;

#[inline]
fn hash_element_features(features: &[([u8; 4], u16)]) -> u64 {
    if features.is_empty() {
        return 0;
    }
    use std::hash::{Hash, Hasher};
    let mut h = rune_core::fx::FxHasher::default();
    features.hash(&mut h);
    h.finish().max(1)
}

impl PlainAsciiPlanKey {
    #[inline]
    fn eq_fast(&self, other: &Self) -> bool {
        self.family == other.family
            && self.weight_bits == other.weight_bits
            && self.italic == other.italic
            && self.elem_features_hash == other.elem_features_hash
            && self.shaped_epoch == other.shaped_epoch
            && self.shared_epoch == other.shared_epoch
            && self.collection_families == other.collection_families
            && self.font_files_len == other.font_files_len
            && self.family_features_hash == other.family_features_hash
            && self.style_features.len() == other.style_features.len()
            && (std::ptr::eq(self.style_features.as_ptr(), other.style_features.as_ptr())
                || self.style_features == other.style_features)
    }
}

impl PlainAsciiReadyPlan {
    fn heap_bytes(&self) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let features_bytes = self
            .resolved_features
            .len()
            .saturating_mul(std::mem::size_of::<crate::engine::Feature>());
        rc_hdr
            .saturating_add(std::mem::size_of::<Self>())
            .saturating_add(features_bytes)
    }
}

impl PlainAsciiPlanCache {
    /// Rust-heap bytes uniquely owned by cached plans, including any `Rc<[FontFamilyName<'static>]>`
    /// stacks not already accounted by `FamilyStackCache` (alias-resolved `FamilyStack::Owned`
    /// stacks or named stacks evicted from `FamilyStackCache::named`), deduplicated by allocation
    /// address without heap allocation.
    pub(crate) fn heap_bytes_with(&self, already_counted_stack: impl Fn(usize) -> bool) -> usize {
        let table = crate::layout::cache::hashbrown_map_bytes(
            self.map.capacity(),
            std::mem::size_of::<(PlainAsciiPlanKey, PlainAsciiPlanEntry)>(),
        );
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let mut seen_stacks = [0usize; MAX_PLAIN_ASCII_PLANS];
        let mut seen_len = 0usize;
        let mut entries = 0usize;
        for entry in self.map.values() {
            let ef = entry.elem_features.as_deref().map_or(0, |slice| {
                rc_hdr.saturating_add(std::mem::size_of_val(slice))
            });
            let plan = match &entry.plan {
                PlainAsciiPlan::Ineligible => 0,
                PlainAsciiPlan::Ready(ready) => {
                    let stack_ptr = Rc::as_ptr(&ready.sans).cast::<()>().addr();
                    let extra_stack = if !already_counted_stack(stack_ptr)
                        && !seen_stacks[..seen_len].contains(&stack_ptr)
                    {
                        if seen_len < seen_stacks.len() {
                            seen_stacks[seen_len] = stack_ptr;
                            seen_len += 1;
                        }
                        family_slice_bytes(Some(ready.sans.as_ref()))
                    } else {
                        0
                    };
                    ready.heap_bytes().saturating_add(extra_stack)
                }
            };
            entries = entries.saturating_add(ef).saturating_add(plan);
        }
        table.saturating_add(entries)
    }

    pub(crate) fn clear(&mut self) {
        self.last = None;
        self.map = rune_core::HashMap::default();
    }

    #[inline]
    fn get(
        &mut self,
        key: &PlainAsciiPlanKey,
        element_features: &[([u8; 4], u16)],
    ) -> Option<PlainAsciiPlan> {
        if let Some((last_key, last_entry)) = &self.last
            && last_key.eq_fast(key)
            && last_entry.elem_features.as_deref().unwrap_or(&[]) == element_features
        {
            #[cfg(test)]
            {
                self.hits += 1;
            }
            return Some(last_entry.plan.clone());
        }
        let entry = self.map.get(key)?;
        if entry.elem_features.as_deref().unwrap_or(&[]) != element_features {
            return None;
        }
        let entry = entry.clone();
        let plan = entry.plan.clone();
        self.last = Some((*key, entry));
        #[cfg(test)]
        {
            self.hits += 1;
        }
        Some(plan)
    }

    fn insert(
        &mut self,
        key: PlainAsciiPlanKey,
        element_features: &[([u8; 4], u16)],
        plan: PlainAsciiPlan,
        current_bytes: usize,
        entry_bytes: usize,
    ) {
        if entry_bytes > MAX_PLAN_CACHE_BYTES {
            return;
        }
        if (self.map.len() >= MAX_PLAIN_ASCII_PLANS && !self.map.contains_key(&key))
            || current_bytes.saturating_add(entry_bytes) > MAX_PLAN_CACHE_BYTES
        {
            self.map.clear();
            self.last = None;
        }
        let elem_features = (!element_features.is_empty()).then(|| Rc::from(element_features));
        let entry = PlainAsciiPlanEntry {
            elem_features,
            plan,
        };
        self.last = Some((key, entry.clone()));
        self.map.insert(key, entry);
        #[cfg(test)]
        {
            self.builds += 1;
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }
}

#[derive(Copy, Clone)]
struct AsciiCmapEntry {
    blob_id: u64,
    face_index: u32,
    punct_mask: u16,
    mask: u128,
}

rune_core::tls::thread_local! {
    static ASCII_CMAP_CACHE: std::cell::RefCell<([AsciiCmapEntry; ASCII_CMAP_CACHE_SLOTS], usize)> =
        const {
            std::cell::RefCell::new((
                [AsciiCmapEntry {
                    blob_id: 0,
                    face_index: 0,
                    punct_mask: 0,
                    mask: 0,
                }; ASCII_CMAP_CACHE_SLOTS],
                0,
            ))
        };
}

/// Bitmask with every printable ASCII byte (`0x20..=0x7E`, 95 bits) set.
const PRINTABLE_ASCII_MASK: u128 = ((1_u128 << 95) - 1) << 0x20;

/// Whether `(blob_id, face_index)`'s `charmap` maps every printable ASCII byte (`0x20..=0x7E`)
/// to a non-zero glyph ID, using the thread-local `ASCII_CMAP_CACHE`.
pub(crate) fn printable_ascii_fully_covered_rune(
    blob_id: u64,
    face_index: u32,
    charmap: &crate::fonts::collection::Charmap<'_>,
) -> bool {
    cached_ascii_cmap_masks_with(blob_id, face_index, |cp| charmap.map(cp)).0 & PRINTABLE_ASCII_MASK
        == PRINTABLE_ASCII_MASK
}

fn cached_ascii_cmap_masks_with(
    blob_id: u64,
    face_index: u32,
    mut map_cp: impl FnMut(u32) -> Option<u32>,
) -> (u128, u16) {
    if let Some(hit) = ASCII_CMAP_CACHE.with(|cache| {
        let (entries, len) = &*cache.borrow();
        entries[..*len]
            .iter()
            .find(|e| e.blob_id == blob_id && e.face_index == face_index)
            .map(|e| (e.mask, e.punct_mask))
    }) {
        return hit;
    }
    let mut mask = 0_u128;
    for b in 0x20_u8..=0x7E_u8 {
        if map_cp(u32::from(b)).is_some_and(|g| g != 0) {
            mask |= 1_u128 << b;
        }
    }
    let mut punct_mask = 0_u16;
    for (slot, &ch) in crate::engine::ascii_table::PUNCT_CHARS.iter().enumerate() {
        if map_cp(u32::from(ch)).is_some_and(|g| g != 0) {
            punct_mask |= 1_u16 << slot;
        }
    }
    ASCII_CMAP_CACHE.with(|cache| {
        let (entries, len) = &mut *cache.borrow_mut();
        let slot = if *len < ASCII_CMAP_CACHE_SLOTS {
            let idx = *len;
            *len += 1;
            idx
        } else {
            entries.rotate_left(1);
            ASCII_CMAP_CACHE_SLOTS - 1
        };
        entries[slot] = AsciiCmapEntry {
            blob_id,
            face_index,
            punct_mask,
            mask,
        };
    });
    (mask, punct_mask)
}

/// Returns `true` when `family` came from a loaded system font file and has no variable `wght`
/// axis, so Windows DirectWrite nearest-weight / synthetic-bold rules require the full path.
/// `sys_ids` must be sorted in ascending `FamilyId` order.
#[inline]
pub(super) fn is_non_variable_system_family(
    fonts: &Collection,
    sys_ids: &[FamilyId],
    family: FamilyId,
) -> bool {
    sys_ids.binary_search(&family).is_ok()
        && fonts
            .family(family)
            .is_none_or(|fam| !fam.fonts().iter().any(|f| f.has_weight_axis()))
}

impl TextSystem {
    /// Resolves the first candidate face in `stack` matching `(weight, italic)` whose `cmap` covers
    /// every printable ASCII byte (`0x20..=0x7E`), returning its hint and owning `FamilyId`.
    ///
    /// Queries only the explicit family stack (without script fallbacks) so any face covering all
    /// ASCII bytes in the paragraph matches per-cluster font selection identically.
    fn resolve_plain_ascii_font_hint(
        &self,
        stack: &[FamilyId],
        weight: f32,
        italic: bool,
    ) -> Option<(crate::engine::shaper::AsciiFontHint, FamilyId, u16)> {
        use crate::fonts::locale::{
            Attributes as RuneAttrs, FontStyle as RuneFontStyle, FontWeight as RuneFontWeight,
            FontWidth as RuneFontWidth,
        };
        let attrs = RuneAttrs::new(
            RuneFontWidth::NORMAL,
            if italic { RuneFontStyle::Italic } else { RuneFontStyle::Normal },
            RuneFontWeight::new(weight),
        );
        let matched = self.font_state.fonts.first_matching_face(stack, attrs)?;
        if matched.face.has_unicode_ranges() {
            return None;
        }
        let cm = matched.face.charmap_index().charmap(matched.face.blob().data())?;
        let (mask, punct_mask) =
            cached_ascii_cmap_masks_with(matched.face.blob().id(), matched.face.index(), |cp| cm.map(cp));
        if mask & PRINTABLE_ASCII_MASK != PRINTABLE_ASCII_MASK {
            return None;
        }
        Some((
            crate::engine::shaper::AsciiFontHint {
                blob_id: matched.face.blob().id(),
                index: matched.face.index(),
            },
            matched.family,
            punct_mask,
        ))
    }

    fn cache_ineligible_plain_ascii_plan(
        &mut self,
        key: PlainAsciiPlanKey,
        element_features: &[([u8; 4], u16)],
    ) {
        let current_bytes = self.family_stacks.plain_ascii_plan_bytes();
        let ef_bytes = if element_features.is_empty() {
            0
        } else {
            (2 * std::mem::size_of::<usize>())
                .saturating_add(std::mem::size_of_val(element_features))
        };
        self.family_stacks.plain_ascii_plan.insert(
            key,
            element_features,
            PlainAsciiPlan::Ineligible,
            current_bytes,
            ef_bytes,
        );
        self.family_stacks.sync_gauge();
    }

    fn resolve_plain_ascii_plan(
        &mut self,
        style: TextStyle,
        element_features: &[([u8; 4], u16)],
        mono_style: bool,
    ) -> Option<Rc<PlainAsciiReadyPlan>> {
        self.sync_family_stacks();
        let cacheable_elem_features = element_features.len() <= MAX_CACHED_PLAN_FEATURES;
        let key = PlainAsciiPlanKey {
            shaped_epoch: self.shaped_epoch,
            shared_epoch: self.family_stacks.shared_epoch,
            collection_families: self.family_stacks.collection_families,
            font_files_len: self.font_state.font_files.len(),
            family_features_hash: self.font_state.family_features_hash,
            family: style.family,
            weight_bits: style.weight.to_bits(),
            italic: style.italic,
            style_features: style.features,
            elem_features_hash: hash_element_features(element_features),
        };
        if cacheable_elem_features
            && let Some(cached) = self
                .family_stacks
                .plain_ascii_plan
                .get(&key, element_features)
        {
            return match cached {
                PlainAsciiPlan::Ineligible => None,
                PlainAsciiPlan::Ready(plan) => Some(plan),
            };
        }
        if self
            .primary_trak(style.family, style.weight, style.italic)
            .is_some()
        {
            if cacheable_elem_features {
                self.cache_ineligible_plain_ascii_plan(key, element_features);
            }
            return None;
        }
        let (sans_stack, _) = self.resolve_base_family_stacks(style.family, false);
        let (sans, primary_len): (Rc<[FontFamilyName<'static>]>, usize) = match sans_stack {
            FamilyStack::Shared(rc, n) => (rc, n),
            FamilyStack::Owned(v, n) => (Rc::from(v), n),
        };
        let resolved_families =
            super::compose::resolve_family_stack_split(&self.font_state.fonts, &self.font_state.family_aliases, &sans, primary_len);
        let hint_and_family =
            self.resolve_plain_ascii_font_hint(resolved_families.as_slice(), style.weight, style.italic);
        if cfg!(target_os = "windows") && !self.font_state.font_files.is_empty() {
            let ineligible = match hint_and_family {
                None => true,
                Some((_, family, _)) => {
                    let (fonts, sys_ids) = self.font_state.fonts_and_loaded_family_ids();
                    is_non_variable_system_family(fonts, sys_ids, family)
                }
            };
            if ineligible {
                if cacheable_elem_features {
                    self.cache_ineligible_plain_ascii_plan(key, element_features);
                }
                return None;
            }
        }
        let (hint, punct_mask) = match hint_and_family {
            Some((h, _, pm)) => (Some(h), pm),
            None => (None, 0),
        };
        let resolved_features = self.feature_cache.resolve(style.features, element_features);
        let features_slice = resolved_features.features();
        let raw_feature_len = features_slice.len();
        let explicit_trak = resolved_features.explicit_trak();
        let stripped = resolved_features.stripped();
        let ligated_slice = resolved_features.ligated();
        let unligated_vec: Vec<crate::engine::Feature> = if mono_style && !features_slice.is_empty() {
            crate::layout::span::with_ligatures_off(features_slice)
        } else {
            Vec::new()
        };
        let unligated_slice: &[crate::engine::Feature] = if unligated_vec.is_empty() {
            &crate::layout::span::LIGATURES_OFF[..]
        } else {
            &unligated_vec
        };
        let predicted_family_feats =
            self.primary_family_features(style.family, style.weight, style.italic);
        let default_feats = super::compose::resolve_default_features(
            mono_style,
            false,
            stripped || !style.features.is_empty(),
            features_slice,
            explicit_trak,
            ligated_slice,
            unligated_slice,
            predicted_family_feats.as_deref(),
        );
        let resolved_features: Box<[crate::engine::Feature]> = default_feats.into_boxed_slice();
        let base_axes = self.primary_axes(style.family, style.weight, style.italic);
        let ready = Rc::new(PlainAsciiReadyPlan {
            hint,
            punct_mask,
            sans,
            resolved_families,
            resolved_features,
            predicted_family_feats,
            base_axes,
        });
        if cacheable_elem_features && raw_feature_len <= MAX_CACHED_PLAN_FEATURES {
            let current_bytes = self.family_stacks.plain_ascii_plan_bytes();
            let stack_ptr = Rc::as_ptr(&ready.sans).cast::<()>().addr();
            let extra_stack = if self.family_stacks.has_counted_stack(stack_ptr) {
                0
            } else {
                family_slice_bytes(Some(ready.sans.as_ref()))
            };
            let ef_bytes = if element_features.is_empty() {
                0
            } else {
                (2 * std::mem::size_of::<usize>())
                    .saturating_add(std::mem::size_of_val(element_features))
            };
            let entry_bytes = ready
                .heap_bytes()
                .saturating_add(extra_stack)
                .saturating_add(ef_bytes);
            self.family_stacks.plain_ascii_plan.insert(
                key,
                element_features,
                PlainAsciiPlan::Ready(Rc::clone(&ready)),
                current_bytes,
                entry_bytes,
            );
            self.family_stacks.sync_gauge();
        }
        Some(ready)
    }

    /// Direct shaping fast path for plain ASCII (and admitted UI punctuation) text with no spans,
    /// span styles, inline extras, tabs, script fallbacks, `trak`, or non-variable Windows
    /// system-font weight/bold overrides. Admits multi-line (`\r`, `\n`) text when `!pretty`,
    /// keeping `apply_plain_pretty`, incremental-edit slot recording, and `single_line_advance`
    /// gated on `!has_newline`. Falls back to the full path if `plain_ascii_single_face_clean` or
    /// the Windows face guard detects a fallback face requiring post-shaping adjustments.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_layout_plain_ascii(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        pretty: bool,
        has_newline: bool,
        keep: Keep,
        no_wrap_analysis: bool,
        stamp_id: bool,
        allow_keyboard_route: bool,
        byte_order: bool,
        base: BaseDirection,
        cache: bool,
        shape_key: u64,
        key: u64,
        g: u32,
        ui_punct_mask: u16,
    ) -> Option<Rc<BrokenParagraph>> {
        let (text, style) = (spec.content, spec.style);
        let mono_style = matches!(style.family, Family::Mono | Family::SystemMono);
        if self.needs_system_mono(style.family, false) {
            self.system_mono();
        }
        if let Family::Named(list) = style.family {
            self.load_installed(list);
        }
        let plan = self.resolve_plain_ascii_plan(style, spec.element_features, mono_style)?;
        if ui_punct_mask != 0
            && (plan.hint.is_none() || (plan.punct_mask & ui_punct_mask) != ui_punct_mask)
        {
            return None;
        }
        let sans = plan.sans.as_ref();
        if keep != Keep::Secret && text.len() > crate::layout::shaper_gauge::OVERSIZED_SCRATCH_TEXT_BYTES {
            self.engine_scratch.note_oversized_shape();
        }
        let is_secret = keep == Keep::Secret || spec.redacted;
        let (mut layout_rc, recycled_cap, from_ephemeral) = if is_secret {
            (Rc::new(BrokenParagraph::default()), 0, false)
        } else {
            self.layouts.take_recycled(text.len(), keep == Keep::Owned)
        };
        let recycled_shaped = (!is_secret)
            .then(|| self.layouts.take_recycled_shaped(text.len()))
            .flatten();
        let layout = Rc::get_mut(&mut layout_rc).expect("exclusive BrokenParagraph");
        layout.redacted.set(is_secret);
        let default_vars = super::compose::resolve_engine_variations(style, style.size, &plan.base_axes);
        let mut default_span = crate::engine::SpanInput::plain(plan.resolved_families.clone(), style.size * scale);
        default_span.weight = crate::fonts::locale::FontWeight::new(style.weight);
        default_span.font_style = if style.italic {
            crate::fonts::locale::FontStyle::Italic
        } else {
            crate::fonts::locale::FontStyle::Normal
        };
        default_span.line_height = match spec.line_height_mode {
            LineHeightMode::Relative | LineHeightMode::Absolute | LineHeightMode::TopAligned => {
                crate::engine::LineHeight::Absolute(style.line_px() * scale)
            }
            LineHeightMode::FontMetrics => crate::engine::LineHeight::MetricsRelative(1.0),
        };
        default_span.vertical_align = if spec.line_height_mode == LineHeightMode::TopAligned {
            crate::engine::VerticalAlign::TOP
        } else {
            crate::engine::VerticalAlign::BASELINE
        };
        default_span.letter_spacing = style.tracking * scale;
        default_span.locale = spec.language.or(self.font_state.language);
        default_span.features = &plan.resolved_features;
        default_span.variations = default_vars.as_slice();
        default_span.overflow_wrap = spec.wrap_anywhere;

        self.engine_scratch.shaper.ascii_font_hint = plan.hint;
        self.engine_scratch.shaper.clear_last_certified_ascii_table();
        let no_families: &[(std::ops::Range<usize>, FamilyStack)] = &[];
        let shaped = crate::fonts::web_fallback::with_platform_family_scope(
            text, sans, &[], mono_style, &[], no_families,
            || {
                let mode = AnalysisMode {
                    byte_order_ltr: byte_order,
                    no_wrap: no_wrap_analysis,
                };
                let hint = crate::engine::analyze::AnalysisScanHint {
                    is_plain_ascii: ui_punct_mask == 0,
                    is_plain_ascii_or_ext_punct: true,
                    has_newline,
                    ext_punct_mask: ui_punct_mask,
                    compact: !no_wrap_analysis && (byte_order || base != BaseDirection::Rtl),
                };
                let platform_scale = self.platform_scale_for(scale);
                let es = &mut *self.engine_scratch;
                es.analyzer.analyze_with_hint(
                    text,
                    base,
                    mode,
                    LINE_BREAK_CONFIG,
                    &[],
                    Some(hint),
                    &mut es.analysis,
                );
                crate::fonts::web_fallback::with_platform_scale(platform_scale, || {
                    es.shape_analyzed_paragraph_with_recycled(
                        text,
                        &default_span,
                        &[],
                        &[],
                        true,
                        &self.font_state.fonts,
                        recycled_shaped,
                    )
                })
            },
        );
        self.engine_scratch.shaper.ascii_font_hint = None;
        let certified_ascii = self.engine_scratch.shaper.take_last_certified_ascii_table();
        let params = EngineBreakParams {
            max_width,
            alignment: align,
            alignment_options: justify::alignment(false),
            wrap_anywhere: spec.wrap_anywhere,
            ..EngineBreakParams::default()
        };
        self.engine_scratch.rebreak_into(layout, shaped, &params);
        let clean = self.plain_ascii_single_face_clean(
            &layout_rc,
            plan.predicted_family_feats.as_deref(),
            false,
        );
        let win_face_ok = !clean
            || !cfg!(target_os = "windows")
            || self.font_state.font_files.is_empty()
            || plan.hint.is_some_and(|h| {
                layout_rc.shaped.runs.first().is_some_and(|r| {
                    let f = &layout_rc.shaped.faces[r.face_id as usize];
                    f.blob.id() == h.blob_id && f.index == h.index
                })
            });
        if !clean || !win_face_ok {
            if from_ephemeral {
                self.layouts.put_ephemeral(layout_rc);
            }
            return None;
        }
        if pretty
            && !has_newline
            && layout_rc.len() >= 2
            && let Some(width) = max_width
        {
            let layout = Rc::get_mut(&mut layout_rc).expect("exclusive BrokenParagraph");
            line_break::apply_plain_pretty(
                &mut self.engine_scratch,
                layout,
                text,
                style.size,
                scale,
                width,
                spec.wrap_anywhere,
                align,
            );
        }
        #[cfg(test)]
        PLAIN_ASCII_FAST_HITS.with(|c| c.set(c.get() + 1));
        let may_have_on_demand = {
            #[cfg(test)]
            {
                self.font_state.local_on_demand.is_some()
                    || (!self.font_state.isolated && crate::fonts::on_demand::has_idle())
            }
            #[cfg(not(test))]
            {
                !self.font_state.isolated && crate::fonts::on_demand::has_idle()
            }
        };
        if may_have_on_demand {
            self.request_on_demand_fonts(&layout_rc, text, style, &[], sans, &[], no_families, no_families, &[]);
        }
        if self.font_state.has_embedded_inter {
            self.check_embedded_inter_demand(&layout_rc, text, style, &[], &[]);
        }
        if (!self.font_state.has_unresolved_fallback || !self.font_state.fallbacks.unresolved_overflow) && crate::layout::shape_styles::layout_has_notdef(&layout_rc) {
            self.font_state.mark_unresolved_fallback();
        }
        let owned_span = (!pretty
            && !has_newline
            && keep != Keep::Secret
            && !spec.redacted
            && stamp_id
            && text.len() >= super::super::incremental::MIN_INCR_TEXT_BYTES
            && text.len() <= super::super::incremental::MAX_INCR_TEXT_BYTES
            && (keep == Keep::Owned || crate::paragraphs::keying::hints::lookup_edit_hint(text).is_some()))
            .then(|| super::super::incremental::OwnedDefaultSpan::from_span_input(&default_span, 0, plan.hint));
        let finished = self.finish_cold_layout(
            layout_rc,
            recycled_cap,
            text,
            max_width,
            keep,
            stamp_id,
            !has_newline,
            !has_newline && !pretty,
            spec.wrap_anywhere,
            cache,
            shape_key,
            key,
            g,
        );
        if let Some(span) = owned_span {
            let cert = certified_ascii.filter(|_| {
                finished.shaped.runs.len() == 1 && finished.shaped.faces.len() == 1 && !finished.shaped.base_level.is_rtl()
            });
            self.record_incremental_slot(
                spec, scale, max_width, keep, stamp_id, base, byte_order,
                no_wrap_analysis, allow_keyboard_route, shape_key, key, &finished, span, cert,
            );
        }
        Some(finished)
    }
}

#[cfg(test)]
mod tests {
    use super::take_plain_ascii_fast_hits;
    use crate::{
        Alignment, BrokenParagraph, Family, Flow, FontConfig, Keep, Span, TextDir, TextInput,
        TextStyle, TextSystem,
    };

    const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

    #[derive(Debug, PartialEq, Eq)]
    struct Sig {
        lines: usize,
        width: u32,
        full_width: u32,
        height: u32,
        rtl: bool,
        line_metrics: Vec<(usize, usize, u32, u32, u32, u32, u32, u32)>,
        runs: Vec<(usize, u32, u32, usize, usize, bool)>,
        glyphs: Vec<(u32, u32, u32, u32)>,
    }

    fn sig(layout: &BrokenParagraph) -> Sig {
        let mut line_metrics = Vec::new();
        let mut runs = Vec::new();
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
                    f.blob.data().len(),
                    f.index,
                    run.font_size().to_bits(),
                    rtr.start,
                    rtr.end,
                    run.is_rtl(),
                ));
                for cl in run.visual_clusters() {
                    for g in cl.glyphs() {
                        glyphs.push((g.id, g.x.to_bits(), g.y.to_bits(), g.advance.to_bits()));
                    }
                }
            }
        }
        Sig {
            lines: layout.len(),
            width: layout.width().to_bits(),
            full_width: layout.full_width().to_bits(),
            height: layout.height().to_bits(),
            rtl: layout.is_rtl(),
            line_metrics,
            runs,
            glyphs,
        }
    }

    fn make_ts() -> TextSystem {
        TextSystem::with_config(
            FontConfig::new()
                .families("Inter", "IBM Plex Mono")
                .system_fonts(false)
                .fonts(&[INTER, PLEX]),
        )
    }

    #[test]
    fn multiline_plain_ascii_matches_full_path_and_gates_pretty_and_incr() {
        let sans = TextStyle::new(14.0, 400.0);
        let mono = TextStyle { family: Family::Mono, ..sans };
        let code = "fn main() {\n    println!(\"hi\");\n}\n";
        let cases: &[(&str, &str, TextStyle, f32, Option<f32>, bool, bool, TextDir, Option<usize>)] = &[
            ("code-mono", code, mono, 1.0, None, false, false, TextDir::Auto, Some(1)),
            ("code-mono-2x", code, mono, 2.0, Some(180.0), false, false, TextDir::Auto, Some(1)),
            ("code-mono-pretty", code, mono, 1.0, Some(120.0), true, false, TextDir::Auto, Some(1)),
            ("code-sans", code, sans, 1.0, None, false, false, TextDir::Auto, Some(1)),
            ("sans-pretty-bypass", "alpha beta gamma\ndelta epsilon zeta", sans, 1.0, Some(110.0), true, false, TextDir::Auto, Some(0)),
            ("crlf", "alpha\r\nbeta\r\ngamma\r\n", mono, 1.0, None, false, false, TextDir::Auto, Some(1)),
            ("bare-cr", "alpha\rbeta", sans, 1.0, None, false, false, TextDir::Auto, Some(1)),
            ("empty-lines", "first\n\nthird\n\n", sans, 1.0, None, false, false, TextDir::Auto, Some(1)),
            ("trailing-nl", "hello\n", sans, 1.0, None, false, false, TextDir::Auto, Some(1)),
            ("wrap-narrow", "alpha beta gamma delta\nepsilon zeta eta theta", sans, 1.0, Some(80.0), false, false, TextDir::Auto, Some(1)),
            ("wrap-anywhere", "supercalifragilistic\nexpialidocious", mono, 1.0, Some(60.0), false, true, TextDir::Auto, Some(1)),
            ("only-lf", "\n", sans, 1.0, None, false, false, TextDir::Auto, None),
            ("only-crlf-lf", "\r\n\n", mono, 1.0, None, false, false, TextDir::Auto, None),
            ("rtl-base", "abc\ndef", sans, 1.0, Some(120.0), false, false, TextDir::Fixed(Flow::Rtl), None),
        ];

        for &(label, sample, style, scale, max_width, pretty, wrap_anywhere, dir, expect_hits) in cases {
            let mut ts_fast = make_ts();
            let mut ts_full = make_ts();
            let mut fast_in = TextInput::plain(sample, &[], style);
            fast_in.pretty = pretty;
            fast_in.wrap_anywhere = wrap_anywhere;
            fast_in.dir = dir;
            let noop = [Span::new(0, sample.len())];
            let mut full_in = TextInput::plain(sample, &noop, style);
            full_in.pretty = pretty;
            full_in.wrap_anywhere = wrap_anywhere;
            full_in.dir = dir;

            take_plain_ascii_fast_hits();
            let fast = ts_fast.layout_input(&fast_in, scale, max_width, Alignment::Start, Keep::Cached);
            let hits = take_plain_ascii_fast_hits();
            if let Some(expected) = expect_hits {
                assert_eq!(hits, expected, "unexpected fast-path hit count for {label}");
            }
            let full = ts_full.layout_input(&full_in, scale, max_width, Alignment::Start, Keep::Cached);
            assert_eq!(take_plain_ascii_fast_hits(), 0, "control must use full path for {label}");
            assert_eq!(sig(&fast), sig(&full), "multiline parity mismatch for {label}");
        }

        // Cached unconstrained multi-line layout must not record a finite single_line_advance:
        // a narrower cached query must rebreak identically to the full path.
        let multi = "alpha beta gamma delta\nepsilon zeta eta theta";
        let mut ts_fast = make_ts();
        let mut ts_full = make_ts();
        take_plain_ascii_fast_hits();
        let wide = ts_fast.layout_rich(multi, &[], sans, 1.0, None);
        assert_eq!(take_plain_ascii_fast_hits(), 1);
        let narrow_fast = ts_fast.layout_rich(multi, &[], sans, 1.0, Some(70.0));
        let noop = [Span::new(0, multi.len())];
        drop(ts_full.layout_rich(multi, &noop, sans, 1.0, None));
        let narrow_full = ts_full.layout_rich(multi, &noop, sans, 1.0, Some(70.0));
        assert!(narrow_fast.len() > wide.len(), "narrow multi-line query must wrap");
        assert_eq!(sig(&narrow_fast), sig(&narrow_full));

        // Long owned multi-line ASCII must never populate an incremental-edit slot.
        let long = "let value = 42;\n".repeat(crate::layout::shape::incremental::MIN_INCR_TEXT_BYTES / 16 + 2);
        let mut ts_owned = make_ts();
        take_plain_ascii_fast_hits();
        let _owned = ts_owned.layout_input(&TextInput::plain(&long, &[], mono), 1.0, None, Alignment::Start, Keep::Owned);
        assert_eq!(take_plain_ascii_fast_hits(), 1);
        assert!(
            ts_owned.incremental_edit.slots.iter().all(Option::is_none),
            "multi-line layout must not populate incremental edit slot",
        );
    }
}
