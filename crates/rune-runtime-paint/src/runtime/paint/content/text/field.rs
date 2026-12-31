//! Text field placeholder, selection, caret placement, IME composition, spellcheck and
//! read-only selectable text marks/selection.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use super::glyphs::cold::FlatByteMap;
use super::*;

/// Pre-indexes non-empty secondary (multi-caret) selection display ranges of `n` once per node.
#[inline]
pub(crate) fn index_secondary_selected_ink(n: &Node) -> FlatByteMap<()> {
    let Some(inp) = n.input.as_deref() else { return FlatByteMap::Empty };
    let e = &inp.edit;
    if !e.has_extra_carets() || e.preedit().is_some() {
        return FlatByteMap::Empty;
    }
    FlatByteMap::from_last_wins(e.secondary_carets().filter_map(|(sa, sf, _)| {
        if sa == sf { return None; }
        let (da, db) = e.display_selection_range(sa.min(sf), sa.max(sf));
        (da < db).then_some((da, db, ()))
    }))
}

/// Whether `cbyte` falls in primary selection `(a, b)` or pre-indexed `secondary` selections.
#[inline]
pub(crate) fn byte_in_selected_ink_indexed((a, b): (usize, usize), secondary: &FlatByteMap<()>, cbyte: usize) -> bool {
    (a..b).contains(&cbyte) || secondary.contains(cbyte)
}

impl PaintContentTextFieldCoreExt for RuntimeCore {
    fn field_shown_bytes(flow: crate::text::TextFlow<'_>, shown: [f32; 2], origin_y: f32, tk: f32) -> Option<(usize, usize)> {
        // The bytes of the paragraphs the clip shows, which a long draft's selection and
        // spelling marks are drawn in; the newline after the last one included.
        let (top, bottom) = if tk > 1e-4 { ((shown[0] - origin_y) / tk, (shown[1] - origin_y) / tk) } else { (f32::NEG_INFINITY, f32::INFINITY) };
        match flow {
            crate::text::TextFlow::Custom(c) => c.visible_byte_range(top, bottom),
            _ => flow.pieces_in(top, bottom).fold(None, |acc: Option<(usize, usize)>, p| {
                let end = p.end.saturating_add(1);
                Some(acc.map_or((p.start, end), |(lo, hi)| (lo.min(p.start), hi.max(end))))
            }),
        }
    }

    fn field_departing(&self, i: usize, now: f64) -> bool {
        let n = self.tree.node(i);
        self.motion.flights().iter().any(|f| f.departs(&n.path, n.key.as_deref()) && f.alphas(f.destination, now, self.reduced_motion).0 > 0.0)
    }

    #[allow(clippy::too_many_arguments)]
    fn placeholder_x_and_clip(
        spec_align: Align, own: bool, node_flow: crate::el::Flow, pl_flow: crate::el::Flow, wrapped: bool,
        pl_indent: f32, pl_w: f32, ins: [f32; 4], x0: f32, x1: f32, off_x: f32, single_line: bool, clip: [f32; 4],
    ) -> (f32, [f32; 4]) {
        let pad_shift = if own && pl_flow != node_flow { ins[2] - ins[0] } else { 0.0 };
        let (px0, px1) = (x0 - off_x + pad_shift, x1 - off_x + pad_shift);
        // Wrapped lines align inside `wrap`; unwrapped lines align between `px0` and `px1`
        // just as `text_x` positions entered text.
        let pl_x = match (pl_flow, wrapped) {
            (crate::el::Flow::Ltr, true) => px0 + pl_indent,
            (crate::el::Flow::Rtl, true) => px0,
            (_, false) => {
                let (ix0, ix1) = match pl_flow {
                    crate::el::Flow::Ltr => (px0 + pl_indent, px1),
                    crate::el::Flow::Rtl => (px0, px1 - pl_indent),
                };
                let w = text_width(pl_w);
                match (spec_align, pl_flow) {
                    (Align::Start, crate::el::Flow::Ltr) | (Align::End, crate::el::Flow::Rtl) => ix0,
                    (Align::Center, _) => ix0 + (ix1 - ix0 - w) * 0.5,
                    (Align::End, crate::el::Flow::Ltr) | (Align::Start, crate::el::Flow::Rtl) => ix1 - w,
                }
            }
        };
        let pl_clip = if single_line && (pl_x + off_x < x0 || pl_x + off_x + pl_w > x1) {
            [clip[0].max(x0), clip[1], clip[2].min(x1), clip[3]]
        } else {
            clip
        };
        (pl_x, pl_clip)
    }

    #[allow(clippy::too_many_arguments)]
    fn caret_rect_for_flow(
        flow: crate::text::TextFlow<'_>, spec: &crate::el::TextSpec, byte: usize, affinity: crate::text::Affinity,
        style: Option<crate::CaretStyle>, origin: [f32; 2], r0: f32, tk: f32, s: f32, gliding: bool,
    ) -> [f32; 4] {
        let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
        let bb = flow.caret(byte, affinity, width_pt * s);
        let line_h = if bb.y1 > bb.y0 { bb.y1 - bb.y0 } else { spec.style.line_px() * s };
        let glide_x = gliding.then(|| pixel_snap::text_glide(r0));
        super::caret_shape::shaped_caret_rect(flow, spec.content_str(), byte, spec.style.size, origin[0], origin[1], bb.x0, bb.y0, line_h, tk, s, glide_x, style)
    }

    /// Walks focused field primary/secondary selections and secondary carets for node `n`, invoking
    /// `emit_range(flow, highlight, sa, sb)` for each visible selection range and pushing secondary
    /// carets into `extra_carets`. Zero heap allocations.
    #[allow(clippy::too_many_arguments)]
    fn collect_field_selections_and_carets(
        n: &Node, shown_bytes: Option<(usize, usize)>, origin: [f32; 2], r0: f32, tk: f32, s: f32,
        gliding: bool, window_focused: bool, input_caret: Option<[f32; 4]>,
        active_caret: &mut Option<[f32; 4]>, extra_carets: &mut Vec<[f32; 4]>,
        mut emit_range: impl FnMut(crate::text::TextFlow<'_>, Color, usize, usize),
    ) -> Option<(usize, usize, Color)> {
        let (Some(spec), Some(laid), Some(inp)) = (&n.text(), &n.text_layout(), &n.input) else { return None };
        let flow = laid.view();
        let e = &inp.edit;
        let (a, b) = e.range();
        let (highlight, ink) = inp.selection_style.map_or((inp.selection, None), |st| st.pick(window_focused));
        let mut selected_ink = None;
        if a != b && e.preedit().is_none() {
            let (da, db) = e.display_selection_range(a, b);
            // An inactive window paints a field's selection in its inactive pair, as a browser does.
            if let Some((shown_a, shown_b)) = shown_bytes {
                let (sa, sb) = (da.max(shown_a), db.min(shown_b));
                if sa < sb { emit_range(flow, highlight, sa, sb); }
            }
            selected_ink = ink.map(|c| (da, db, c));
        }
        // A range selection hides the caret, as a browser's field and a native one do.
        if a == b || e.is_composing() { *active_caret = input_caret; }
        if e.has_extra_carets() && e.preedit().is_none() {
            for (sa, sf, aff) in e.secondary_carets() {
                if sa != sf {
                    if let Some((shown_a, shown_b)) = shown_bytes {
                        let (da, db) = e.display_selection_range(sa.min(sf), sa.max(sf));
                        let (ca, cb) = (da.max(shown_a), db.min(shown_b));
                        if ca < cb { emit_range(flow, highlight, ca, cb); }
                    }
                    if selected_ink.is_none() && let Some(c) = ink {
                        selected_ink = Some((0, 0, c));
                    }
                } else if input_caret.is_some() {
                    let byte = e.display_index(sf).min(spec.display_str(Some(inp)).len());
                    extra_carets.push(super::caret_shape::caret_rect_for_content(flow, spec, spec.display_str(Some(inp)), byte, aff, inp.caret_style, origin, r0, tk, s, gliding));
                }
            }
        }
        selected_ink
    }

    /// Whether display byte `cbyte` falls inside primary selection `(a, b)` or any non-empty
    /// secondary (multi-caret) selection of `n`. Zero heap allocations.
    #[inline]
    fn byte_in_selected_ink(n: &Node, (a, b): (usize, usize), cbyte: usize) -> bool {
        if (a..b).contains(&cbyte) {
            return true;
        }
        let Some(inp) = n.input.as_deref() else { return false };
        let e = &inp.edit;
        e.has_extra_carets()
            && e.preedit().is_none()
            && e.secondary_carets().any(|(sa, sf, _)| {
                if sa == sf {
                    return false;
                }
                let (da, db) = e.display_selection_range(sa.min(sf), sa.max(sf));
                (da..db).contains(&cbyte)
            })
    }

    fn field_misspelled_ranges(
        &mut self, i: usize, read_only: bool, departing: bool, shown_bytes: Option<(usize, usize)>,
    ) -> Option<(std::rc::Rc<[(usize, usize)]>, Option<usize>, usize, usize)> {
        let (shown_a, shown_b) = shown_bytes?;
        let n = self.tree.node(i);
        let inp = n.input.as_ref()?;
        let e = &inp.edit;
        if !inp.spellcheck || e.is_secure() || self.tree.node_is_secure(i) || read_only || e.preedit().is_some() || departing { return None; }
        // Windows, Linux and the web check word by word, so the paragraphs shown are
        // checked alone: a 20,000-line draft hashes and walks only what's on screen.
        // macOS finds each text's language from the whole of it.
        let (shown_disp_a, shown_disp_b) = n
            .elided
            .map_or((shown_a, shown_b), |el| el.content_span(shown_a, shown_b));
        let (from, to) = if e.has_display_transforms() {
            (e.model_index_start(shown_disp_a).min(e.text.len()), e.model_index(shown_disp_b).min(e.text.len()))
        } else {
            (shown_disp_a.min(e.text.len()), shown_disp_b.min(e.text.len()))
        };
        let slice = e.text.get(from..to);
        let found: std::rc::Rc<[(usize, usize)]> = if inp.is_spellcheck_slice_fully_skipped(from, to) {
            std::rc::Rc::from([])
        } else {
            let raw: std::rc::Rc<[(usize, usize)]> = if cfg!(any(target_os = "windows", all(any(target_os = "linux", target_arch = "wasm32"), feature = "hunspell")))
                && (from > 0 || to < e.text.len())
                && let Some(sub) = slice
            {
                crate::spell::misspelled(sub, Some(self.frame.live.waker()))
                    .iter()
                    .map(|&(a, b)| (a + from, b + from))
                    .collect()
            } else {
                crate::spell::misspelled(&e.text, Some(self.frame.live.waker()))
            };
            if !inp.spellcheck_skip.is_empty() || !e.is_plain() {
                raw.iter()
                    .copied()
                    .filter(|&(a, b)| !inp.is_spellcheck_skipped(a, b))
                    .collect()
            } else {
                raw
            }
        };
        // The word typing left the caret in waits unmarked until the pause ends (`spell::pause`).
        // Typing shows in the paragraphs shown, the caret's among them.
        let watched = slice.unwrap_or(e.text.as_str());
        let caret = if e.focused { crate::spell::pause::observe(&mut self.edit.spell_watch, &n.path, watched, e.range(), self.clock) } else { None };
        Some((found, caret, shown_a, shown_b))
    }

    #[inline]
    fn caret_rect_in_clip(rect: [f32; 4], clip: [f32; 4]) -> bool {
        rect[2] > 0.0 && rect[3] > 0.0 && rect[0] + rect[2] > clip[0] && rect[0] < clip[2] && rect[1] + rect[3] > clip[1] && rect[1] < clip[3]
    }

    fn resolve_caret_paint_in_clip(
        &mut self,
        i: usize,
        color: Color,
    ) -> Option<(Color, f32, Option<crate::CaretStyle>)> {
        if self.edit.text_drag.drop_caret_for(&self.tree.node(i).path).is_some() {
            let inp = self.tree.node(i).input.as_ref()?;
            let c = if inp.caret_inked { inp.caret } else { color };
            return Some((c, 1.0, inp.caret_style));
        }
        let (c, target, allow_blink, style) = {
            let n = self.tree.node(i);
            let spec = n.text()?;
            match &n.input {
                Some(inp) => (
                    if inp.caret_inked { inp.caret } else { color },
                    crate::runtime::selection::blink::CaretFingerprint::for_input(n.id, &inp.edit),
                    inp.caret_blink && !inp.edit.is_composing(),
                    inp.caret_style,
                ),
                None => {
                    let (byte, aff) = self.caret_browse_collapsed_on(i).unwrap_or((0, crate::text::Affinity::Downstream));
                    (
                        spec.cold.caret.unwrap_or(color),
                        crate::runtime::selection::blink::CaretFingerprint::for_browse(n.id, byte, aff),
                        !spec.flags.has(crate::el::TextFlags::NO_CARET_BLINK),
                        spec.cold.caret_style,
                    )
                }
            }
        };
        // A launched message can pass through its empty editor. Fade the
        // caret back with the hint, without delaying typing, IME or a drop.
        let n = self.tree.node(i);
        let c = if n.input.as_ref().is_some_and(|inp| inp.edit.text.is_empty() && !inp.edit.is_composing()) {
            c.alpha(c.a * self.motion.launches().placeholder_alpha(n.id, self.t, self.reduced_motion))
        } else {
            c
        };
        let blink_alpha = self.caret_blink_alpha(target, allow_blink, style.and_then(|st| st.pulse));
        Some((c, blink_alpha, style))
    }

    fn resolve_caret_paint(&mut self, i: usize, color: Color, clip: [f32; 4], caret: Option<[f32; 4]>) -> Option<(Color, f32, Option<crate::CaretStyle>)> {
        if caret.is_none() && self.paint.extra_carets_scratch.is_empty() { return None; }
        let any_in_clip = caret.is_some_and(|r| Self::caret_rect_in_clip(r, clip))
            || self.paint.extra_carets_scratch.iter().copied().any(|r| Self::caret_rect_in_clip(r, clip));
        if !any_in_clip { self.paint.extra_carets_scratch.clear(); return None; }
        let res = self.resolve_caret_paint_in_clip(i, color);
        if res.is_none() { self.paint.extra_carets_scratch.clear(); }
        res
    }

    fn paint_text_field_impl(&mut self, leaf: &mut TextLeaf) {
        self.paint.extra_carets_scratch.clear();
        let TextLeaf {
            i, s, srgb, now, r, o, color, tk, raster, scale_motion, gliding, ins, x0, x1, y0, y1, origin, rest_origin, glide, off, clip, fade, shown, input_caret, ..
        } = *leaf;
        let (node_id, need_placeholder, focused, need_sel_shown, may_spellcheck) = {
            let n = self.tree.node(i);
            let (Some(_), Some(laid), Some(inp)) = (&n.text(), &n.text_layout(), &n.input) else {
                return;
            };
            let flow = laid.view();
            let e = &inp.edit;
            let need_placeholder = !matches!(flow, crate::text::TextFlow::Custom(_))
                && e.text.is_empty()
                && e.preedit().is_none()
                && !inp.placeholder.is_empty();
            let (a, b) = e.range();
            let need_sel_shown = e.preedit().is_none()
                && (a != b || (e.has_extra_carets() && e.secondary_carets().any(|(sa, sf, _)| sa != sf)));
            let may_spellcheck = inp.spellcheck && !e.is_secure() && e.preedit().is_none();
            (n.id, need_placeholder, e.focused, need_sel_shown, may_spellcheck)
        };
        let show_selection = !focused && need_sel_shown && self.input_shows_selection(i);
        let draw_selection = focused || show_selection;
        let has_drop_caret = self.edit.text_drag.drop_caret().is_some();
        if !need_placeholder && !draw_selection && !has_drop_caret && !may_spellcheck {
            return;
        }
        let departing = !self.motion.flights().is_empty() && self.field_departing(i, now);
        if departing {
            return;
        }
        let mut shown_bytes_cache: Option<Option<(usize, usize)>> = None;
        if need_placeholder {
            let pl_alpha = self.motion.launches().placeholder_alpha(node_id, self.t, self.reduced_motion);
            if pl_alpha > 0.001 {
                let n = self.tree.node(i);
                let (Some(spec), Some(inp)) = (&n.text(), &n.input) else {
                    return;
                };
                let e = &inp.edit;
                let pl_indent = crate::runtime::commit::text_layout::placeholder_indent(spec, s) * tk;
                // A one-line or unwrapped field's placeholder stays on its line, cut by the field's
                // clip, as its text does; a wrapped multi-line field's wraps at its width with the
                // same line alignment as entered text.
                let wraps = crate::runtime::commit::text_layout::placeholder_wraps(spec, inp);
                let wrap = wraps.then(|| (x1 - x0 - pl_indent).max(0.0) / tk.max(1e-4) + FIT_SLACK);
                let own = !inp.single_line && spec.by_paragraph_for(spec.display_str(Some(inp)), true);
                let pl_style = inp.placeholder_style.unwrap_or(spec.style);
                let pl = if e.is_secure() || spec.redacted || self.tree.node_is_secure(i) {
                    crate::runtime::commit::text_layout::layout_secure_placeholder(
                        &mut self.text,
                        inp,
                        spec,
                        pl_style,
                        s,
                        wrap,
                        wraps,
                    )
                } else {
                    let options = crate::runtime::commit::text_layout::placeholder_options(spec, inp, wraps);
                    self.text.layout_rich_with(&inp.placeholder, &[], pl_style, s, wrap, options)
                };
                let pl_flow = crate::el::Flow::of_layout(&pl);
                let pl_w = pl.full_width() * tk;
                let (pl_x, pl_clip) = Self::placeholder_x_and_clip(
                    spec.align, own, n.flow(), pl_flow, wrap.is_some(), pl_indent, pl_w, ins, x0, x1, off[0], inp.single_line, clip,
                );
                let pl_h = crate::text::spec_height_with_mode(&pl, pl_style, s, spec.exact_lines, spec.cold.line_height_mode) * tk;
                let pl_vgap = crate::runtime::commit::text_layout::placeholder_vgap(spec, s) * tk;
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
        }
        if draw_selection {
            let window_focused = focused && self.caret_window_focused();
            let n = self.tree.node(i);
            let (Some(laid), Some(inp)) = (&n.text_layout(), &n.input) else {
                return;
            };
            let flow = laid.view();
            let e = &inp.edit;
            let shown_bytes = if need_sel_shown {
                *shown_bytes_cache.get_or_insert_with(|| Self::field_shown_bytes(flow, shown, origin[1], tk))
            } else {
                None
            };
            let (instances, sel_rects, extra_carets) = (
                &mut self.instances,
                &mut self.paint.selection_rect_indices,
                &mut self.paint.extra_carets_scratch,
            );
            let sel_radius = crate::SelectionStyle::radius_of(inp.selection_style);
            if let Some((da, db, c)) = Self::collect_field_selections_and_carets(
                n, shown_bytes, origin, r[0], tk, s, gliding, window_focused,
                if focused { input_caret } else { None },
                &mut leaf.caret, extra_carets,
                |flow, highlight, sa, sb| {
                    selectable::push_field_selection(
                        instances, sel_rects, flow, sa, sb, origin, tk, premul(highlight, o, srgb), s, sel_radius, clip, fade,
                    );
                },
            ) {
                leaf.selected_ink = Some((da, db, premul(c, o, srgb)));
            }
            // The composition's underline: thin under what's composed, thick under the
            // clause being converted, each clause a point short at both ends so clauses
            // read apart, as Chromium draws them (`CompositionMarkerPainter`).
            if focused && e.preedit().is_some() {
                let pa = e.display_preedit_start();
                let is_custom = matches!(flow, crate::text::TextFlow::Custom(_));
                for clause in e.preedit_clauses() {
                    let (a, b, thick) = (pa + clause.range().start, pa + clause.range().end, if clause.is_target() { 2.0 } else { 1.0 });
                    for (bb, _) in flow.range_boxes(a, b, false) {
                        let (x0, x1) = (origin[0] + bb.x0 * tk, origin[0] + bb.x1 * tk);
                        let inset = if !is_custom && x1 - x0 > 4.0 * s { s } else { 0.0 };
                        let h = thick * s;
                        let rect = [x0 + inset, origin[1] + bb.y1 * tk - h, (x1 - x0 - 2.0 * inset).max(0.0), h];
                        if rect[2] > 0.0 {
                            self.instances.push(rect_inst(rect, premul(color, o, srgb), 0.0, clip, fade));
                        }
                    }
                }
            }
        }
        if has_drop_caret {
            let n = self.tree.node(i);
            if let Some((byte, side)) = self.edit.text_drag.drop_caret_for(&n.path)
                && let (Some(spec), Some(laid), Some(inp)) = (&n.text(), &n.text_layout(), &n.input)
            {
                let flow = laid.view();
                let e = &inp.edit;
                let content = spec.display_str(Some(inp));
                let display_byte = e.display_index(byte).min(content.len());
                leaf.caret = Some(super::caret_shape::caret_rect_for_content(
                    flow, spec, content, display_byte, side, inp.caret_style, origin, r[0], tk, s, gliding,
                ));
            }
        }
        // Misspelled words (`El::spellcheck`), but the one the caret is typing.
        if may_spellcheck && !self.tree.node_is_secure(i) && !self.is_node_read_only(i) {
            let shown_bytes = *shown_bytes_cache.get_or_insert_with(|| {
                let flow = self.tree.node(i).text_layout().expect("checked above").view();
                Self::field_shown_bytes(flow, shown, origin[1], tk)
            });
            if let Some((found, caret, shown_a, shown_b)) = self.field_misspelled_ranges(i, false, false, shown_bytes) {
                let n = self.tree.node(i);
                let (Some(laid), Some(inp)) = (&n.text_layout(), &n.input) else { return };
                let (flow, e) = (laid.view(), &inp.edit);
                let color = premul(SPELLING, o, srgb);
                for &(a, b) in found.iter().filter(|&&(a, b)| caret.is_none_or(|c| c < a || c > b)) {
                    let (da, db) = e.display_selection_range(a, b);
                    let parts = n.elided.map_or([Some((da, db)), None], |el| el.visible_parts(da, db));
                    for (pa, pb) in parts.into_iter().flatten() {
                        if pa >= pb || pb < shown_a || pa > shown_b {
                            continue;
                        }
                        for (bb, baseline) in flow.range_boxes(pa, pb, false) {
                            // Its top a point under the baseline, as Chromium's.
                            let top = origin[1] + (baseline + s) * tk;
                            let (x0, x1) = (origin[0] + bb.x0 * tk, origin[0] + bb.x1 * tk);
                            push_spelling_marker(&mut self.instances, x0, x1, top, s * tk, color, clip, fade);
                        }
                    }
                }
            }
        }
    }

    fn paint_selectable_text_impl(&mut self, leaf: &mut TextLeaf, sel_ranges: &[(usize, usize, usize)], mark_ranges: &[(usize, usize, usize)]) {
        self.paint_selectable_text_inner(leaf, super::super::SelRanges::Unsorted(sel_ranges), mark_ranges);
    }

    fn paint_highlight_carets(&mut self, leaf: &TextLeaf) {
        let &TextLeaf { i, s, tk, o, srgb, r, origin, gliding, clip, fade, .. } = leaf;
        if o <= 0.0 {
            return;
        }
        let n = self.tree.node(i);
        let (Some(spec), Some(laid)) = (n.text_spec(), n.text_layout()) else {
            return;
        };
        if !spec.cold.highlights.iter().any(crate::text::TextHighlight::is_caret) {
            return;
        }
        let flow = laid.view();
        let content = spec.display_str(n.input.as_deref());
        let content_len = content.len();
        for h in &spec.cold.highlights {
            if !h.is_caret() || h.bg.a <= 0.0 {
                continue;
            }
            let clamped = content.floor_char_boundary((h.start as usize).min(content_len));
            let Some(drawn_byte) = n.elided.map_or(Some(clamped), |e| e.caret_byte(clamped, content_len)) else {
                continue;
            };
            let style = helpers::highlight_caret_style(h);
            let rect = super::caret_shape::caret_rect_for_content(
                flow,
                spec,
                content,
                drawn_byte,
                h.caret_affinity(),
                Some(style),
                origin,
                r[0],
                tk,
                s,
                gliding,
            );
            if Self::caret_rect_in_clip(rect, clip) {
                let cc = premul(h.bg, o, srgb);
                if cc[3] > 0.0 {
                    let radius = helpers::caret_radius_px(rect, tk, s, Some(style));
                    self.instances.push(rect_inst(rect, cc, radius, clip, fade));
                }
            }
        }
    }

    fn paint_text_carets(&mut self, leaf: &TextLeaf) {
        self.paint_highlight_carets(leaf);
        let &TextLeaf { i, s, tk, o, srgb, color, clip, fade, loop_vis, caret, ca_caret_eligible, caret_mark, .. } = leaf;
        let Some((c, blink_alpha, style)) = self.resolve_caret_paint(i, color, clip, caret) else {
            return;
        };
        if blink_alpha <= 0.0 && !loop_vis {
            self.paint.extra_carets_scratch.clear();
            return;
        }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        if ca_caret_eligible
            && !self.paint.spatial.has_open()
            && loop_vis
            && self.edit.text_drag.drop_caret().is_none()
            && c.a.is_finite()
            && c.a * o > 0.0
            && let Some((target, started)) = self.edit.caret_blink.hard_state()
            && let Some(timing) = self.host.system_caret_blink
        {
            let (on_secs, off_secs) = timing.as_secs_pair();
            let node_ok = {
                let n = self.tree.node(i);
                n.id == target.node
                    && n.input.as_ref().is_some_and(|inp| !inp.edit.is_composing() && inp.edit.anchor == inp.edit.focus)
                    && self.motion.launches().placeholder_alpha(n.id, self.t, self.reduced_motion) >= 1.0 - 1e-4
            };
            if node_ok
                && on_secs.is_finite()
                && off_secs.is_finite()
                && on_secs > 0.0
                && off_secs > 0.0
                && (on_secs + off_secs).is_finite()
                && started.is_finite()
                && self.clock.is_finite()
                && self.clock < started + crate::runtime::selection::blink::idle_timeout_secs()
            {
                let vp = [0.0, 0.0, self.viewport.0 * s, self.viewport.1 * s];
                let clip_vp = intersect(clip, vp);
                let after_instance = self.instances.len();
                let mut ordinal = 0u16;
                let mut pushed = false;
                let ca_seq = self.paint.next_ca_seq();
                let mut push_ca = |cands: &mut Vec<crate::runtime::paint::state::CaCaretCandidate>, rect: [f32; 4]| {
                    if !Self::caret_rect_in_clip(rect, clip) { return; }
                    let vis = intersect([rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]], clip_vp);
                    if vis[2] <= vis[0] || vis[3] <= vis[1] { return; }
                    let radius = helpers::caret_radius_px(rect, tk, s, style);
                    cands.push(crate::runtime::paint::state::CaCaretCandidate {
                        node: i, id: target.node, ca_seq, ordinal, after_instance,
                        rect, visible_edges: vis, clip, fade, color: c, opacity: o, radius,
                        srgb, mark: caret_mark, blink_alpha, started, on_secs, off_secs,
                        target, timing, loop_vis,
                    });
                    ordinal = ordinal.saturating_add(1);
                    pushed = true;
                };
                if let Some(rect) = caret { push_ca(&mut self.paint.ca_caret_candidates, rect); }
                for idx in 0..self.paint.extra_carets_scratch.len() {
                    let rect = self.paint.extra_carets_scratch[idx];
                    push_ca(&mut self.paint.ca_caret_candidates, rect);
                }
                self.paint.extra_carets_scratch.clear();
                if pushed { return; }
            }
        }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        let _ = (ca_caret_eligible, caret_mark);
        let cc = if blink_alpha <= 0.0 {
            [0.0; 4]
        } else {
            premul(c, o * blink_alpha, srgb)
        };
        let emitted_start = self.instances.len();
        let push = |instances: &mut Vec<Instance>, rect: [f32; 4]| {
            if Self::caret_rect_in_clip(rect, clip) {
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
        let emitted_end = self.instances.len();
        if emitted_end > emitted_start
            && (self.edit.caret_blink.hard_state().is_some() || self.edit.caret_blink.is_pulsing())
        {
            self.paint.gpu_caret_blink = true;
        }
        if loop_vis && emitted_end > emitted_start {
            let slot = if let Some((target, started, period)) = self.edit.caret_blink.pulsing_state() {
                Some((
                    target,
                    crate::runtime::paint::keep::cycle::CaretSlotMode::Pulse { started, period },
                ))
            } else if let (Some((target, started)), Some(timing)) =
                (self.edit.caret_blink.hard_state(), self.host.system_caret_blink)
            {
                Some((
                    target,
                    crate::runtime::paint::keep::cycle::CaretSlotMode::Hard { started, timing },
                ))
            } else {
                None
            };
            if let Some((target, mode)) = slot {
                self.maybe_record_caret_pulse_slot(
                    i,
                    emitted_start..emitted_end,
                    target,
                    mode,
                    c,
                    o,
                    srgb,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn maybe_record_caret_pulse_slot(
        &mut self,
        i: usize,
        inst_range: std::ops::Range<usize>,
        target: crate::runtime::selection::blink::CaretFingerprint,
        mode: crate::runtime::paint::keep::cycle::CaretSlotMode,
        ink: Color,
        opacity: f32,
        srgb: bool,
    ) {
        if self.paint.is_snapshot()
            || self.edit.text_drag.drop_caret().is_some()
            || self.paint.keep.or_init().cycles.open.is_some()
            || self.paint.keep.or_init().cycles.has_open_cycle()
            || !opacity.is_finite()
            || opacity <= 0.0
        {
            return;
        }
        let n = self.tree.node(i);
        if n.id != target.node {
            return;
        }
        let in_cache = (self.tree.has_cache
            && self.paint.cache_inside_scratch.get(i).copied().unwrap_or(true))
            || n.vis_flags.cache()
            || n.parent().is_some_and(|p| self.paint.inh_scratch[p].in_cache());
        if in_cache
            || n.looping.is_some()
            || !n.live.is_empty()
            || self.scene.store().is_animating(n.id, rune_motion::prop::OPACITY)
        {
            return;
        }
        if let Some(inp) = &n.input
            && (inp.edit.is_composing() || inp.edit.anchor != inp.edit.focus)
        {
            return;
        }
        if self.paint.keep.or_init().cycles.caret_pulse.is_some() {
            self.paint.keep.or_insert().cycles.caret_pulse = None;
            return;
        }
        let rects = inst_range.map(|at| (at, self.instances[at].rect)).collect();
        self.paint.keep.or_insert().cycles.caret_pulse = Some(crate::runtime::paint::keep::cycle::CaretPulseSlot {
            node: i,
            node_id: n.id,
            target,
            mode,
            ink,
            opacity,
            srgb,
            fold_scale: 1.0,
            rects,
            invalidated_keep: false,
        });
    }
}

pub(crate) fn paint_selectable_text_sorted_impl(core: &mut RuntimeCore, leaf: &mut TextLeaf, sel_ranges: crate::runtime::selectable::SortedSelectionRanges<'_>, mark_ranges: &[(usize, usize, usize)]) {
    core.paint_selectable_text_inner(leaf, super::super::SelRanges::Sorted(sel_ranges), mark_ranges);
}
trait PaintSelectableTextInner { fn paint_selectable_text_inner(&mut self, leaf: &mut TextLeaf, sel_ranges: super::super::SelRanges<'_>, mark_ranges: &[(usize, usize, usize)]); }
impl PaintSelectableTextInner for RuntimeCore {
    fn paint_selectable_text_inner(&mut self, leaf: &mut TextLeaf, sel_ranges: super::super::SelRanges<'_>, mark_ranges: &[(usize, usize, usize)]) {
        let TextLeaf { i, text_start, s, srgb, r, o, tk, gliding, origin: base_origin, clip, fade, text_fades, .. } = *leaf;
        let browse = if sel_ranges.is_empty() { self.caret_browse_collapsed_on(i) } else { None };
        let n = self.tree.node(i);
        let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout()) else { return };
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
            text_marks::push_mark(
                &mut self.instances,
                &mut self.paint.selection_rect_indices,
                flow,
                spec.display_str(n.input.as_deref()),
                (a, b),
                map,
                base_origin,
                tk,
                fill,
                clip,
                fade,
            );
        }
        if let Some((a, b)) = sel_ranges.range_in(i) {
            let (a, b) = n.elided.map_or((a, b), |e| e.range(a, b));
            // `::selection` with a colour recolours the selected glyphs, as a field's does.
            let (highlight, ink) = spec
                .cold
                .selection_style
                .map_or((spec.cold.selection, None), |st| st.pick(self.caret_window_focused()));
            selectable::push_selection(
                &mut self.instances,
                &mut self.paint.selection_rect_indices,
                flow,
                a,
                b,
                base_origin,
                tk,
                premul(highlight, o, srgb),
                s,
                crate::SelectionStyle::radius_of(spec.cold.selection_style),
                clip,
                fade,
                if text_fades { text_start } else { 0 },
            );
            if let Some(c) = ink {
                leaf.selected_ink = Some((a, b, premul(c, o, srgb)));
            }
        } else if let Some((byte, affinity)) = browse {
            let drawn_byte = n.elided.map_or(byte, |e| e.range(byte, byte).0);
            leaf.caret = Some(Self::caret_rect_for_flow(
                flow, spec, drawn_byte, affinity, spec.cold.caret_style, base_origin, r[0], tk, s, gliding,
            ));
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintContentTextFieldCoreExt {
    fn field_shown_bytes(flow: crate::text::TextFlow<'_>, shown: [f32; 2], origin_y: f32, tk: f32) -> Option<(usize, usize)>;
    fn field_departing(&self, i: usize, now: f64) -> bool;
    fn placeholder_x_and_clip(spec_align: Align, own: bool, node_flow: crate::el::Flow, pl_flow: crate::el::Flow, wrapped: bool, pl_indent: f32, pl_w: f32, ins: [f32; 4], x0: f32, x1: f32, off_x: f32, single_line: bool, clip: [f32; 4]) -> (f32, [f32; 4]);
    fn caret_rect_for_flow(flow: crate::text::TextFlow<'_>, spec: &crate::el::TextSpec, byte: usize, affinity: crate::text::Affinity, style: Option<crate::CaretStyle>, origin: [f32; 2], r0: f32, tk: f32, s: f32, gliding: bool) -> [f32; 4];
    fn collect_field_selections_and_carets(n: &Node, shown_bytes: Option<(usize, usize)>, origin: [f32; 2], r0: f32, tk: f32, s: f32, gliding: bool, window_focused: bool, input_caret: Option<[f32; 4]>, active_caret: &mut Option<[f32; 4]>, extra_carets: &mut Vec<[f32; 4]>, emit_range: impl FnMut(crate::text::TextFlow<'_>, Color, usize, usize)) -> Option<(usize, usize, Color)>;
    fn byte_in_selected_ink(n: &Node, arg0: (usize, usize), cbyte: usize) -> bool;
    fn field_misspelled_ranges(&mut self, i: usize, read_only: bool, departing: bool, shown_bytes: Option<(usize, usize)>) -> Option<(std::rc::Rc<[(usize, usize)]>, Option<usize>, usize, usize)>;
    fn caret_rect_in_clip(rect: [f32; 4], clip: [f32; 4]) -> bool;
    fn resolve_caret_paint_in_clip(&mut self, i: usize, color: Color) -> Option<(Color, f32, Option<crate::CaretStyle>)>;
    fn resolve_caret_paint(&mut self, i: usize, color: Color, clip: [f32; 4], caret: Option<[f32; 4]>) -> Option<(Color, f32, Option<crate::CaretStyle>)>;
    fn paint_text_field_impl(&mut self, leaf: &mut TextLeaf);
    fn paint_selectable_text_impl(&mut self, leaf: &mut TextLeaf, sel_ranges: &[(usize, usize, usize)], mark_ranges: &[(usize, usize, usize)]);
    fn paint_highlight_carets(&mut self, leaf: &TextLeaf);
    fn paint_text_carets(&mut self, leaf: &TextLeaf);
    fn maybe_record_caret_pulse_slot(&mut self, i: usize, inst_range: std::ops::Range<usize>, target: crate::runtime::selection::blink::CaretFingerprint, mode: crate::runtime::paint::keep::cycle::CaretSlotMode, ink: Color, opacity: f32, srgb: bool);
}
