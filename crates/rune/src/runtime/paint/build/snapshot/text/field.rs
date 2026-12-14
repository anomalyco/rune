//! Text field placeholders, selections, composition underlines, spellcheck markers, read-only
//! selectable marks/selections, and carets for [`Runtime::frame_snapshot`].

use super::custom::emit_custom_runs;
use super::{RunDeco, emit_layout_runs};
use super::super::*;
use super::super::super::*;

/// Snapshot-local caret geometry plus logical text-cell anchor metadata.
#[derive(Clone, Copy)]
pub(super) struct SnapshotCaret {
    pub(super) rect: [f32; 4],
    pub(super) line_index: Option<usize>,
    pub(super) byte_offset: Option<usize>,
    pub(super) anchor_x: Option<f32>,
}

/// Snapshot-local primary/browse and secondary carets collected for one text node (zero growth on
/// live GPU `PaintState::extra_carets_scratch`).
#[derive(Default)]
pub(super) struct SnapshotCarets {
    pub(super) primary: Option<SnapshotCaret>,
    pub(super) secondary: Vec<SnapshotCaret>,
}

#[inline]
fn flow_snapshot_caret(
    flow: crate::text::TextFlow<'_>,
    rect: [f32; 4],
    drawn_byte: usize,
    affinity: parley::Affinity,
    origin_x: f32,
    tk: f32,
    inv_s: f32,
) -> SnapshotCaret {
    SnapshotCaret {
        rect,
        line_index: Some(flow.visual_line(drawn_byte, affinity).0),
        byte_offset: Some(drawn_byte),
        anchor_x: Some((origin_x + flow.caret(drawn_byte, affinity, 0.0).x0 as f32 * tk) * inv_s),
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn geometry_snapshot_caret(
    g: &[crate::el::TextGeometryLine],
    content: &str,
    drawn_byte: usize,
    affinity: parley::Affinity,
    fallback_rect: Option<[f32; 4]>,
    style: Option<crate::CaretStyle>,
    r: [f32; 4],
    tk: f32,
    s: f32,
    inv_s: f32,
) -> Option<SnapshotCaret> {
    let resolved = crate::el::TextGeometryLine::caret_with_affinity(g, content, drawn_byte, affinity);
    let rect = match resolved {
        Some((_, c)) => crate::runtime::paint::helpers::geometry_caret_pixel_rect(r, c, tk, s, style),
        None => fallback_rect?,
    };
    Some(SnapshotCaret {
        rect,
        line_index: resolved
            .map(|(li, _)| li)
            .or_else(|| crate::el::TextGeometryLine::visual_line(g, content, drawn_byte, affinity).map(|(li, _)| li)),
        byte_offset: Some(drawn_byte),
        anchor_x: resolved.map(|(_, c)| (r[0] + c[0] * tk * s) * inv_s),
    })
}

/// Trims `rect_pt`'s vertical extent against recent same-scope `PaintCommand::Fill` selection or
/// highlight rects with matching `role` and `color` on a different visual line (mirroring
/// `selectable::clamp_vertical_overlap` for `Runtime::frame_snapshot`).
fn clamp_snapshot_selection_overlap(
    commands: &[PaintCommand],
    rect_pt: &mut [f32; 4],
    role: &'static str,
    color: Color,
) {
    let mut closed_scopes = 0usize;
    for cmd in commands.iter().rev() {
        if rect_pt[3] <= 0.0 {
            return;
        }
        match cmd {
            PaintCommand::Pop => closed_scopes += 1,
            PaintCommand::PushTransform(_)
            | PaintCommand::PushClip(_)
            | PaintCommand::PushOpacityGroup(_) => {
                if closed_scopes > 0 {
                    closed_scopes -= 1;
                } else {
                    break;
                }
            }
            PaintCommand::Fill {
                role: prev_role,
                shape,
                color: prev_color,
                ..
            } if closed_scopes == 0
                && *prev_role == role
                && *prev_color == color
                && shape.rect[3] > 0.0 =>
            {
                let (r_x0, r_y0, r_x1, r_y1, r_h) = (
                    rect_pt[0],
                    rect_pt[1],
                    rect_pt[0] + rect_pt[2],
                    rect_pt[1] + rect_pt[3],
                    rect_pt[3],
                );
                let (i_x0, i_y0, i_x1, i_y1, i_h) = (
                    shape.rect[0],
                    shape.rect[1],
                    shape.rect[0] + shape.rect[2],
                    shape.rect[1] + shape.rect[3],
                    shape.rect[3],
                );
                if !(i_x0 < r_x1 && i_x1 > r_x0) {
                    continue;
                }
                if (r_y0 - i_y0).abs() < 0.5 * i_h.min(r_h) {
                    continue;
                }
                if i_y0 < r_y0 && i_y1 > r_y0 {
                    rect_pt[1] = i_y1;
                    rect_pt[3] = (r_y1 - i_y1).max(0.0);
                } else if i_y0 > r_y0 && i_y0 < r_y1 {
                    rect_pt[3] = (i_y0 - r_y0).max(0.0);
                }
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_snapshot_selection_box(
    rec: &mut SnapshotRecorder,
    rect: [f32; 4],
    radii_px: [f32; 4],
    inv_s: f32,
    clip: [f32; 4],
    element_index: Option<usize>,
    key: &Option<Arc<str>>,
    role: &'static str,
    color: Color,
    line_idx: usize,
) {
    if !selection::visibility::rect_in_clip(rect, clip) {
        return;
    }
    let mut shape = rounded_box_pt(rect, radii_px, inv_s);
    clamp_snapshot_selection_overlap(&rec.commands, &mut shape.rect, role, color);
    if shape.rect[3] <= 0.0 {
        return;
    }
    let half = shape.rect[2].min(shape.rect[3]) * 0.5;
    shape.radii = shape.radii.map(|v| v.min(half));
    rec.push(PaintCommand::Fill {
        element_index,
        key: key.clone(),
        role,
        shape,
        color,
        text_line_index: Some(line_idx),
        decoration_style: None,
    });
}

#[allow(clippy::too_many_arguments)]
fn emit_snapshot_selection_boxes(
    rec: &mut SnapshotRecorder, flow: crate::text::TextFlow<'_>, a: usize, b: usize,
    origin: [f32; 2], tk: f32, s: f32, inv_s: f32, clip: [f32; 4],
    element_index: Option<usize>, key: &Option<Arc<str>>, hl_color: Color,
) {
    for (bb, _, line_idx) in flow.range_boxes_with_lines(a, b, true) {
        let rect = selection::text_marks::pixel_rect(origin, bb, tk);
        push_snapshot_selection_box(rec, rect, [2.0 * s * tk; 4], inv_s, clip, element_index, key, "selection", hl_color, line_idx);
    }
}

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
        masked: Option<&super::redacted::MaskedSnapshotLayout>,
        carets: &mut SnapshotCarets,
        selected_ink: &mut Option<(usize, usize, Color)>,
    ) {
        let Some(inp_check) = self.tree.nodes[i].input.as_ref() else { return };
        let is_secure = self.tree.node_is_secure(i) || inp_check.edit.is_secure();
        let empty_for_pl = inp_check.edit.text.is_empty()
            && inp_check.edit.preedit().is_none()
            && !inp_check.placeholder.is_empty();
        let node_id = self.tree.nodes[i].id;
        let departing = self.field_departing(i, now);
        let pl_alpha = self.motion.launches().placeholder_alpha(node_id, self.t, self.reduced_motion);
        let is_custom = self.tree.nodes[i].text_layout().is_some_and(|l| l.custom().is_some());
        // Skip empty-field placeholder emission on secure fields/subtrees so custom measurers stay
        // bypassed, Parley caches stay untouched, and snapshot redaction stays consistent.
        if empty_for_pl && !is_secure && !departing && pl_alpha > 0.001 {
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
                let own = !inp.single_line && spec.by_paragraph_for(spec.display_str(Some(inp)), true);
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
                    n.flow(),
                    inp.single_line,
                )
            };
            let custom_pl = if is_custom {
                self.tree.nodes[i].text().and_then(|spec| {
                    let pl_input = spec.as_text_input_unkeyed(&pl_text, pl_style);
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
            let (pl_x, pl_clip) = Self::placeholder_x_and_clip(
                spec_align, own, node_flow, pl_flow, pl_wrap.is_some(), pl_indent, pl_w, ins, x0, x1, off[0], single_line, clip,
            );
            let spec_ref = self.tree.nodes[i].text().unwrap();
            let pl_origin = [pl_x + glide[0], text_y(spec_ref, y0 - off[1], y1 - off[1], pl_h) + pl_vgap + glide[1]];
            let pl_family: Arc<str> = Arc::from(
                resolved_pl_family
                    .or_else(|| self.text.resolved_family(pl_style.family))
                    .as_deref()
                    .unwrap_or_else(|| self.text.families().0),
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
                let no_deco = |_: usize, _: bool| RunDeco::default();
                let no_link = |_: usize| None;
                match &pl_layout {
                    PlaceholderLayout::Custom(c) => emit_custom_runs(
                        rec,
                        c,
                        spec_max_lines,
                        pl_origin,
                        tk,
                        inv_s,
                        pl_clip,
                        Some(i),
                        key,
                        &pl_text,
                        pl_style,
                        &pl_family,
                        pl_color,
                        o * pl_alpha,
                        false,
                        true,
                        &identity,
                        &no_deco,
                        &no_link,
                    ),
                    PlaceholderLayout::Parley(pl) => emit_layout_runs(
                        rec,
                        pl,
                        0..pl.len(),
                        0,
                        pl_origin,
                        tk,
                        inv_s,
                        pl_clip,
                        Some(i),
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
                        false,
                        &identity,
                        &no_deco,
                        &no_link,
                    ),
                }
                if extra_clip {
                    rec.pop_one();
                }
            }
        }

        let hidden_secure_anchor = if masked.is_none()
            && is_secure
            && !departing
            && ((self.tree.nodes[i].input.as_ref().is_some_and(|inp| inp.edit.focused)
                && input_caret.is_some())
                || self.edit.text_drag.drop_caret_for(&self.tree.nodes[i].path).is_some())
        {
            self.hidden_secure_caret_anchor(i, x0, x1, s, inv_s, tk)
        } else {
            None
        };
        let apply_hidden_secure = |mut caret: SnapshotCaret| -> SnapshotCaret {
            if let Some((line_index, byte_offset, anchor_x)) = hidden_secure_anchor {
                caret.line_index = line_index;
                caret.byte_offset = byte_offset;
                caret.anchor_x = anchor_x;
            }
            caret
        };

        let n = &self.tree.nodes[i];
        let (Some(spec), Some(laid), Some(inp)) = (&n.text(), &n.text_layout(), &n.input) else { return };
        let e = &inp.edit;

        // Unmasked secure fields (revealed secure inputs or inputs inside `.secure()` subtrees)
        // must compute selection & caret geometry strictly on the constant-length masked bullet
        // layout, never on the revealed plaintext layout (which would leak character widths or
        // secret length via caret/selection coordinates).
        if let Some(m) = masked {
            if e.focused && !departing {
                let flow = crate::text::TextFlow::Single(&m.layout);
                let mask_len = m.text.len();
                let (a, b) = e.range();
                let (highlight, _) = inp
                    .selection_style
                    .map_or((inp.selection, None), |st| st.pick(window_focused));
                let hl_color = scale_color_alpha(highlight, o);
                if a != b && e.preedit().is_none() {
                    let (da, db) = super::redacted::masked_selection_range(a, b, mask_len);
                    if da < db && hl_color.a > 0.0005 && let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
                        emit_snapshot_selection_boxes(rec, flow, da, db, origin, tk, s, inv_s, clip, Some(i), key, hl_color);
                    }
                }
                let masked_caret = || SnapshotCaret {
                    rect: Self::caret_rect_for_flow(
                        flow, spec, mask_len, parley::Affinity::Downstream, inp.caret_style, origin, r[0], tk, s, gliding,
                    ),
                    line_index: Some(0),
                    byte_offset: Some(mask_len),
                    anchor_x: Some((origin[0] + flow.caret(mask_len, parley::Affinity::Downstream, 0.0).x0 as f32 * tk) * inv_s),
                };
                if (a == b || e.is_composing()) && input_caret.is_some() {
                    carets.primary = Some(masked_caret());
                }
                if e.has_extra_carets() && e.preedit().is_none() {
                    for (sa, sf, _) in e.secondary_carets() {
                        if sa != sf {
                            let (da, db) = super::redacted::masked_selection_range(sa, sf, mask_len);
                            if da < db && hl_color.a > 0.0005 && let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
                                emit_snapshot_selection_boxes(rec, flow, da, db, origin, tk, s, inv_s, clip, Some(i), key, hl_color);
                            }
                        } else if input_caret.is_some() {
                            carets.secondary.push(masked_caret());
                        }
                    }
                }
            }
            return;
        }

        let flow = laid.view();
        let shown_bytes = Self::field_shown_bytes(flow, shown, origin[1], tk);

        if e.focused && !departing {
            let content = spec.display_str(Some(inp));
            let (a, b) = e.range();
            let (highlight, ink) = inp
                .selection_style
                .map_or((inp.selection, None), |st| st.pick(window_focused));
            let hl_color = scale_color_alpha(highlight, o);
            if a != b && e.preedit().is_none() {
                let (da, db) = e.display_selection_range(a, b);
                if let Some((shown_a, shown_b)) = shown_bytes {
                    let (sa, sb) = (da.max(shown_a), db.min(shown_b));
                    if sa < sb && hl_color.a > 0.0005 && let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
                        emit_snapshot_selection_boxes(rec, flow, sa, sb, origin, tk, s, inv_s, clip, Some(i), key, hl_color);
                    }
                }
                if let Some(c) = ink {
                    *selected_ink = Some((da, db, c));
                }
            }
            if (a == b || e.is_composing()) && let Some(rect) = input_caret {
                let drawn_byte = crate::runtime::caret_index(e, content).min(content.len());
                let primary = if let Some(g) = inp.geometry.as_deref() {
                    geometry_snapshot_caret(g, content, drawn_byte, e.affinity, Some(rect), inp.caret_style, r, tk, s, inv_s)
                } else {
                    Some(flow_snapshot_caret(flow, rect, drawn_byte, e.affinity, origin[0], tk, inv_s))
                };
                carets.primary = primary.map(apply_hidden_secure);
            }
            if e.has_extra_carets() && e.preedit().is_none() {
                for (sa, sf, aff) in e.secondary_carets() {
                    if sa != sf {
                        if let Some((shown_a, shown_b)) = shown_bytes {
                            let (da, db) = e.display_selection_range(sa.min(sf), sa.max(sf));
                            let (ca, cb) = (da.max(shown_a), db.min(shown_b));
                            if ca < cb && hl_color.a > 0.0005 && let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
                                emit_snapshot_selection_boxes(rec, flow, ca, cb, origin, tk, s, inv_s, clip, Some(i), key, hl_color);
                            }
                        }
                    } else if input_caret.is_some() {
                        let drawn_byte = e.display_index(sf).min(content.len());
                        let secondary = if let Some(g) = inp.geometry.as_deref() {
                            geometry_snapshot_caret(g, content, drawn_byte, aff, None, inp.caret_style, r, tk, s, inv_s)
                        } else {
                            let rect = Self::caret_rect_for_flow(
                                flow, spec, drawn_byte, aff, inp.caret_style, origin, r[0], tk, s, gliding,
                            );
                            Some(flow_snapshot_caret(flow, rect, drawn_byte, aff, origin[0], tk, inv_s))
                        };
                        if let Some(caret) = secondary {
                            carets.secondary.push(apply_hidden_secure(caret));
                        }
                    }
                }
            }
            if !is_secure && e.preedit().is_some()
                && let Some(rec) = self.paint.fast.snapshot.as_deref_mut()
            {
                let comp_c = scale_color_alpha(color, o);
                let pa = e.display_preedit_start();
                let is_custom = matches!(flow, crate::text::TextFlow::Custom(_));
                for clause in e.preedit_clauses() {
                    let thick = if clause.is_target() { 2.0 } else { 1.0 };
                    for (bb, _, line_idx) in flow.range_boxes_with_lines(pa + clause.range().start, pa + clause.range().end, false) {
                        let (lx0, lx1) = (origin[0] + bb.x0 as f32 * tk, origin[0] + bb.x1 as f32 * tk);
                        let inset = if !is_custom && lx1 - lx0 > 4.0 * s { s } else { 0.0 };
                        let h = thick * s;
                        let rect = [lx0 + inset, origin[1] + bb.y1 as f32 * tk - h, (lx1 - lx0 - 2.0 * inset).max(0.0), h];
                        if rect[2] > 0.0 && comp_c.a > 0.0005 && selection::visibility::rect_in_clip(rect, clip) {
                            rec.push(PaintCommand::Fill {
                                element_index: Some(i),
                                key: key.clone(),
                                role: "composition",
                                shape: rounded_box_pt(rect, [0.0; 4], inv_s),
                                color: comp_c,
                                text_line_index: Some(line_idx),
                                decoration_style: Some(crate::DecorationStyle::Solid),
                            });
                        }
                    }
                }
            }
        }

        if !departing
            && let Some((byte, side)) = self.edit.text_drag.drop_caret_for(&n.path)
        {
            let content = spec.display_str(Some(inp));
            let drawn_byte = e.display_index(byte).min(content.len());
            let drop_caret = if let Some(g) = inp.geometry.as_deref() {
                geometry_snapshot_caret(g, content, drawn_byte, side, None, inp.caret_style, r, tk, s, inv_s)
            } else {
                let rect = Self::caret_rect_for_flow(
                    flow, spec, drawn_byte, side, inp.caret_style, origin, r[0], tk, s, gliding,
                );
                Some(flow_snapshot_caret(flow, rect, drawn_byte, side, origin[0], tk, inv_s))
            };
            if let Some(caret) = drop_caret {
                carets.primary = Some(apply_hidden_secure(caret));
            }
        }

        // Spellcheck markers (emit flat underline rect with `role: "spelling"`).
        if !is_secure
            && let Some((found, caret, shown_a, shown_b)) = self.field_misspelled_ranges(i, read_only, departing, shown_bytes)
        {
            let n = &self.tree.nodes[i];
            let (Some(laid), Some(inp)) = (&n.text_layout(), &n.input) else { return };
            let (flow, e) = (laid.view(), &inp.edit);
            let sp_c = scale_color_alpha(SPELLING, o);
            if sp_c.a > 0.0005 && let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
                for &(a, b) in found.iter().filter(|&&(a, b)| caret.is_none_or(|c| c < a || c > b)) {
                    let (da, db) = e.display_selection_range(a, b);
                    let parts = n.elided.map_or([Some((da, db)), None], |el| el.visible_parts(da, db));
                    for (pa, pb) in parts.into_iter().flatten() {
                        if pa >= pb || pb < shown_a || pa > shown_b { continue; }
                        for (bb, baseline, line_idx) in flow.range_boxes_with_lines(pa, pb, false) {
                            let top = origin[1] + (baseline + s) * tk;
                            let (lx0, lx1) = (origin[0] + bb.x0 as f32 * tk, origin[0] + bb.x1 as f32 * tk);
                            let rect = [lx0, top, (lx1 - lx0).max(0.0), (s * tk).max(1.0)];
                            if rect[2] > 0.0 && selection::visibility::rect_in_clip(rect, clip) {
                                rec.push(PaintCommand::Fill {
                                    element_index: Some(i),
                                    key: key.clone(),
                                    role: "spelling",
                                    shape: rounded_box_pt(rect, [0.0; 4], inv_s),
                                    color: sp_c,
                                    text_line_index: Some(line_idx),
                                    decoration_style: Some(if cfg!(target_os = "macos") {
                                        crate::DecorationStyle::Dotted
                                    } else {
                                        crate::DecorationStyle::Wavy
                                    }),
                                });
                            }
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
        carets: &mut SnapshotCarets,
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
                    for (bb, _, line_idx) in flow.range_boxes_with_lines(from, to, true) {
                        let rect = selection::text_marks::pixel_rect(base_origin, bb, tk);
                        push_snapshot_selection_box(rec, rect, [0.0; 4], inv_s, clip, Some(i), key, "highlight", mark_hl, line_idx);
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
                emit_snapshot_selection_boxes(rec, flow, a, b, base_origin, tk, s, inv_s, clip, Some(i), key, hl_color);
            }
            if let Some(c) = ink {
                *selected_ink = Some((a, b, c));
            }
        } else if let Some((byte, affinity)) = browse {
            let drawn_byte = n.elided.map_or(byte, |e| e.range(byte, byte).0);
            let rect = Self::caret_rect_for_flow(
                flow, spec, drawn_byte, affinity, spec.cold.caret_style, base_origin, r[0], tk, s, gliding,
            );
            carets.primary = Some(flow_snapshot_caret(flow, rect, drawn_byte, affinity, base_origin[0], tk, inv_s));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn snapshot_highlight_carets(
        &mut self,
        i: usize,
        key: &Option<Arc<str>>,
        r: [f32; 4],
        s: f32,
        inv_s: f32,
        o: f32,
        tk: f32,
        gliding: bool,
        origin: [f32; 2],
        clip: [f32; 4],
    ) {
        if o <= 0.0 {
            return;
        }
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(laid)) = (n.text_spec(), n.text_layout()) else {
            return;
        };
        if !spec.cold.highlights.iter().any(crate::text::TextHighlight::is_caret) {
            return;
        }
        let Some(rec) = self.paint.fast.snapshot.as_deref_mut() else {
            return;
        };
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
            let style = crate::runtime::paint::helpers::highlight_caret_style(h);
            let rect = Self::caret_rect_for_flow(
                flow,
                spec,
                drawn_byte,
                h.caret_affinity(),
                Some(style),
                origin,
                r[0],
                tk,
                s,
                gliding,
            );
            let fc = scale_color_alpha(h.bg, o);
            if fc.a > 0.0005 && Self::caret_rect_in_clip(rect, clip) {
                let radius = crate::runtime::paint::helpers::caret_radius_px(rect, tk, s, Some(style));
                rec.push(PaintCommand::Fill {
                    element_index: Some(i),
                    key: key.clone(),
                    role: "highlight",
                    shape: rounded_box_pt(rect, [radius; 4], inv_s),
                    color: fc,
                    text_line_index: None,
                    decoration_style: None,
                });
            }
        }
    }

    pub(super) fn snapshot_text_carets(
        &mut self,
        i: usize,
        inv_s: f32,
        o: f32,
        color: Color,
        clip: [f32; 4],
        carets: SnapshotCarets,
    ) {
        let any_in_clip = carets.primary.is_some_and(|c| Self::caret_rect_in_clip(c.rect, clip))
            || carets.secondary.iter().any(|c| Self::caret_rect_in_clip(c.rect, clip));
        if !any_in_clip {
            return;
        }
        let Some((c, blink_alpha, style)) = self.resolve_caret_paint_in_clip(i, color) else {
            return;
        };
        let resolved_style = style.unwrap_or(crate::CaretStyle::DEFAULT);
        let primary_kind = if self.tree.nodes[i].input.is_some() {
            CaretKind::Primary
        } else {
            CaretKind::Browse
        };
        let cc = scale_color_alpha(c, o * blink_alpha);
        if cc.a > 0.0005 && let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
            let mut emit = |caret: SnapshotCaret, kind: CaretKind| {
                if Self::caret_rect_in_clip(caret.rect, clip) {
                    rec.push(PaintCommand::Caret {
                        element_index: Some(i),
                        rect: xywh_pt(caret.rect, inv_s),
                        color: cc,
                        style: resolved_style,
                        kind,
                        line_index: caret.line_index,
                        byte_offset: caret.byte_offset,
                        anchor_x: caret.anchor_x,
                    });
                }
            };
            if let Some(primary) = carets.primary {
                emit(primary, primary_kind);
            }
            for secondary in carets.secondary {
                emit(secondary, CaretKind::Secondary);
            }
        }
    }
}
