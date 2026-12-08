//! Text field placeholder, selection, caret placement, IME composition, spellcheck and
//! read-only selectable text marks/selection.

use super::*;

impl RuntimeCore {
    pub(super) fn paint_text_field(&mut self, leaf: &mut TextLeaf) {
        self.paint.extra_carets_scratch.clear();
        let TextLeaf {
            i, s, srgb, now, r, o, color, tk, raster, scale_motion, gliding, ins, x0, x1, y0, y1, origin, rest_origin, glide, off, clip, fade, shown, input_caret, ..
        } = *leaf;
        let read_only = self.is_node_read_only(i);
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(laid), Some(inp)) = (&n.text, &n.text_layout, &n.input) else {
            return;
        };
        let flow = laid.view();
        let e = &inp.edit;
        // The bytes of the paragraphs the clip shows, which a long draft's selection and
        // spelling marks are drawn in; the newline after the last one included.
        let (top, bottom) = if tk > 1e-4 {
            ((shown[0] - origin[1]) / tk, (shown[1] - origin[1]) / tk)
        } else {
            (f32::NEG_INFINITY, f32::INFINITY)
        };
        let shown_bytes = match flow {
            crate::text::TextFlow::Custom(c) => c.visible_byte_range(top, bottom),
            _ => flow.pieces_in(top, bottom).fold(None, |acc: Option<(usize, usize)>, p| {
                let end = p.end.saturating_add(1);
                Some(match acc {
                    Some((lo, hi)) => (lo.min(p.start), hi.max(end)),
                    None => (p.start, end),
                })
            }),
        };
        let departing = self.motion.flights().iter().any(|f| {
            f.departs(&n.path, n.key.as_deref()) && f.alphas(f.destination, now, self.reduced_motion).0 > 0.0
        });
        let pl_alpha = self.motion.launches().placeholder_alpha(n.id, self.t, self.reduced_motion);
        if !matches!(flow, crate::text::TextFlow::Custom(_)) && e.text.is_empty() && e.preedit().is_none() && !inp.placeholder.is_empty() && !departing && pl_alpha > 0.001 {
            let ll0_x = spec.cold.line_layouts.first().map_or(0.0, |l| l.first_line_x);
            let ti_pt = spec.cold.text_indent + ll0_x;
            let ti = if ti_pt == 0.0 || !ti_pt.is_finite() {
                0.0
            } else {
                (ti_pt * s).clamp(-1e7, 1e7).round() * tk
            };
            let code_layout = spec.cold.code_block_style.layout();
            let pl_code = spec.cold.blocks.first() == Some(&crate::edit::Block::Code);
            let pl_indent = if pl_code {
                let digits = if code_layout.line_numbers { crate::text::code_run_digits(&spec.cold.blocks, 0) } else { 0 };
                code_layout.line_geometry(spec.style.size, s, digits).text_x * tk + ti
            } else {
                spec.cold.blocks.first().map_or(0.0, |b| (b.indent_pt(spec.style.size) * s).round() * tk) + ti
            };
            // A one-line or unwrapped field's placeholder stays on its line, cut by the field's
            // clip, as its text does; a wrapped multi-line field's wraps at its width with the
            // same line alignment as entered text.
            let wraps = spec.wrap && !inp.single_line && !spec.cold.line_layouts.first().is_some_and(|l| l.nowrap);
            let wrap = wraps.then(|| (x1 - x0 - pl_indent).max(0.0) / tk.max(1e-4) + FIT_SLACK);
            let pl_align = if wraps {
                crate::runtime::commit::text_layout::line_alignment(spec)
            } else {
                parley::Alignment::Start
            };
            // A by-paragraph field's placeholder is a `dir="auto"` text of its own, as
            // Desktop's composer draws it: in its own direction, its field's padding with it.
            let own = spec.by_paragraph(true);
            let options = match spec.dir() {
                crate::el::TextDir::ByteOrder => crate::text::RichLayoutOptions::new().byte_order(true),
                crate::el::TextDir::Fixed(f) if !own => crate::text::RichLayoutOptions::new().flow(Some(f)),
                crate::el::TextDir::Plaintext(Some(f)) if crate::Direction::of(&inp.placeholder).is_none() => {
                    crate::text::RichLayoutOptions::new().flow(Some(f))
                }
                _ => crate::text::RichLayoutOptions::new(),
            }
            .align(pl_align)
            .mono_tab_columns(spec.cold.mono_tab_columns)
            .line_height_mode(spec.cold.line_height_mode);
            let pl_style = inp.placeholder_style.unwrap_or(spec.style);
            let pl = self.text.layout_rich_with(&inp.placeholder, &[], pl_style, s, wrap, options);
            let pl_flow = crate::el::Flow::of_layout(&pl);
            let pl_w = pl.full_width() * tk;
            let pad_shift = if own && pl_flow != n.flow { ins[2] - ins[0] } else { 0.0 };
            let (px0, px1) = (x0 - off[0] + pad_shift, x1 - off[0] + pad_shift);
            // Wrapped lines align inside `wrap`; unwrapped lines align between `px0` and `px1`
            // just as `text_x` positions entered text.
            let pl_x = match (pl_flow, wrap) {
                (crate::el::Flow::Ltr, Some(_)) => px0 + pl_indent,
                (crate::el::Flow::Rtl, Some(_)) => px0,
                (_, None) => {
                    let (ix0, ix1) = match pl_flow {
                        crate::el::Flow::Ltr => (px0 + pl_indent, px1),
                        crate::el::Flow::Rtl => (px0, px1 - pl_indent),
                    };
                    let w = text_width(pl_w);
                    match (spec.align, pl_flow) {
                        (Align::Start, crate::el::Flow::Ltr) | (Align::End, crate::el::Flow::Rtl) => ix0,
                        (Align::Center, _) => ix0 + (ix1 - ix0 - w) * 0.5,
                        (Align::End, crate::el::Flow::Ltr) | (Align::Start, crate::el::Flow::Rtl) => ix1 - w,
                    }
                }
            };
            let pl_clip = if inp.single_line && (pl_x + off[0] < x0 || pl_x + off[0] + pl_w > x1) {
                [clip[0].max(x0), clip[1], clip[2].min(x1), clip[3]]
            } else {
                clip
            };
            let pl_h = crate::text::spec_height_with_mode(&pl, pl_style, s, spec.exact_lines, spec.cold.line_height_mode) * tk;
            let pl_vgap = if pl_code { (code_layout.margin_y_px(s) + code_layout.layout_pad_y_px(s)) * tk } else { 0.0 };
            let pl_origin = [pl_x, text_y(spec, y0 - off[1], y1 - off[1], pl_h) + pl_vgap];
            let pl_r_origin = match (scale_motion, leaf.still_origin) {
                (ScaleMotion::Still, _) => pl_origin,
                (ScaleMotion::Moving, Some(so)) if tk > 1e-4 => [
                    so[0] + (pl_origin[0] - rest_origin[0]) * (raster / tk),
                    so[1] + (pl_origin[1] - rest_origin[1]) * (raster / tk),
                ],
                _ => [0.0, 0.0],
            };
            self.paint.glyph_scratch.clear();
            self.text.set_glyph_inks(inp.placeholder_color, &[]);
            self.text.set_glide(glide);
            self.text.glyphs_for_layout_scaled(&pl, pl_r_origin, raster, false, &mut self.paint.glyph_scratch);
            self.text.set_glide([0.0; 2]);
            let pc = premul(inp.placeholder_color, o * pl_alpha, srgb);
            let zoom = tk / raster;
            for q in &self.paint.glyph_scratch {
                let [gx0, gy0] = if zoom == 1.0 && pl_origin == pl_r_origin {
                    [q.rect[0], q.rect[1]]
                } else {
                    std::array::from_fn(|k| pl_origin[k] + (q.rect[k] - pl_r_origin[k]) * zoom)
                };
                if gy0 > pl_clip[3] || gy0 + q.rect[3] * zoom < pl_clip[1]
                    || gx0 > pl_clip[2] || gx0 + q.rect[2] * zoom < pl_clip[0]
                {
                    continue;
                }
                self.instances.extend(
                    glyph_or_image(q, &self.text, &mut self.images, pc, pl_clip, fade)
                        .map(|g| zoom_glyph(g, pl_origin, pl_r_origin, zoom)),
                );
            }
        }
        if e.focused && !departing {
            let (a, b) = e.range();
            let (highlight, ink) = inp
                .selection_style
                .map_or((inp.selection, None), |st| st.pick(self.caret_window_focused()));
            let hl_premul = premul(highlight, o, srgb);
            if a != b && e.preedit().is_none() {
                let (da, db) = e.display_selection_range(a, b);
                // An inactive window paints a field's selection in its inactive pair, as a browser does.
                if let Some((shown_a, shown_b)) = shown_bytes {
                    let (sa, sb) = (da.max(shown_a), db.min(shown_b));
                    if sa < sb {
                        selectable::push_field_selection(
                            &mut self.instances,
                            flow,
                            sa,
                            sb,
                            origin,
                            tk,
                            hl_premul,
                            s,
                            clip,
                            fade,
                        );
                    }
                }
                leaf.selected_ink = ink.map(|c| (da, db, premul(c, o, srgb)));
            }
            // A range selection hides the caret, as a browser's field and a native one do.
            if a == b || e.is_composing() {
                leaf.caret = input_caret;
            }
            if e.has_extra_carets() && e.preedit().is_none() {
                for (sa, sf, aff) in e.secondary_carets() {
                    if sa != sf {
                        if let Some((shown_a, shown_b)) = shown_bytes {
                            let (da, db) = e.display_selection_range(sa.min(sf), sa.max(sf));
                            let (ca, cb) = (da.max(shown_a), db.min(shown_b));
                            if ca < cb {
                                selectable::push_field_selection(
                                    &mut self.instances,
                                    flow,
                                    ca,
                                    cb,
                                    origin,
                                    tk,
                                    hl_premul,
                                    s,
                                    clip,
                                    fade,
                                );
                            }
                        }
                    } else if input_caret.is_some() {
                        let style = inp.caret_style;
                        let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
                        let bb = flow.caret(e.display_index(sf).min(spec.content.len()), aff, width_pt * s);
                        let line_h = if bb.y1 > bb.y0 { (bb.y1 - bb.y0) as f32 } else { spec.style.line_px() * s };
                        let glide_x = gliding.then(|| pixel_snap::text_glide(r[0]));
                        self.paint.extra_carets_scratch.push(helpers::caret_pixel_rect(
                            origin[0], origin[1], bb.x0 as f32, bb.y0 as f32, line_h, tk, s, glide_x, style,
                        ));
                    }
                }
            }
            // The composition's underline: thin under what's composed, thick under the
            // clause being converted, each clause a point short at both ends so clauses
            // read apart, as Chromium draws them (`CompositionMarkerPainter`).
            if e.preedit().is_some() {
                let pa = e.display_preedit_start();
                for clause in e.preedit_clauses() {
                    let (a, b, thick) = (pa + clause.range().start, pa + clause.range().end, if clause.is_target() { 2.0 } else { 1.0 });
                    for (bb, _) in flow.range_boxes(a, b, false) {
                        let (x0, x1) = (origin[0] + bb.x0 as f32 * tk, origin[0] + bb.x1 as f32 * tk);
                        let inset = if x1 - x0 > 4.0 * s { s } else { 0.0 };
                        let h = thick * s;
                        self.instances.push(rect_inst(
                            [x0 + inset, origin[1] + bb.y1 as f32 * tk - h, x1 - x0 - 2.0 * inset, h],
                            premul(color, o, srgb),
                            0.0,
                            clip,
                            fade,
                        ));
                    }
                }
            }
        }
        // Misspelled words (`El::spellcheck`), but the one the caret is typing.
        if inp.spellcheck
            && !e.is_secure()
            && !read_only
            && e.preedit().is_none()
            && !departing
            && let Some((shown_a, shown_b)) = shown_bytes
        {
            // Windows, Linux and the web check word by word, so the paragraphs shown are
            // checked alone: a 20,000-line draft hashes and walks only what's on screen.
            // macOS finds each text's language from the whole of it.
            let (from, to) = if e.has_display_transforms() {
                (e.model_index_start(shown_a).min(e.text.len()), e.model_index(shown_b).min(e.text.len()))
            } else {
                (shown_a.min(e.text.len()), shown_b.min(e.text.len()))
            };
            let slice = e.text.get(from..to);
            let found = if cfg!(any(
                target_os = "windows",
                all(any(target_os = "linux", target_arch = "wasm32"), feature = "hunspell")
            )) && (from > 0 || to < e.text.len())
                && let Some(sub) = slice
            {
                std::rc::Rc::new(
                    crate::spell::misspelled(sub, Some(self.frame.live.waker()))
                        .iter()
                        .map(|&(a, b)| (a + from, b + from))
                        .collect::<Vec<_>>(),
                )
            } else {
                crate::spell::misspelled(&e.text, Some(self.frame.live.waker()))
            };
            // The word typing left the caret in waits unmarked until the pause ends (`spell::pause`).
            // Typing shows in the paragraphs shown, the caret's among them.
            let watched = slice.unwrap_or(e.text.as_str());
            let caret = if e.focused {
                crate::spell::pause::observe(&mut self.edit.spell_watch, &n.path, watched, e.range(), self.clock)
            } else {
                None
            };
            let color = premul(SPELLING, o, srgb);
            for &(a, b) in found.iter().filter(|&&(a, b)| caret.is_none_or(|c| c < a || c > b)) {
                let (da, db) = e.display_selection_range(a, b);
                if da >= db || db < shown_a || da > shown_b {
                    continue;
                }
                for (bb, baseline) in flow.range_boxes(da, db, false) {
                    // Its top a point under the baseline, as Chromium's.
                    let top = origin[1] + (baseline + s) * tk;
                    let (x0, x1) = (origin[0] + bb.x0 as f32 * tk, origin[0] + bb.x1 as f32 * tk);
                    push_spelling_marker(&mut self.instances, x0, x1, top, s * tk, color, clip, fade);
                }
            }
        }
    }

    pub(super) fn paint_selectable_text(
        &mut self,
        leaf: &mut TextLeaf,
        sel_ranges: &[(usize, usize, usize)],
        mark_ranges: &[(usize, usize, usize)],
    ) {
        let TextLeaf { i, text_start, s, srgb, r, o, tk, gliding, origin: base_origin, clip, fade, text_fades, .. } = *leaf;
        let browse = if sel_ranges.is_empty() { self.caret_browse_collapsed_on(i) } else { None };
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(laid)) = (&n.text, &n.text_layout) else { return };
        if !spec.selectable || n.input.is_some() {
            return;
        }
        let flow = laid.view();
        // A mark keeps the active selection's highlight, whatever the window's focus, and
        // the glyphs their own ink, as a custom highlight's background does.
        let highlight = spec.cold.selection_style.map_or(spec.cold.selection, |st| st.pick(true).0);
        let fill = premul(highlight, o, srgb);
        for &(_, a, b) in mark_ranges.iter().filter(|m| m.0 == i) {
            let map = |a, b| n.elided.map_or((a, b), |e| e.range(a, b));
            text_marks::push_mark(&mut self.instances, flow, &spec.content, (a, b), map, base_origin, tk, fill, clip, fade);
        }
        if let Some((a, b)) = selectable::range_in(sel_ranges, i) {
            let (a, b) = n.elided.map_or((a, b), |e| e.range(a, b));
            // `::selection` with a colour recolours the selected glyphs, as a field's does.
            let (highlight, ink) = spec
                .cold
                .selection_style
                .map_or((spec.cold.selection, None), |st| st.pick(self.caret_window_focused()));
            selectable::push_selection(
                &mut self.instances,
                flow,
                a,
                b,
                base_origin,
                tk,
                premul(highlight, o, srgb),
                s,
                clip,
                fade,
                if text_fades { text_start } else { 0 },
            );
            if let Some(c) = ink {
                leaf.selected_ink = Some((a, b, premul(c, o, srgb)));
            }
        } else if let Some((byte, affinity)) = browse {
            let style = spec.cold.caret_style;
            let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
            let drawn_byte = n.elided.map_or(byte, |e| e.range(byte, byte).0);
            let bb = flow.caret(drawn_byte, affinity, width_pt * s);
            let line_h = if bb.y1 > bb.y0 { (bb.y1 - bb.y0) as f32 } else { spec.style.line_px() * s };
            let glide_x = gliding.then(|| pixel_snap::text_glide(r[0]));
            leaf.caret = Some(helpers::caret_pixel_rect(
                base_origin[0], base_origin[1], bb.x0 as f32, bb.y0 as f32, line_h, tk, s, glide_x, style,
            ));
        }
    }

    pub(super) fn paint_text_carets(&mut self, leaf: &TextLeaf) {
        let &TextLeaf { i, s, tk, o, srgb, color, clip, fade, caret, .. } = leaf;
        if caret.is_none() && self.paint.extra_carets_scratch.is_empty() {
            return;
        }
        let in_clip = |rect: [f32; 4]| {
            rect[2] > 0.0 && rect[3] > 0.0
                && rect[0] + rect[2] > clip[0] && rect[0] < clip[2]
                && rect[1] + rect[3] > clip[1] && rect[1] < clip[3]
        };
        let any_in_clip = caret.is_some_and(in_clip)
            || self.paint.extra_carets_scratch.iter().copied().any(in_clip);
        if !any_in_clip {
            self.paint.extra_carets_scratch.clear();
            return;
        }
        let (c, target, allow_blink, style) = {
            let n = &self.tree.nodes[i];
            let Some(spec) = &n.text else {
                self.paint.extra_carets_scratch.clear();
                return;
            };
            match &n.input {
                Some(inp) => (
                    if inp.caret_inked { inp.caret } else { color },
                    crate::runtime::selection::blink::CaretFingerprint::for_input(n.id, &inp.edit),
                    inp.caret_blink && !inp.edit.is_composing(),
                    inp.caret_style,
                ),
                None => {
                    let (byte, aff) = self.caret_browse_collapsed_on(i).unwrap_or((0, parley::Affinity::Downstream));
                    (
                        spec.cold.caret.unwrap_or(color),
                        crate::runtime::selection::blink::CaretFingerprint::for_browse(n.id, byte, aff),
                        !spec.flags.has(crate::el::TextFlags::NO_CARET_BLINK),
                        spec.cold.caret_style,
                    )
                }
            }
        };
        let blink_alpha = self.caret_blink_alpha(target, allow_blink, style.and_then(|st| st.pulse));
        if blink_alpha <= 0.0 {
            self.paint.extra_carets_scratch.clear();
            return;
        }
        let cc = premul(c, o * blink_alpha, srgb);
        let push = |instances: &mut Vec<Instance>, rect: [f32; 4]| {
            if in_clip(rect) {
                let radius = helpers::caret_radius_px(rect, tk, s, style);
                instances.push(rect_inst(rect, cc, radius, clip, fade));
            }
        };
        if let Some(rect) = caret {
            push(&mut self.instances, rect);
        }
        for idx in 0..self.paint.extra_carets_scratch.len() {
            push(&mut self.instances, self.paint.extra_carets_scratch[idx]);
        }
        self.paint.extra_carets_scratch.clear();
    }
}

#[cfg(test)]
#[path = "field_tests.rs"]
mod tests;
