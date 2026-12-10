//! Text field placeholders, selections, composition underlines, spellcheck markers, read-only
//! selectable marks/selections, and carets for [`Runtime::frame_snapshot`].

use super::custom::emit_custom_runs;
use super::emit_layout_runs;
use super::super::*;
use super::super::super::*;

impl RuntimeCore {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn snapshot_text_field(
        &mut self,
        i: usize,
        key: &Option<Arc<str>>,
        r: [f32; 4],
        s: f32,
        inv_s: f32,
        now: f64,
        o: f32,
        color: Color,
        tk: f32,
        ins: [f32; 4],
        x0: f32,
        x1: f32,
        y0: f32,
        y1: f32,
        origin: [f32; 2],
        glide: [f32; 2],
        off: [f32; 2],
        clip: [f32; 4],
        shown: [f32; 2],
        input_caret: Option<[f32; 4]>,
        gliding: bool,
        read_only: bool,
        window_focused: bool,
        active_caret: &mut Option<[f32; 4]>,
        selected_ink: &mut Option<(usize, usize, Color)>,
    ) {
        let Some(inp_check) = self.tree.nodes[i].input.as_ref() else { return };
        let empty_for_pl = inp_check.edit.text.is_empty()
            && inp_check.edit.preedit().is_none()
            && !inp_check.placeholder.is_empty();
        let node_id = self.tree.nodes[i].id;
        let departing = {
            let n = &self.tree.nodes[i];
            self.motion.flights().iter().any(|f| {
                f.departs(&n.path, n.key.as_deref())
                    && f.alphas(f.destination, now, self.reduced_motion).0 > 0.0
            })
        };
        let pl_alpha = self.motion.launches().placeholder_alpha(node_id, self.t, self.reduced_motion);
        let is_custom = self.tree.nodes[i].text_layout().is_some_and(|l| l.custom().is_some());
        if empty_for_pl && !departing && pl_alpha > 0.001 {
            enum PlaceholderLayout {
                Custom(std::rc::Rc<crate::text::CustomTextLayout>),
                Parley(std::rc::Rc<parley::Layout<Ink>>),
            }
            let (
                pl_text,
                pl_style,
                pl_color,
                pl_wraps,
                pl_wrap,
                pl_options,
                pl_indent,
                pl_vgap,
                own,
                spec_align,
                spec_exact,
                spec_lhm,
                spec_max_lines,
                node_flow,
                single_line,
            ) = {
                let n = &self.tree.nodes[i];
                let (Some(spec), Some(inp)) = (&n.text(), &n.input) else { return };
                let pl_indent = crate::runtime::commit::text_layout::placeholder_indent(spec, s) * tk;
                let wraps = crate::runtime::commit::text_layout::placeholder_wraps(spec, inp);
                let wrap = wraps.then(|| (x1 - x0 - pl_indent).max(0.0) / tk.max(1e-4) + FIT_SLACK);
                let own = spec.by_paragraph_for(spec.display_str(Some(inp)), true);
                let options = crate::runtime::commit::text_layout::placeholder_options(spec, inp, wraps);
                let pl_vgap = crate::runtime::commit::text_layout::placeholder_vgap(spec, s) * tk;
                (
                    Arc::<str>::from(inp.placeholder.as_str()),
                    inp.placeholder_style.unwrap_or(spec.style),
                    inp.placeholder_color,
                    wraps,
                    wrap,
                    options,
                    pl_indent,
                    pl_vgap,
                    own,
                    spec.align,
                    spec.exact_lines,
                    spec.cold.line_height_mode,
                    spec.max_lines as usize,
                    n.flow,
                    inp.single_line,
                )
            };
            let custom_pl = if is_custom {
                self.tree.nodes[i].text().and_then(|spec| {
                    let mut pl_input = spec.as_text_input_for(&pl_text, s, false);
                    pl_input.style = pl_style;
                    pl_input.shape_key = None;
                    pl_input.redacted = false;
                    let tw = if pl_wraps {
                        let w_pt = ((x1 - x0 - pl_indent).max(0.0) / tk.max(1e-4)) * inv_s;
                        crate::text::TextWidth::AtMost(w_pt)
                    } else {
                        crate::text::TextWidth::MaxContent
                    };
                    let pw = if pl_wraps {
                        crate::runtime::commit::text_layout::plain_wrap(spec)
                    } else {
                        crate::text::PlainWrap::NoWrap
                    };
                    let align = if pl_wraps { line_alignment(spec) } else { parley::Alignment::Start };
                    match self.text.try_layout_custom(&pl_input, tw, pw, align, spec_exact, s) {
                        Some(TextLayout::Custom(c)) => Some(c),
                        _ => None,
                    }
                })
            } else {
                None
            };
            let pl_layout = match custom_pl {
                Some(c) => PlaceholderLayout::Custom(c),
                None => PlaceholderLayout::Parley(
                    self.text.layout_rich_with(&pl_text, &[], pl_style, s, pl_wrap, pl_options),
                ),
            };
            let (pl_flow, pl_w, pl_h, resolved_pl_family) = match &pl_layout {
                PlaceholderLayout::Custom(c) => (
                    crate::el::Flow::Ltr,
                    c.full_width * tk,
                    c.clamped_height(spec_max_lines, pl_style, s, spec_exact, spec_lhm) * tk,
                    None,
                ),
                PlaceholderLayout::Parley(pl) => (
                    crate::el::Flow::of_layout(pl),
                    pl.full_width() * tk,
                    crate::text::spec_height_with_mode(pl, pl_style, s, spec_exact, spec_lhm) * tk,
                    crate::text::resolved_family_of(&TextLayout::Single(pl.clone())),
                ),
            };
            let pad_shift = if own && pl_flow != node_flow { ins[2] - ins[0] } else { 0.0 };
            let (px0, px1) = (x0 - off[0] + pad_shift, x1 - off[0] + pad_shift);
            let pl_x = match (pl_flow, pl_wrap) {
                (crate::el::Flow::Ltr, Some(_)) => px0 + pl_indent,
                (crate::el::Flow::Rtl, Some(_)) => px0,
                (_, None) => {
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
            let pl_clip = if single_line && (pl_x + off[0] < x0 || pl_x + off[0] + pl_w > x1) {
                [clip[0].max(x0), clip[1], clip[2].min(x1), clip[3]]
            } else {
                clip
            };
            let spec_ref = self.tree.nodes[i].text().unwrap();
            let pl_origin = [pl_x + glide[0], text_y(spec_ref, y0 - off[1], y1 - off[1], pl_h) + pl_vgap + glide[1]];
            let pl_family: Arc<str> = Arc::from(
                resolved_pl_family
                    .or_else(|| self.text.resolved_family(pl_style.family))
                    .as_deref()
                    .unwrap_or(self.text.families().0),
            );
            if let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
                let extra_clip = pl_clip != clip && is_finite_clip(pl_clip);
                if extra_clip {
                    rec.push(PaintCommand::PushClip(RoundedBox {
                        rect: clip_edges_to_xywh_pt(pl_clip, rec.node_open_bounds_px, inv_s),
                        radii: [0.0; 4],
                    }));
                }
                let identity = |_: usize, c: Option<Color>| c;
                match &pl_layout {
                    PlaceholderLayout::Custom(c) => emit_custom_runs(
                        rec,
                        c,
                        spec_max_lines,
                        pl_origin,
                        tk,
                        inv_s,
                        pl_clip,
                        key,
                        &pl_text,
                        pl_style,
                        &pl_family,
                        pl_color,
                        o * pl_alpha,
                        false,
                        true,
                        &identity,
                    ),
                    PlaceholderLayout::Parley(pl) => emit_layout_runs(
                        rec,
                        pl,
                        0..pl.len(),
                        pl_origin,
                        tk,
                        inv_s,
                        pl_clip,
                        key,
                        &pl_text,
                        None,
                        pl_style,
                        &pl_family,
                        &pl_family,
                        &[],
                        pl_color,
                        o * pl_alpha,
                        false,
                        true,
                        &identity,
                    ),
                }
                if extra_clip {
                    rec.pop_one();
                }
            }
        }

        let n = &self.tree.nodes[i];
        let (Some(spec), Some(laid), Some(inp)) = (&n.text(), &n.text_layout(), &n.input) else { return };
        let flow = laid.view();
        let e = &inp.edit;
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

        if e.focused && !departing {
            let (a, b) = e.range();
            let (highlight, ink) = inp
                .selection_style
                .map_or((inp.selection, None), |st| st.pick(window_focused));
            let hl_color = scale_color_alpha(highlight, o);
            if a != b && e.preedit().is_none() {
                let (da, db) = e.display_selection_range(a, b);
                if let Some((shown_a, shown_b)) = shown_bytes {
                    let (sa, sb) = (da.max(shown_a), db.min(shown_b));
                    if sa < sb && hl_color.a > 0.0005
                        && let Some(rec) = self.paint.fast.snapshot.as_deref_mut()
                    {
                        for (bb, _) in flow.range_boxes(sa, sb, true) {
                            let rect = selection::text_marks::pixel_rect(origin, bb, tk);
                            if !selection::visibility::rect_in_clip(rect, clip) { continue; }
                            rec.push(PaintCommand::Fill {
                                key: key.clone(),
                                role: "selection",
                                shape: rounded_box_pt(rect, [2.0 * s * tk; 4], inv_s),
                                color: hl_color,
                            });
                        }
                    }
                }
                *selected_ink = ink.map(|c| (da, db, c));
            }
            if a == b || e.is_composing() {
                *active_caret = input_caret;
            }
            if e.has_extra_carets() && e.preedit().is_none() {
                for (sa, sf, aff) in e.secondary_carets() {
                    if sa != sf {
                        if let Some((shown_a, shown_b)) = shown_bytes {
                            let (da, db) = e.display_selection_range(sa.min(sf), sa.max(sf));
                            let (ca, cb) = (da.max(shown_a), db.min(shown_b));
                            if ca < cb && hl_color.a > 0.0005
                                && let Some(rec) = self.paint.fast.snapshot.as_deref_mut()
                            {
                                for (bb, _) in flow.range_boxes(ca, cb, true) {
                                    let rect = selection::text_marks::pixel_rect(origin, bb, tk);
                                    if !selection::visibility::rect_in_clip(rect, clip) { continue; }
                                    rec.push(PaintCommand::Fill {
                                        key: key.clone(),
                                        role: "selection",
                                        shape: rounded_box_pt(rect, [2.0 * s * tk; 4], inv_s),
                                        color: hl_color,
                                    });
                                }
                            }
                        }
                    } else if input_caret.is_some() {
                        let style = inp.caret_style;
                        let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
                        let bb = flow.caret(e.display_index(sf).min(spec.display_str(Some(inp)).len()), aff, width_pt * s);
                        let line_h = if bb.y1 > bb.y0 { (bb.y1 - bb.y0) as f32 } else { spec.style.line_px() * s };
                        let glide_x = gliding.then(|| pixel_snap::text_glide(r[0]));
                        self.paint.extra_carets_scratch.push(caret_pixel_rect(
                            origin[0], origin[1], bb.x0 as f32, bb.y0 as f32, line_h, tk, s, glide_x, style,
                        ));
                    }
                }
            }
            if e.preedit().is_some()
                && let Some(rec) = self.paint.fast.snapshot.as_deref_mut()
            {
                let comp_c = scale_color_alpha(color, o);
                let pa = e.display_preedit_start();
                for clause in e.preedit_clauses() {
                    let thick = if clause.is_target() { 2.0 } else { 1.0 };
                    for (bb, _) in flow.range_boxes(pa + clause.range().start, pa + clause.range().end, false) {
                        let (lx0, lx1) = (origin[0] + bb.x0 as f32 * tk, origin[0] + bb.x1 as f32 * tk);
                        let inset = if lx1 - lx0 > 4.0 * s { s } else { 0.0 };
                        let h = thick * s;
                        let rect = [lx0 + inset, origin[1] + bb.y1 as f32 * tk - h, (lx1 - lx0 - 2.0 * inset).max(0.0), h];
                        if rect[2] > 0.0 && comp_c.a > 0.0005 {
                            rec.push(PaintCommand::Fill {
                                key: key.clone(),
                                role: "composition",
                                shape: rounded_box_pt(rect, [0.0; 4], inv_s),
                                color: comp_c,
                            });
                        }
                    }
                }
            }
        }

        // Spellcheck markers (emit flat underline rect with `role: "spelling"`).
        if inp.spellcheck
            && !e.is_secure()
            && !read_only
            && e.preedit().is_none()
            && !departing
            && let Some((shown_a, shown_b)) = shown_bytes
        {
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
            let watched = slice.unwrap_or(e.text.as_str());
            let caret = if e.focused {
                crate::spell::pause::observe(&mut self.edit.spell_watch, &n.path, watched, e.range(), self.clock)
            } else {
                None
            };
            let sp_c = scale_color_alpha(SPELLING, o);
            if sp_c.a > 0.0005 && let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
                for &(a, b) in found.iter().filter(|&&(a, b)| caret.is_none_or(|c| c < a || c > b)) {
                    let (da, db) = e.display_selection_range(a, b);
                    if da >= db || db < shown_a || da > shown_b { continue; }
                    for (bb, baseline) in flow.range_boxes(da, db, false) {
                        let top = origin[1] + (baseline + s) * tk;
                        let (lx0, lx1) = (origin[0] + bb.x0 as f32 * tk, origin[0] + bb.x1 as f32 * tk);
                        let rect = [lx0, top, (lx1 - lx0).max(0.0), (s * tk).max(1.0)];
                        if rect[2] > 0.0 && selection::visibility::rect_in_clip(rect, clip) {
                            rec.push(PaintCommand::Fill {
                                key: key.clone(),
                                role: "spelling",
                                shape: rounded_box_pt(rect, [0.0; 4], inv_s),
                                color: sp_c,
                            });
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn snapshot_selectable_text(
        &mut self,
        i: usize,
        key: &Option<Arc<str>>,
        r: [f32; 4],
        s: f32,
        inv_s: f32,
        o: f32,
        tk: f32,
        gliding: bool,
        base_origin: [f32; 2],
        clip: [f32; 4],
        window_focused: bool,
        sel_ranges: &[(usize, usize, usize)],
        mark_ranges: &[(usize, usize, usize)],
        active_caret: &mut Option<[f32; 4]>,
        selected_ink: &mut Option<(usize, usize, Color)>,
    ) {
        let browse = if sel_ranges.is_empty() { self.caret_browse_collapsed_on(i) } else { None };
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout()) else { return };
        if !spec.selectable || n.input.is_some() {
            return;
        }
        let flow = laid.view();
        let mark_hl = scale_color_alpha(
            spec.cold.selection_style.map_or(spec.cold.selection, |st| st.pick(true).0),
            o,
        );
        if mark_hl.a > 0.0005 && let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
            for &(_, a, b) in mark_ranges.iter().filter(|m| m.0 == i) {
                let Some(marked) = spec.content.get(a..b) else { continue };
                let mut at = a;
                for line in marked.split_inclusive('\n') {
                    let trimmed = at + line.trim_end_matches(['\n', '\r']).len();
                    let (from, to) = n.elided.map_or((at, trimmed), |e| e.range(at, trimmed));
                    for (bb, _) in flow.range_boxes(from, to, false) {
                        let rect = selection::text_marks::pixel_rect(base_origin, bb, tk);
                        if selection::visibility::rect_in_clip(rect, clip) {
                            rec.push(PaintCommand::Fill {
                                key: key.clone(),
                                role: "highlight",
                                shape: rounded_box_pt(rect, [0.0; 4], inv_s),
                                color: mark_hl,
                            });
                        }
                    }
                    at += line.len();
                }
            }
        }
        if let Some((a, b)) = selection::selectable::range_in(sel_ranges, i) {
            let (a, b) = n.elided.map_or((a, b), |e| e.range(a, b));
            let (highlight, ink) = spec
                .cold
                .selection_style
                .map_or((spec.cold.selection, None), |st| st.pick(window_focused));
            let hl_color = scale_color_alpha(highlight, o);
            if hl_color.a > 0.0005 && let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
                for (bb, _) in flow.range_boxes(a, b, true) {
                    let rect = selection::text_marks::pixel_rect(base_origin, bb, tk);
                    if selection::visibility::rect_in_clip(rect, clip) {
                        rec.push(PaintCommand::Fill {
                            key: key.clone(),
                            role: "selection",
                            shape: rounded_box_pt(rect, [2.0 * s * tk; 4], inv_s),
                            color: hl_color,
                        });
                    }
                }
            }
            if let Some(c) = ink {
                *selected_ink = Some((a, b, c));
            }
        } else if let Some((byte, affinity)) = browse {
            let style = spec.cold.caret_style;
            let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
            let drawn_byte = n.elided.map_or(byte, |e| e.range(byte, byte).0);
            let bb = flow.caret(drawn_byte, affinity, width_pt * s);
            let line_h = if bb.y1 > bb.y0 { (bb.y1 - bb.y0) as f32 } else { spec.style.line_px() * s };
            let glide_x = gliding.then(|| pixel_snap::text_glide(r[0]));
            *active_caret = Some(caret_pixel_rect(
                base_origin[0], base_origin[1], bb.x0 as f32, bb.y0 as f32, line_h, tk, s, glide_x, style,
            ));
        }
    }

    pub(super) fn snapshot_text_carets(
        &mut self,
        i: usize,
        inv_s: f32,
        o: f32,
        color: Color,
        clip: [f32; 4],
        caret: Option<[f32; 4]>,
    ) {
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
            let Some(spec) = &n.text() else {
                self.paint.extra_carets_scratch.clear();
                return;
            };
            match &n.input {
                Some(inp) => (
                    if inp.caret_inked { inp.caret } else { color },
                    selection::blink::CaretFingerprint::for_input(n.id, &inp.edit),
                    inp.caret_blink && !inp.edit.is_composing(),
                    inp.caret_style,
                ),
                None => {
                    let (byte, aff) = self.caret_browse_collapsed_on(i).unwrap_or((0, parley::Affinity::Downstream));
                    (
                        spec.cold.caret.unwrap_or(color),
                        selection::blink::CaretFingerprint::for_browse(n.id, byte, aff),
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
        let cc = scale_color_alpha(c, o * blink_alpha);
        if cc.a > 0.0005 && let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
            if let Some(rect) = caret && in_clip(rect) {
                rec.push(PaintCommand::Caret { rect: xywh_pt(rect, inv_s), color: cc });
            }
            for &rect in &self.paint.extra_carets_scratch {
                if in_clip(rect) {
                    rec.push(PaintCommand::Caret { rect: xywh_pt(rect, inv_s), color: cc });
                }
            }
        }
        self.paint.extra_carets_scratch.clear();
    }
}
