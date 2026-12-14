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

impl TextSystem {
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
