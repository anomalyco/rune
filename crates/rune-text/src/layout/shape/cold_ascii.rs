//! Plain-ASCII single-line direct shaping fast path for `TextSystem::layout_with_scratch`.

use super::super::*;

#[cfg(test)]
thread_local! {
    static PLAIN_ASCII_FAST_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_plain_ascii_fast_hits() -> usize {
    PLAIN_ASCII_FAST_HITS.with(|c| c.replace(0))
}

const ASCII_CMAP_CACHE_SLOTS: usize = 16;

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
pub(crate) fn printable_ascii_fully_covered(
    blob_id: u64,
    face_index: u32,
    charmap: &parley::fontique::Charmap<'_>,
) -> bool {
    cached_ascii_cmap_mask(blob_id, face_index, charmap) & PRINTABLE_ASCII_MASK
        == PRINTABLE_ASCII_MASK
}

fn cached_ascii_cmap_mask(
    blob_id: u64,
    face_index: u32,
    charmap: &parley::fontique::Charmap<'_>,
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
        if charmap.map(b).is_some_and(|g| g != 0) {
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
        if (cfg!(target_os = "windows") && !self.font_files.is_empty())
            || self
                .primary_trak(style.family, style.weight, style.italic)
                .is_some()
        {
            return None;
        }
        let resolved_features = self
            .feature_cache
            .resolve(style.features, spec.element_features);
        let (features, ligated_features, explicit_trak, stripped) = (
            resolved_features.features(),
            resolved_features.ligated(),
            resolved_features.explicit_trak(),
            resolved_features.stripped(),
        );
        let predicted_family_feats =
            self.primary_family_features(style.family, style.weight, style.italic);
        let base_axes = self.primary_axes(style.family, style.weight, style.italic);
        let unligated: std::borrow::Cow<'_, [parley::FontFeature]> =
            if mono_style && !features.is_empty() {
                std::borrow::Cow::Owned(
                    features
                        .iter()
                        .chain(&crate::layout::span::LIGATURES_OFF)
                        .copied()
                        .collect(),
                )
            } else {
                std::borrow::Cow::Borrowed(&crate::layout::span::LIGATURES_OFF[..])
            };
        let (sans_stack, _) = self.resolve_base_family_stacks(style.family, false);
        let sans = sans_stack.as_slice();
        if keep != Keep::Secret && text.len() > crate::layout::cache::LAYOUT_CX_RESET_TEXT_BYTES {
            self.layout_cx_scratch
                .step(crate::layout::cache::LayoutCxScratchEvent::OversizedShape);
        }
        let (mut layout_rc, recycled_cap) = if keep == Keep::Secret {
            (Rc::new(Layout::default()), 0)
        } else {
            self.layouts.take_recycled(text.len())
        };
        let ascii_hint = self.resolve_plain_ascii_font_hint(sans, style.weight, style.italic);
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
                stripped || !style.features.is_empty(),
                features,
                explicit_trak,
                ligated_features,
                unligated.as_ref(),
                predicted_family_feats.as_deref(),
            );
            match variations(style, style.size, &base_axes) {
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
            if let Some((ref hint_font, hint_mask)) = ascii_hint {
                parley_engine::Shaper::with_ascii_font_hint(hint_font, hint_mask, build);
            } else {
                build();
            }
        }
        layout.break_all_lines(max_width);
        if !self.plain_ascii_single_face_clean(layout, predicted_family_feats.as_deref(), false) {
            return None;
        }
        #[cfg(test)]
        PLAIN_ASCII_FAST_HITS.with(|c| c.set(c.get() + 1));
        layout.align(align, justify::alignment(false));
        self.request_on_demand_fonts(layout, text, style, &[], sans, &[], &[], &[], &[]);
        self.check_embedded_inter_demand(layout, text, style, &[], &[]);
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
