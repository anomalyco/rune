//! Selective retention and in-place refresh of settled (`lazy.is_none()`) paragraph layouts
//! across additive system fallback font arrivals during an edit or width change.

#![forbid(unsafe_code)]

use super::super::*;
use super::{FALLBACK_POISON_MASK, PrimaryFace};

impl TextSystem {
    /// Refreshes a stale settled (`lazy.is_none()`) `ParagraphLayout` across additive system
    /// fallback arrivals without clearing `keyed` or demoting surviving shaped paragraphs back
    /// to deferred `Lazy` runs.
    ///
    /// Unclean shaped paragraphs strictly outside the verified unchanged prefix/suffix bounds
    /// (`head_len..tail_start`) are reshaped in place from `spec.content` unless proven
    /// `is_boot_ascii_immune`; unclean paragraphs inside `head_len..tail_start` have their keys
    /// poisoned so the subsequent splice or rebuild never reuses them. Returns `false` when
    /// preconditions or edit bounds cannot be proven, letting `prepare_prev_across_fallback`
    /// fall back to full poisoning.
    pub(super) fn refresh_settled_for_edit(
        &mut self,
        laid: &mut Rc<ParagraphLayout>,
        spec: &TextInput<'_>,
        scale: f32,
        input: bool,
        primary: PrimaryFace,
    ) -> bool {
        if laid.lazy.is_some()
            || laid.scale.to_bits() != scale.to_bits()
            || !laid.line_layouts.is_empty()
            || !laid.line_widgets.is_empty()
            || laid.text_indent != 0.0
            || laid.code_block != crate::CodeBlockLayout::DEFAULT
            || !crate::layout::indent::trim_line_layouts(spec.line_layouts).is_empty()
            || !spec.pills.is_empty()
            || !spec.span_boxes.is_empty()
            || !spec.inline_boxes.is_empty()
            || !spec.line_widgets.is_empty()
            || !spec.no_wrap_ranges.is_empty()
            || !spec.span_styles.is_empty()
            || spec.text_indent != 0.0
            || !spec.blocks.iter().all(|&b| b == Block::Paragraph)
        {
            return false;
        }
        let forced = spec.paragraphs_flow();
        let start_flow = forced.unwrap_or(spec.plaintext_flow());
        let style_key = {
            let mut h = hash::KeyHasher::default();
            (
                hash::text_hash("", &[], spec.style, scale, None),
                spec.wrap_anywhere,
                spec.element_features,
                spec.mono_tab_columns,
                spec.line_height_mode,
                spec.is_byte_order(),
                forced,
            )
                .hash(&mut h);
            hash::mix_font_extras(hash::mix_wrap_trailing_spaces(hash::mix_word_break(hash::mix_language(h.finish(), spec.language), spec.word_break), spec.wrap_trailing_spaces), spec.word_spacing, spec.font_width, spec.font_synthesis)
        };
        let (layout_spans, layout_disjoint, _) = span::resolve_layout_spans(spec.spans, SpanProof::UNCERTIFIED);
        let raw_hint = lookup_edit_hint(spec.content);
        let valid_hint = keying::validate_hint(raw_hint, spec.content, spec.shape_key);
        let Some(bounds) = keying::reuse_bounds_validated(
            laid,
            spec.content,
            raw_hint.is_some(),
            valid_hint,
            None,
            false,
            &layout_spans,
            layout_disjoint,
            style_key,
            forced,
            start_flow,
            &mut self.last_diff,
        ) else {
            return false;
        };
        let (head_len, tail_start, delta) = (bounds.head_len, bounds.tail_start, bounds.byte_delta);
        if head_len == 0 && tail_start >= laid.paragraphs.len() {
            return false;
        }
        let Some(mut remaining) = laid.keyed.as_ref().map(|k| k.unclean_shaped) else {
            return false;
        };
        if remaining == 0 {
            Rc::make_mut(laid).shaped_epoch.set(self.shaped_epoch);
            return true;
        }
        let content = spec.content;
        let map_surviving = |i: usize, a: usize, b: usize| -> Option<(usize, usize)> {
            let (na, nb) = if i < head_len {
                (a, b)
            } else {
                (a.checked_add_signed(delta)?, b.checked_add_signed(delta)?)
            };
            (na <= nb && nb <= content.len() && content.is_char_boundary(na) && content.is_char_boundary(nb))
                .then_some((na, nb))
        };
        let (mut dirty_indices, mut poison_indices) = (Vec::new(), Vec::new());
        let (sys_fams, mut cur) = (self.font_state.font_files.family_ids(), laid.shift_cursor_at(0));
        let primary_family = self.font_state.fallbacks.own_families.iter().copied().find(|&id| {
            !sys_fams.contains(&id)
                && self.font_state.fonts.family(id).is_some_and(|f| f.fonts().iter().any(|fc| fc.blob().id() == primary.blob_id))
        });
        for (i, p) in laid.paragraphs.iter().enumerate() {
            if !p.is_shaped() || p.is_base_clean() {
                continue;
            }
            if (head_len..tail_start).contains(&i) {
                poison_indices.push(i);
            } else {
                let (a, b) = p.byte_range_shifted(cur.delta_at(i));
                let Some((na, nb)) = map_surviving(i, a, b) else {
                    return false;
                };
                let has_mono_span = !layout_spans.is_empty()
                    && spans_in(&layout_spans, na, nb, &[], layout_disjoint).any(|s| s.mono);
                let only_primary_family = !has_mono_span && primary_family.is_some_and(|pf_id| {
                    self.font_state.fonts.family(pf_id).is_some_and(|fam| {
                        p.layout.lines().all(|line| {
                            line.items().all(|item| match item {
                                PositionedItem::GlyphRun(gr) => crate::is_hidden_size(gr.run().font_size())
                                    || fam.fonts().iter().any(|fc| fc.blob().id() == gr.run().font().blob.id()),
                                PositionedItem::InlineBox(_) => false,
                            })
                        })
                    })
                });
                if !only_primary_family || !self.is_boot_ascii_immune(&p.layout, &content[na..nb], &sys_fams) {
                    dirty_indices.push(i);
                }
            }
            remaining = remaining.saturating_sub(1);
            if remaining == 0 {
                break;
            }
        }
        if dirty_indices.is_empty() {
            let pl = Rc::make_mut(laid);
            if !poison_indices.is_empty() {
                let paras = Rc::make_mut(&mut pl.paragraphs);
                for i in poison_indices {
                    paras[i].key ^= FALLBACK_POISON_MASK;
                }
            }
            pl.shaped_epoch.set(self.shaped_epoch);
            return true;
        }
        let old_content = laid.keyed.as_ref().and_then(|k| k.content.clone());
        let hi = laid.hanging_indent;
        if hi.reads_text() && old_content.is_none() {
            return false;
        }
        let mut pl = (**laid).clone();
        pl.materialize_shifts();
        let (line, max_width, align) = (spec.style.line_px() * scale, pl.max_width, pl.align);
        let para_pretty = spec.by_line && spec.pretty && !input;
        let mut epoch_before = self.shaped_epoch;
        let mut attempts = 0usize;
        loop {
            for &i in &dirty_indices {
                let (a, b, flow, para_key) = {
                    let p = pl.paragraph(i).expect("dirty index");
                    (p.start_byte(), p.end_byte(), p.flow(), p.key)
                };
                let Some((na, nb)) = map_surviving(i, a, b) else {
                    return false;
                };
                let words = &content[na..nb];
                let spans_vec: Vec<Span> = if layout_spans.is_empty() {
                    Vec::new()
                } else {
                    spans_in(&layout_spans, na, nb, &[], layout_disjoint).collect()
                };
                let para_dir = if spec.is_byte_order() { TextDir::ByteOrder } else { TextDir::Fixed(flow) };
                let para_in = TextInput {
                    shape_key: Some(para_key),
                    hanging_indent: hi,
                    element_features: spec.element_features,
                    mono_tab_columns: spec.mono_tab_columns,
                    line_height_mode: spec.line_height_mode,
                    word_break: spec.word_break, word_spacing: spec.word_spacing, font_width: spec.font_width, font_synthesis: spec.font_synthesis,
                    wrap_anywhere: spec.wrap_anywhere,
                    wrap_trailing_spaces: spec.wrap_trailing_spaces,
                    pretty: para_pretty,
                    dir: para_dir,
                    language: spec.language,
                    redacted: spec.redacted,
                    ..TextInput::plain(words, &spans_vec, spec.style)
                };
                self.reshape_dirty_para(&mut pl, i, &para_in, scale, max_width, align, a == b, line, primary, spans_vec.is_empty());
            }
            if self.shaped_epoch == epoch_before {
                break;
            }
            attempts += 1;
            if !self.is_system_fallback_epoch(epoch_before)
                || !self.verify_doc_invariants(&pl, spec, scale, primary)
                || attempts > 2
            {
                return false;
            }
            epoch_before = self.shaped_epoch;
        }
        if !poison_indices.is_empty() {
            let paras = Rc::make_mut(&mut pl.paragraphs);
            for i in poison_indices {
                paras[i].key ^= FALLBACK_POISON_MASK;
            }
        }
        let old_str = old_content.as_deref();
        self.reflow_after_dirty(&mut pl, dirty_indices[0], primary, hi, spec.style, scale, max_width, spec.wrap_anywhere, spec.wrap_trailing_spaces, align, |a, b| {
            Cow::Borrowed(old_str.map_or("", |s| &s[a..b]))
        });
        *laid = Rc::new(pl);
        true
    }
}
