//! Plain-ASCII single-line direct shaping fast path for `TextSystem::layout_with_scratch`.

use super::super::*;
use crate::layout::shape_styles::{
    FamilyStack, PlainAsciiLigated, PlainAsciiPlan, PlainAsciiPlanCache, PlainAsciiPlanEntry,
    PlainAsciiPlanKey, PlainAsciiReadyPlan, family_slice_bytes,
};

#[cfg(test)]
thread_local! {
    static PLAIN_ASCII_FAST_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_plain_ascii_fast_hits() -> usize {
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

impl PlainAsciiLigated {
    #[inline]
    fn as_slice(&self) -> Option<&[parley::FontFeature]> {
        match self {
            Self::None => None,
            Self::DefaultOn => Some(&crate::layout::span::LIGATURES_ON[..]),
            Self::Custom(s) => Some(s),
        }
    }

    fn heap_bytes(&self) -> usize {
        match self {
            Self::Custom(s) => s
                .len()
                .saturating_mul(std::mem::size_of::<parley::FontFeature>()),
            Self::None | Self::DefaultOn => 0,
        }
    }
}

impl PlainAsciiReadyPlan {
    fn heap_bytes(&self) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let features_bytes = self
            .features
            .len()
            .saturating_mul(std::mem::size_of::<parley::FontFeature>());
        let unligated_bytes = self.unligated.as_deref().map_or(0, |u| {
            u.len()
                .saturating_mul(std::mem::size_of::<parley::FontFeature>())
        });
        rc_hdr
            .saturating_add(std::mem::size_of::<Self>())
            .saturating_add(features_bytes)
            .saturating_add(self.ligated.heap_bytes())
            .saturating_add(unligated_bytes)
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
    mask: u128,
}

thread_local! {
    static ASCII_CMAP_CACHE: std::cell::RefCell<([AsciiCmapEntry; ASCII_CMAP_CACHE_SLOTS], usize)> =
        const {
            std::cell::RefCell::new((
                [AsciiCmapEntry {
                    blob_id: 0,
                    face_index: 0,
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
    cached_ascii_cmap_mask_with(blob_id, face_index, |b| charmap.map(b)) & PRINTABLE_ASCII_MASK
        == PRINTABLE_ASCII_MASK
}

fn cached_ascii_cmap_mask(
    blob_id: u64,
    face_index: u32,
    charmap: &parley::fontique::Charmap<'_>,
) -> u128 {
    cached_ascii_cmap_mask_with(blob_id, face_index, |b| charmap.map(b))
}

fn cached_ascii_cmap_mask_with(
    blob_id: u64,
    face_index: u32,
    mut map_byte: impl FnMut(u8) -> Option<u32>,
) -> u128 {
    if let Some(mask) = ASCII_CMAP_CACHE.with(|cache| {
        let (entries, len) = &*cache.borrow();
        entries[..*len]
            .iter()
            .find(|e| e.blob_id == blob_id && e.face_index == face_index)
            .map(|e| e.mask)
    }) {
        return mask;
    }
    let mut mask = 0_u128;
    for b in 0x20_u8..=0x7E_u8 {
        if map_byte(b).is_some_and(|g| g != 0) {
            mask |= 1_u128 << b;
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
            mask,
        };
    });
    mask
}

impl TextSystem {
    /// Resolves the first candidate face in `families` matching `(weight, italic)` that carries a
    /// valid `cmap`, paired with its cached printable-ASCII (`0x20..=0x7E`) coverage bitmask.
    ///
    /// Queries only the explicit family stack (without script fallbacks) so any face covering all
    /// ASCII bytes in the paragraph matches `parley`'s per-cluster `FontSelector` identically.
    fn resolve_plain_ascii_font_hint(
        &mut self,
        families: &[FontFamilyName<'_>],
        weight: f32,
        italic: bool,
    ) -> Option<(parley_engine::FontInstance, u128)> {
        self.sync_parley_fonts();
        let mut query = self
            .font_cx
            .collection
            .query(&mut self.font_cx.source_cache);
        query.set_families(families.iter().map(|f| match f {
            FontFamilyName::Named(name) => parley::fontique::QueryFamily::Named(name.as_ref()),
            FontFamilyName::Generic(g) => parley::fontique::QueryFamily::Generic(*g),
        }));
        query.set_attributes(parley::fontique::Attributes {
            width: parley::fontique::FontWidth::NORMAL,
            style: if italic {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            },
            weight: FontWeight::new(weight),
        });
        let mut found = None;
        query.matches_with(|font| {
            let Some(charmap) = font.charmap() else {
                return parley::fontique::QueryStatus::Continue;
            };
            let mask = cached_ascii_cmap_mask(font.blob.id(), font.index, &charmap);
            found = Some((
                parley_engine::FontInstance {
                    font: parley_engine::FontData::new(font.blob.clone(), font.index),
                    synthesis: font.synthesis,
                },
                mask,
            ));
            parley::fontique::QueryStatus::Stop
        });
        found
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
            font_files_len: self.font_files.len(),
            family_features_hash: self.family_features_hash,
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
        if (cfg!(target_os = "windows") && !self.font_files.is_empty())
            || self
                .primary_trak(style.family, style.weight, style.italic)
                .is_some()
        {
            if cacheable_elem_features {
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
            return None;
        }
        let resolved_features = self.feature_cache.resolve(style.features, element_features);
        let features_slice = resolved_features.features();
        let features: Box<[parley::FontFeature]> = if features_slice.is_empty() {
            Box::default()
        } else {
            Box::from(features_slice)
        };
        let ligated = match resolved_features.ligated() {
            None => PlainAsciiLigated::None,
            Some(s) if s == crate::layout::span::LIGATURES_ON => PlainAsciiLigated::DefaultOn,
            Some(s) => PlainAsciiLigated::Custom(Box::from(s)),
        };
        let explicit_trak = resolved_features.explicit_trak();
        let stripped = resolved_features.stripped();
        let unligated = (mono_style && !features.is_empty()).then(|| {
            features
                .iter()
                .chain(&crate::layout::span::LIGATURES_OFF)
                .copied()
                .collect::<Vec<_>>()
                .into_boxed_slice()
        });
        let predicted_family_feats =
            self.primary_family_features(style.family, style.weight, style.italic);
        let base_axes = self.primary_axes(style.family, style.weight, style.italic);
        let (sans_stack, _) = self.resolve_base_family_stacks(style.family, false);
        let sans: Rc<[FontFamilyName<'static>]> = match sans_stack {
            FamilyStack::Shared(rc) => rc,
            FamilyStack::Owned(v) => Rc::from(v),
        };
        let hint = self.resolve_plain_ascii_font_hint(&sans, style.weight, style.italic);
        let ready = Rc::new(PlainAsciiReadyPlan {
            hint,
            sans,
            features,
            ligated,
            explicit_trak,
            stripped,
            unligated,
            predicted_family_feats,
            base_axes,
        });
        if cacheable_elem_features && ready.features.len() <= MAX_CACHED_PLAN_FEATURES {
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

    /// Direct shaping fast path for plain, printable, single-line ASCII text with no spans,
    /// span styles, inline extras, tabs, script fallbacks, `trak`, or Windows system-font
    /// weight/bold overrides. Falls back to the full path if `plain_ascii_single_face_clean`
    /// detects a fallback face requiring post-shaping adjustments.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_layout_plain_ascii(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        keep: Keep,
        no_wrap_analysis: bool,
        stamp_id: bool,
        byte_order: bool,
        base: parley::BaseDirection,
        cache: bool,
        shape_key: u64,
        key: u64,
        g: u32,
    ) -> Option<Rc<Layout<Ink>>> {
        let (text, style) = (spec.content, spec.style);
        let mono_style = matches!(style.family, Family::Mono | Family::SystemMono);
        if self.needs_system_mono(style.family, false) {
            self.system_mono();
        }
        if let Family::Named(list) = style.family {
            self.load_installed(list);
        }
        let plan = self.resolve_plain_ascii_plan(style, spec.element_features, mono_style)?;
        let sans = plan.sans.as_ref();
        if keep != Keep::Secret && text.len() > crate::layout::cache::LAYOUT_CX_RESET_TEXT_BYTES {
            self.layout_cx_scratch
                .step(crate::layout::cache::LayoutCxScratchEvent::OversizedShape);
        }
        let (mut layout_rc, recycled_cap, from_ephemeral) = if keep == Keep::Secret {
            (Rc::new(Layout::default()), 0, false)
        } else {
            self.layouts.take_recycled(text.len(), keep == Keep::Owned)
        };
        self.sync_parley_fonts();
        let layout = Rc::make_mut(&mut layout_rc);
        {
            let mut b = self
                .layout_cx
                .ranged_builder(&mut self.font_cx, text, scale, true);
            b.set_base_direction(base);
            if !no_wrap_analysis {
                b.set_line_break_override(Some(parley::CHROMIUM_LINE_BREAK_OVERRIDE));
            }
            b.push_default(FontFamily::from(sans));
            b.push_default(StyleProperty::Locale(self.language));
            b.push_default(StyleProperty::FontSize(style.size));
            b.push_default(StyleProperty::FontWeight(FontWeight::new(style.weight)));
            if style.italic {
                b.push_default(StyleProperty::FontStyle(FontStyle::Italic));
            }
            crate::fonts::family_features::push_default_features(
                &mut b,
                mono_style,
                false,
                plan.stripped || !style.features.is_empty(),
                &plan.features,
                plan.explicit_trak,
                plan.ligated.as_slice(),
                plan.unligated
                    .as_deref()
                    .unwrap_or(&crate::layout::span::LIGATURES_OFF[..]),
                plan.predicted_family_feats.as_deref(),
            );
            match variations(style, style.size, &plan.base_axes) {
                (Some(one), _) => {
                    b.push_default(parley::FontVariations::List(std::borrow::Cow::Borrowed(&[
                        one,
                    ])))
                }
                (None, settings) if !settings.is_empty() => b.push_default(
                    parley::FontVariations::List(std::borrow::Cow::Owned(settings)),
                ),
                _ => {}
            }
            crate::layout::shape_styles::push_default_line_height(
                &mut b,
                spec.line_height_mode,
                style.line_px(),
                text.len(),
            );
            b.push_default(StyleProperty::LineBreak(LINE_BREAK));
            if spec.wrap_anywhere {
                b.push_default(StyleProperty::OverflowWrap(parley::OverflowWrap::Anywhere));
            }
            if style.tracking != 0.0 {
                b.push_default(StyleProperty::LetterSpacing(style.tracking));
            }
            let build = || {
                crate::fonts::web_fallback::build_layout_into(
                    b,
                    layout,
                    text,
                    byte_order,
                    no_wrap_analysis,
                    sans,
                    &[],
                    mono_style,
                    &[],
                    &[],
                );
            };
            if let Some((ref hint_font, hint_mask)) = plan.hint {
                parley_engine::Shaper::with_ascii_font_hint(hint_font, hint_mask, build);
            } else {
                build();
            }
        }
        layout.break_all_lines(max_width);
        if !self.plain_ascii_single_face_clean(
            &layout_rc,
            plan.predicted_family_feats.as_deref(),
            false,
        ) {
            if from_ephemeral {
                self.layouts.put_ephemeral(layout_rc);
            }
            return None;
        }
        #[cfg(test)]
        PLAIN_ASCII_FAST_HITS.with(|c| c.set(c.get() + 1));
        let layout = Rc::make_mut(&mut layout_rc);
        layout.align(align, justify::alignment(false));
        let may_have_on_demand = {
            #[cfg(test)]
            {
                self.local_on_demand.is_some()
                    || (!self.isolated && crate::fonts::on_demand::has_idle())
            }
            #[cfg(not(test))]
            {
                !self.isolated && crate::fonts::on_demand::has_idle()
            }
        };
        if may_have_on_demand {
            self.request_on_demand_fonts(layout, text, style, &[], sans, &[], &[], &[], &[]);
        }
        if self.has_embedded_inter {
            self.check_embedded_inter_demand(layout, text, style, &[], &[]);
        }
        if !self.has_unresolved_fallback && crate::layout::shape_styles::layout_has_notdef(layout) {
            self.has_unresolved_fallback = true;
        }
        Some(self.finish_cold_layout(
            layout_rc,
            recycled_cap,
            text,
            max_width,
            keep,
            stamp_id,
            true,
            cache,
            shape_key,
            key,
            g,
        ))
    }
}
