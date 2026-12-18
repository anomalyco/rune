//! Pre-rasterization rich text, placeholder, selection, highlight, decoration, inline icon/image,
//! and caret emission for [`Runtime::frame_snapshot`].
//!
//! Strictly avoids every glyph-atlas and image-atlas rasterization method on `TextSystem` and
//! `ImageAtlas`, emitting UTF-8 [`PaintTextRun`]s and logical-point geometry directly from the
//! shaped `crate::text::BrokenParagraph` runs and visual clusters, or from provider-measured
//! [`crate::text::CustomTextLayout`] lines and clusters.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
#[doc(hidden)] pub mod atoms;
#[doc(hidden)] pub mod carets;
#[doc(hidden)] pub mod custom;
#[doc(hidden)] pub mod deco;
#[doc(hidden)] pub mod field;
#[doc(hidden)] pub mod redacted;

use super::*;
use super::super::*;

use atoms::{RunDeco, resolve_byte_deco};

#[doc(hidden)] pub struct SnapshotTextArgs {
    #[doc(hidden)] pub i: usize,
    #[doc(hidden)] pub key: Option<Arc<str>>,
    #[doc(hidden)] pub r: [f32; 4],
    #[doc(hidden)] pub r_exact: [f32; 4],
    #[doc(hidden)] pub exact_off: [f32; 2],
    #[doc(hidden)] pub sc: f32,
    #[doc(hidden)] pub o: f32,
    #[doc(hidden)] pub clip: [f32; 4],
    #[doc(hidden)] pub group: f32,
    #[doc(hidden)] pub text_color: Color,
    #[doc(hidden)] pub pressed: f32,
    #[doc(hidden)] pub press_to: Option<Color>,
    #[doc(hidden)] pub cover: Option<(f32, [f32; 2])>,
    #[doc(hidden)] pub scale_motion: ScaleMotion,
    #[doc(hidden)] pub rest: f32,
    #[doc(hidden)] pub moving_to_one: bool,
    #[doc(hidden)] pub gliding: bool,
    #[doc(hidden)] pub caret: Option<[f32; 4]>,
    #[doc(hidden)] pub shown: [f32; 2],
    #[doc(hidden)] pub shown_x: [f32; 2],
}

fn line_band(layout: &crate::text::BrokenParagraph, band: &std::ops::Range<f32>) -> (usize, usize) {
    let len = layout.len();
    if len == 0 {
        return (0, 0);
    }
    let lo = if band.start > 0.0 {
        let (mut a, mut b) = (0, len);
        while a < b {
            let mid = (a + b) / 2;
            if layout.get(mid).is_some_and(|l| l.metrics().block_max_coord < band.start) {
                a = mid + 1;
            } else {
                b = mid;
            }
        }
        a
    } else {
        0
    };
    let hi = if layout.get(len - 1).is_some_and(|l| l.metrics().block_min_coord <= band.end) {
        len
    } else {
        let (mut a, mut b) = (lo, len);
        while a < b {
            let mid = (a + b) / 2;
            if layout.get(mid).is_some_and(|l| l.metrics().block_min_coord <= band.end) {
                a = mid + 1;
            } else {
                b = mid;
            }
        }
        a
    };
    (lo, hi)
}

pub(super) fn clamp_utf8_range(s: &str, start: usize, end: usize) -> std::ops::Range<usize> {
    let len = s.len();
    let a = s.floor_char_boundary(start.min(len));
    let b = s.ceil_char_boundary(end.min(len)).max(a);
    a..b
}

fn build_whole_display(spec: &TextSpec, content: &str, elided: Option<Elision>) -> Arc<str> {
    if let Some(e) = elided {
        let ellipsis = if e.ellipsis_len == 0 {
            ""
        } else if e.ascii_ellipsis {
            Elision::ASCII_ELLIPSIS
        } else if spec.elide() == crate::el::Elide::Middle
            && let Some(mt) = spec.cold.get().and_then(|c| c.middle_truncate.as_ref())
        {
            mt.ellipsis_str()
        } else {
            Elision::ELLIPSIS
        };
        let head = content.floor_char_boundary(e.head.min(content.len()));
        let tail = content.ceil_char_boundary(e.tail.min(content.len())).max(head);
        let mut out = String::with_capacity(head + ellipsis.len() + (content.len() - tail));
        out.push_str(&content[..head]);
        out.push_str(ellipsis);
        out.push_str(&content[tail..]);
        return Arc::from(out);
    }
    Arc::from(content)
}

fn build_piece_display(spec: &TextSpec, content: &str, elided: Option<Elision>, piece: &crate::text::Piece<'_>) -> Arc<str> {
    if piece.is_whole() {
        return build_whole_display(spec, content, elided);
    }
    let start = content.floor_char_boundary(piece.start.min(content.len()));
    let end = content.ceil_char_boundary(piece.end.min(content.len())).max(start);
    Arc::from(&content[start..end])
}

fn run_style_for_span(base: crate::TextStyle, span: Option<&crate::text::Span>, font_size_pt: f32) -> crate::TextStyle {
    let mut style = base;
    if font_size_pt.is_finite() && font_size_pt > 0.0 {
        style.size = font_size_pt;
    }
    if let Some(sp) = span {
        if let Some(w) = sp.weight {
            style.weight = w;
        }
        if let Some(sz) = sp.size {
            style.size = sz;
        }
        if sp.italic {
            style.italic = true;
        }
        if sp.mono {
            if !matches!(base.family, crate::tok::Family::Mono | crate::tok::Family::SystemMono) {
                style.features = "";
            }
            style.family = crate::tok::Family::Mono;
        }
    }
    style
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn emit_layout_runs(
    rec: &mut SnapshotRecorder,
    layout: &crate::text::BrokenParagraph,
    vis_lines: std::ops::Range<usize>,
    base_line: usize,
    origin_px: [f32; 2],
    tk: f32,
    inv_s: f32,
    clip: [f32; 4],
    element_index: Option<usize>,
    key: &Option<Arc<str>>,
    display: &Arc<str>,
    piece: Option<&crate::text::Piece<'_>>,
    base_style: crate::TextStyle,
    base_family: &Arc<str>,
    mono_family: &Arc<str>,
    spans: &[crate::text::Span],
    base_color: Color,
    o: f32,
    redacted: bool,
    placeholder: bool,
    marker: bool,
    color_at_byte: &dyn Fn(usize, Option<Color>) -> Option<Color>,
    deco_at_byte: &dyn Fn(usize, bool) -> RunDeco,
    link_at_byte: &dyn Fn(usize) -> Option<Arc<str>>,
) {
    let piece_start = piece.map_or(0, |p| if p.is_whole() { 0 } else { p.start });
    let is_whole = piece.is_none_or(crate::text::Piece::is_whole);
    let layout_spans: Vec<&crate::text::Span> = spans
        .iter()
        .filter(|s| s.start < s.end && (s.weight.is_some() || s.mono || s.size.is_some() || s.italic || s.bg.is_some() || s.underline.is_some()))
        .collect();
    let has_color_spans = spans.iter().any(|s| s.start < s.end && s.color.is_some());
    let in_clip = |x: f32, adv: f32| !(x + adv < clip[0] || x > clip[2]);
    let mut group_runs: Vec<crate::text::GlyphRunView<'_>> = Vec::new();
    let mut slice_clusters: Vec<(crate::text::ClusterView<'_>, f32, usize, bool)> = Vec::new();
    for li in vis_lines {
        let Some(line) = layout.get(li) else { continue };
        let metrics = line.metrics();
        let line_top = origin_px[1] + metrics.block_min_coord * tk;
        let line_bot = origin_px[1] + metrics.block_max_coord * tk;
        if line_bot < clip[1] || line_top > clip[3] {
            continue;
        }
        let mut items = line.items().peekable();
        while let Some(item) = items.next() {
            let crate::text::PositionedItem::GlyphRun(first_gr) = item else { continue };
            let run = first_gr.run();
            if crate::text::is_hidden_size(run.font_size()) {
                continue;
            }
            // Group contiguous slices of one shaped run sharing a baseline and bidi level so
            // ligature continuations stay attached to their leading cluster's span when a style
            // boundary (such as `Span::underline`) splits the run mid-ligature, without merging
            // UAX #9 L1 trailing-whitespace slices across bidi levels.
            let raw_run = first_gr.raw_run_index();
            let baseline_raw = first_gr.baseline();
            let baseline_bits = baseline_raw.to_bits();
            let bidi_level = first_gr.bidi_level();
            group_runs.clear();
            group_runs.push(first_gr);
            while let Some(next_gr) = items.peek().and_then(|it| match it {
                crate::text::PositionedItem::GlyphRun(gr)
                    if gr.raw_run_index() == raw_run
                        && gr.baseline().to_bits() == baseline_bits
                        && gr.bidi_level() == bidi_level =>
                {
                    Some(*gr)
                }
                _ => None,
            }) {
                group_runs.push(next_gr);
                items.next();
            }
            if !group_runs.iter().any(|gr| in_clip(origin_px[0] + gr.offset() * tk, gr.advance() * tk)) {
                continue;
            }
            let baseline_y = (origin_px[1] + baseline_raw * tk) * inv_s;
            let run_font_size_pt = run.font_size() * inv_s;
            let rtl = run.is_rtl();
            let line_index = base_line + li;
            slice_clusters.clear();
            for &gr in &group_runs {
                let gr_x_px = origin_px[0] + gr.offset() * tk;
                let gr_vis = in_clip(gr_x_px, gr.advance() * tk);
                let ink_idx = gr.span_id() as usize;
                let mut gx = gr_x_px;
                for cl in gr.visual_clusters() {
                    slice_clusters.push((cl, gx, ink_idx, gr_vis));
                    gx += cl.advance() * tk;
                }
            }

            // Collect visual clusters and split into sub-runs when layout span, dynamic ink, line
            // decorations, or link URLs change mid-run (selection ink, highlight foreground, links,
            // decorations, or reveal).
            let mut cur_style: Option<(usize, Color, RunDeco)> = None;
            let mut cur_link: Option<Arc<str>> = None;
            let mut cur_x_px: f32 = 0.0;
            let mut cur_start: usize = usize::MAX;
            let mut cur_end: usize = 0;
            let mut clusters: Vec<PaintCluster> = Vec::new();

            let flush = |rec: &mut SnapshotRecorder,
                         cur_style: &mut Option<(usize, Color, RunDeco)>,
                         cur_link: &mut Option<Arc<str>>,
                         cur_x_px: f32,
                         cur_start: &mut usize,
                         cur_end: &mut usize,
                         clusters: &mut Vec<PaintCluster>| {
                let Some((ink_idx, c, deco)) = cur_style.take() else {
                    *cur_link = None;
                    return;
                };
                let link_url = cur_link.take();
                if clusters.is_empty() {
                    return;
                }
                let span = ink_idx.checked_sub(1).and_then(|idx| layout_spans.get(idx).copied());
                let style = run_style_for_span(base_style, span, run_font_size_pt);
                let resolved_family = if span.is_some_and(|sp| sp.mono) {
                    mono_family.clone()
                } else {
                    base_family.clone()
                };
                let bytes = if *cur_start <= *cur_end {
                    clamp_utf8_range(display, *cur_start, *cur_end)
                } else {
                    0..0
                };
                rec.push(PaintCommand::Text(PaintTextRun::from_fields(rune_runtime::runtime::paint::build::snapshot::types::PaintTextRunFields {
                    element_index,
                    key: key.clone(),
                    line_index,
                    display: display.clone(),
                    bytes,
                    baseline_origin: [cur_x_px * inv_s, baseline_y],
                    style,
                    resolved_family,
                    color: c,
                    underline: deco.underline,
                    strikethrough: deco.strikethrough,
                    overline: deco.overline,
                    link_url,
                    rtl,
                    redacted,
                    placeholder,
                    marker,
                    clusters: std::mem::take(clusters),
                })));
                *cur_start = usize::MAX;
                *cur_end = 0;
            };

            let mut ci = 0usize;
            while ci < slice_clusters.len() {
                let atom_start = ci;
                let atom_head = if rtl {
                    while ci < slice_clusters.len() && slice_clusters[ci].0.is_ligature_continuation() { ci += 1; }
                    let head = ci.min(slice_clusters.len() - 1);
                    if ci < slice_clusters.len() { ci += 1; }
                    head
                } else {
                    ci += 1;
                    while ci < slice_clusters.len() && slice_clusters[ci].0.is_ligature_continuation() { ci += 1; }
                    atom_start
                };
                let atom_clusters = &slice_clusters[atom_start..ci];
                if atom_clusters.iter().all(|(cl, ..)| cl.is_hard_line_break()) {
                    continue;
                }
                if !atom_clusters.iter().any(|c| c.3) {
                    flush(rec, &mut cur_style, &mut cur_link, cur_x_px, &mut cur_start, &mut cur_end, &mut clusters);
                    continue;
                }
                let atom_byte = slice_clusters[atom_head].0.text_range().start;
                let atom_ink = slice_clusters[atom_head].2;
                let span = atom_ink.checked_sub(1).and_then(|idx| layout_spans.get(idx).copied());
                let span_color = span.and_then(|sp| sp.color);
                let span_underline = span.is_some_and(|sp| sp.underline.is_some_and(|c| c.a > 0.0));
                let cbyte = piece.map_or(atom_byte, |p| p.content(atom_byte));
                let span_c = if has_color_spans {
                    let b = atom_byte as u32;
                    spans
                        .iter()
                        .rev()
                        .find_map(|s| (s.start <= b && b < s.end).then_some(s.color).flatten())
                } else {
                    None
                };
                let resolved = color_at_byte(cbyte, span_c.or(span_color).or(Some(base_color)))
                    .map(|c| scale_color_alpha(c, o));
                let Some(cl_color) = resolved else {
                    // Hidden by streaming reveal (`alpha <= 0.0`).
                    flush(rec, &mut cur_style, &mut cur_link, cur_x_px, &mut cur_start, &mut cur_end, &mut clusters);
                    continue;
                };
                let cl_deco = deco_at_byte(cbyte, span_underline);
                let cl_link = link_at_byte(cbyte);
                if cur_style.is_some_and(|prev| prev != (atom_ink, cl_color, cl_deco) || cur_link != cl_link) {
                    flush(rec, &mut cur_style, &mut cur_link, cur_x_px, &mut cur_start, &mut cur_end, &mut clusters);
                }
                if cur_style.is_none() {
                    cur_style = Some((atom_ink, cl_color, cl_deco));
                    cur_link = cl_link;
                    cur_x_px = atom_clusters
                        .iter()
                        .find(|(cl, ..)| !cl.is_hard_line_break())
                        .map_or(atom_clusters[0].1, |&(_, x_px, ..)| x_px);
                }
                for &(cl, x_px, ..) in atom_clusters {
                    let adv_px = cl.advance() * tk;
                    if cl.is_hard_line_break() {
                        continue;
                    }
                    let shaped_r = cl.text_range();
                    let disp_r = if is_whole {
                        clamp_utf8_range(display, shaped_r.start, shaped_r.end)
                    } else {
                        let p = piece.unwrap();
                        let a = p.content(shaped_r.start).saturating_sub(piece_start);
                        let b = p.content(shaped_r.end).saturating_sub(piece_start);
                        clamp_utf8_range(display, a, b)
                    };
                    let rel_x_pt = (x_px - cur_x_px) * inv_s;
                    cur_start = cur_start.min(disp_r.start);
                    cur_end = cur_end.max(disp_r.end);
                    clusters.push(PaintCluster {
                        bytes: disp_r,
                        x: rel_x_pt,
                        advance: adv_px * inv_s,
                    });
                }
            }
            flush(rec, &mut cur_style, &mut cur_link, cur_x_px, &mut cur_start, &mut cur_end, &mut clusters);
        }
    }
}

impl PaintBuildSnapshotTextCoreExt for RuntimeCore {
    #[cold]
    #[inline(never)]
    fn snapshot_leaf_text(
        &mut self,
        args: SnapshotTextArgs,
        link_fx: &selection::links::LinkFx,
        sel_ranges: &[(usize, usize, usize)],
        mark_ranges: &[(usize, usize, usize)],
    ) {
        let SnapshotTextArgs {
            i, key, r, r_exact, exact_off, sc, o, clip: outer_clip, group, text_color,
            pressed, press_to, cover, scale_motion, rest, moving_to_one, gliding,
            caret: input_caret, shown: outer_shown, shown_x: outer_shown_x, ..
        } = args;
        let (s, now) = (self.env.scale, self.t);
        let inv_s = inv_scale(s);

        let (node_id, color, tk, raster, zk, zr) = {
            let n = &self.tree.nodes[i];
            let color = paint_tracks::press_tint(paint_tracks::group_tint(n, text_color, group), press_to, pressed);
            let (zk, zr) = match cover {
                Some((k, c)) => (
                    k,
                    [
                        r[0] + c[0] * s,
                        r[1] + c[1] * s,
                        r[0] + (c[0] + n.local.w * k) * s,
                        r[1] + (c[1] + n.local.h * k) * s,
                    ],
                ),
                None => (sc, r),
            };
            let tk = if cover.is_some() { 1.0 } else { sc };
            let raster = if cover.is_some() { 1.0 } else { scale_motion.raster(sc, rest) };
            (n.id, color, tk, raster, zk, zr)
        };
        if cover.is_none() && scale_motion == ScaleMotion::Live {
            self.paint.scale_frame = Some(AnotherFrame);
        }

        let redacted = self.tree.node_is_secure(i);
        let unmasked_secret = redacted && self.tree.nodes[i].has_unmasked_text_if_secure();
        let masked = if unmasked_secret { self.build_masked_snapshot_layout(i, s) } else { None };
        let (ins, x0, x1, y0, y1, mut origin, glide, off) = {
            let n = &self.tree.nodes[i];
            let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout()) else { return };
            let flow = masked.as_ref().map_or_else(|| laid.view(), |m| crate::text::TextFlow::Single(&m.layout));
            let ins = self.tree.tables.node_inset(n).map(|v| v * zk * s);
            let zr = if cover.is_none()
                && n.input.is_none()
                && ((sc - 1.0).abs() <= 1e-5 || moving_to_one)
            {
                [zr[0] + exact_off[0], zr[1] + exact_off[1], zr[2] + exact_off[0], zr[3] + exact_off[1]]
            } else {
                zr
            };
            let (x0, x1) = (zr[0] + ins[0], zr[2] - ins[2]);
            let (y0, y1) = (zr[1] + ins[1], zr[3] - ins[3]);
            let origin = [
                text_x_flow(spec, x0, x1, text_width(flow.full_width() * tk), flow, tk),
                text_y(spec, y0, y1, text_height(spec, flow, s) * tk),
            ];
            let (glide, off) = if gliding && cover.is_none() && scale_motion == ScaleMotion::Still {
                (
                    [pixel_snap::text_glide(r[0]), pixel_snap::text_glide(r[1])],
                    [r[0] - r[0].round(), r[1] - r[1].round()],
                )
            } else {
                ([0.0; 2], [0.0; 2])
            };
            (ins, x0, x1, y0, y1, origin, glide, off)
        };

        let (mut clip, mut shown, mut shown_x) = (outer_clip, outer_shown, outer_shown_x);
        let mut pushed_text_clip = false;
        let single_scroll = if let Some(m) = masked.as_ref() {
            self.masked_single_scroll(i, m, x0, x1, s, tk)
        } else {
            let keep_unfocused = self.tree.nodes[i]
                .input
                .as_ref()
                .is_some_and(|inp| inp.single_line && !inp.edit.focused)
                && self.input_shows_selection(i);
            let n = &self.tree.nodes[i];
            if let (Some(spec), Some(laid), Some(inp)) =
                (&n.text(), &n.text_layout(), n.input.as_ref().filter(|inp| inp.single_line))
                && (laid.single().is_some() || laid.custom().is_some())
            {
                let flow = laid.view();
                let raw_scroll = single_line_scroll(&mut self.edit, &self.text, &n.path, inp, spec.display_str(Some(inp)), laid, redacted || spec.redacted, keep_unfocused, s, (x1 - x0) / tk.max(1e-4));
                Some((raw_scroll, flow.full_width() * tk > x1 - x0 || raw_scroll.abs() > 0.0))
            } else {
                None
            }
        };
        if let Some((raw_scroll, overflows)) = single_scroll {
            origin[0] -= raw_scroll * tk;
            if overflows {
                clip = [clip[0].max(x0), clip[1], clip[2].min(x1), clip[3]];
                if clip[2] <= clip[0] || clip[3] <= clip[1] {
                    return;
                }
            }
        } else if let Some(m) = masked.as_ref() {
            if let Some(tc) = self.masked_trunc_clip(i, m, x0, x1, tk, clip) {
                if tc[2] <= tc[0] || tc[3] <= tc[1] { return; }
                clip = tc;
                shown_x = [shown_x[0].max(tc[0]), shown_x[1].min(tc[2])];
            }
        } else if let Some((tc, _, overflows)) = self.text_clip(i, (r, r_exact), sc, clip) {
            if tc[2] <= tc[0] || tc[3] <= tc[1] {
                return;
            }
            clip = tc;
            shown = [shown[0].max(tc[1]), shown[1].min(tc[3])];
            shown_x = [shown_x[0].max(tc[0]), shown_x[1].min(tc[2])];
            if self.tree.nodes[i].text().is_some_and(|sp| sp.truncate_fade) && overflows {
                self.paint.snapshot_warn("soft_clip", key.as_deref());
            }
        } else if let Some(tc) = self.truncate_clip(i, (r, r_exact), sc, clip) {
            if tc[2] <= tc[0] || tc[3] <= tc[1] {
                return;
            }
            clip = tc;
            shown_x = [shown_x[0].max(tc[0]), shown_x[1].min(tc[2])];
        }
        if clip != outer_clip && is_finite_clip(clip)
            && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut())
        {
            rec.push(PaintCommand::PushClip(RoundedBox {
                rect: clip_edges_to_xywh_pt(clip, rec.node_open_bounds_px, inv_s),
                radii: [0.0; 4],
            }));
            pushed_text_clip = true;
        }

        let rest_origin = [origin[0] - off[0], origin[1] - off[1]];

        // Block backgrounds, block markers & line fills.
        if !redacted {
            self.snapshot_block_and_line_fills(i, &key, x0, x1, rest_origin, glide, s, inv_s, tk, o, color, clip);
        }

        // Field placeholder, selection, composition underlines, spellcheck, extra carets.
        let mut carets = carets::SnapshotCarets::default();
        let mut selected_ink: Option<(usize, usize, Color)> = None;
        let read_only = self.is_node_read_only(i);
        let window_focused = self.caret_window_focused();
        self.snapshot_text_field(
            i, &key, r, s, inv_s, now, o, color, tk, ins, x0, x1, y0, y1, origin, glide, off,
            clip, shown, input_caret, gliding, read_only, window_focused, masked.as_ref(),
            &mut carets, &mut selected_ink,
        );

        let (rows, has_fx, has_grad, has_path, base_style) = {
            let n = &self.tree.nodes[i];
            let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout()) else {
                if pushed_text_clip && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
                    rec.pop_one();
                }
                return;
            };
            let rows = crate::runtime::text_fill::visible_text_rows(spec, rest_origin[1], shown, tk, raster, s);
            if let TextLayout::Paragraphs(p) = laid
                && (p.waiting() || crate::runtime::text_fill::tracks_viewport_text_rows(n, (rows.start, rows.end)))
            {
                self.paint.text_rows.insert(n.id, (rows.start, rows.end));
            }
            (rows, spec.has_glyph_effects(), spec.has_text_gradient(), spec.has_text_path(), spec.style)
        };

        // Span backgrounds, highlights, underline/strikethrough/overline decorations, inline icons/images.
        if !redacted {
            self.snapshot_text_decorations(
                i, &key, s, inv_s, o, color, tk, rest_origin, glide, clip, shown, shown_x, &rows, link_fx,
            );
            // Selectable read-only marks, selection, and browse caret.
            self.snapshot_selectable_text(
                i, &key, r, s, inv_s, o, tk, gliding, origin, clip, window_focused,
                sel_ranges, mark_ranges, &mut carets, &mut selected_ink,
            );
        }
        if has_fx {
            self.paint.snapshot_warn("text_effect", key.as_deref());
        }
        if has_grad {
            self.paint.snapshot_warn("text_gradient", key.as_deref());
        }
        if has_path {
            self.paint.snapshot_warn("text_path", key.as_deref());
        }
        let base_family: Arc<str> = {
            let n = &self.tree.nodes[i];
            let fam = if redacted {
                self.text.resolved_family(base_style.family)
            } else {
                n.text_layout()
                    .and_then(crate::text::resolved_family_of)
                    .or_else(|| self.text.resolved_family(base_style.family))
            };
            Arc::from(fam.as_deref().unwrap_or(self.text.families().0))
        };
        let mono_family: Arc<str> = Arc::from(
            self.text
                .resolved_family(crate::tok::Family::Mono)
                .as_deref()
                .unwrap_or(self.text.families().1),
        );

        let element_href: Option<Arc<str>> = if redacted {
            None
        } else {
            std::iter::successors(Some(i), |&idx| self.tree.nodes[idx].parent())
                .find_map(|idx| {
                    self.tree.nodes[idx]
                        .a11y
                        .more
                        .as_deref()
                        .and_then(|m| m.href.as_deref())
                        .and_then(|u| crate::open_url::check_href(u).ok())
                })
                .map(Arc::<str>::from)
        };

        let lands = {
            let n = &self.tree.nodes[i];
            self.motion.flights().iter().any(|f| f.lands(&n.path, n.key.as_deref()))
        };
        if !lands && let Some(m) = masked.as_ref() {
            self.snapshot_redacted_text_runs(i, &key, m, rest_origin, glide, inv_s, tk, o, color, clip, base_style, &base_family);
        } else if !lands {
            let n = &self.tree.nodes[i];
            if let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout()) {
                let reveal = if spec.cold.advance_in.is_none() {
                    self.motion.reveal_fade(node_id)
                } else {
                    None
                };
                let node_time = if reveal.is_some() { self.scene.store().node_time(node_id) } else { 0.0 };
                let has_hl_fg = spec.cold.highlights.iter().any(|h| h.fg.is_some());
                let em = if spec.spans.proof().is_paint_only() {
                    spec.style.size.max(spec.style.line_px())
                } else {
                    spec.spans
                        .iter()
                        .filter_map(|sp| sp.size)
                        .fold(spec.style.size.max(spec.style.line_px()), f32::max)
                };
                let elided = n.elided;
                let color_at = |cbyte: usize, default_c: Option<Color>| -> Option<Color> {
                    let mut c = default_c?;
                    if spec.spans.is_color_shared() {
                        let authored = elided.map_or(cbyte, |e| e.content(cbyte));
                        if let Some(sc) = spec.spans.color_at(authored) {
                            c = sc;
                        }
                    }
                    if let Some((a, b, sel_c)) = selected_ink && Self::byte_in_selected_ink(n, (a, b), cbyte) {
                        c = sel_c;
                    }
                    if has_hl_fg
                        && let Some(hc) = spec.cold.highlights.iter().rev().find_map(|h| {
                            let (a, b) = elided.map_or(
                                (h.start as usize, h.end as usize),
                                |e| e.mark(h.start as usize, h.end as usize, false),
                            );
                            (a..b).contains(&cbyte).then_some(h.fg).flatten()
                        })
                    {
                        c = hc;
                    }
                    if !link_fx.is_empty() && let Some(lc) = link_fx.glyph_color(cbyte as u32) {
                        c = lc;
                    }
                    if let Some(fade_rev) = reveal {
                        let a = fade_rev.alpha(cbyte as u32, node_time);
                        if a <= 0.0 {
                            return None;
                        }
                        c = scale_color_alpha(c, a);
                    }
                    Some(c)
                };
                let has_range_decos = !spec.cold.double_underlines.is_empty()
                    || !spec.cold.strikes.is_empty()
                    || !spec.cold.double_strikes.is_empty()
                    || !spec.cold.overlines.is_empty()
                    || !spec.cold.text_decorations.is_empty();
                let deco_at = |cbyte: usize, span_underline: bool| {
                    resolve_byte_deco(spec, elided, link_fx, has_range_decos, cbyte, span_underline)
                };
                let inline_links: Vec<(usize, usize, Arc<str>)> = if redacted || spec.cold.links.is_empty() {
                    Vec::new()
                } else {
                    spec.cold
                        .links
                        .iter()
                        .filter_map(|l| {
                            let url = selection::link_menu::link_url(spec, l)?;
                            let (a, b) = elided.map_or(
                                (l.start as usize, l.end as usize),
                                |e| e.mark(l.start as usize, l.end as usize, true),
                            );
                            (a < b).then(|| (a, b, Arc::<str>::from(url)))
                        })
                        .collect()
                };
                let link_at = |cbyte: usize| -> Option<Arc<str>> {
                    inline_links
                        .iter()
                        .find_map(|(a, b, url)| (*a..*b).contains(&cbyte).then(|| url.clone()))
                        .or_else(|| element_href.clone())
                };
                if let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
                    let flow = laid.view();
                    if let crate::text::TextFlow::Custom(custom) = flow {
                        let custom_origin = [rest_origin[0] + glide[0], rest_origin[1] + glide[1]];
                        let display = build_whole_display(spec, spec.display_str(n.input.as_deref()), elided);
                        custom::emit_custom_runs(
                            rec,
                            custom,
                            spec.max_lines as usize,
                            custom_origin,
                            tk,
                            inv_s,
                            clip,
                            Some(i),
                            &key,
                            &display,
                            base_style,
                            &base_family,
                            color,
                            o,
                            redacted,
                            false,
                            &color_at,
                            &deco_at,
                            &link_at,
                        );
                    } else {
                        for piece in flow.pieces_in(rows.start, rows.end) {
                            let piece_origin = [
                                rest_origin[0] + piece.x * tk + glide[0],
                                rest_origin[1] + piece.y * tk + glide[1],
                            ];
                            let band = if tk > 1e-4 {
                                let pad = 2.0 * em * s + 2.0;
                                (shown[0] - piece_origin[1]) / tk - pad..(shown[1] - piece_origin[1]) / tk + pad
                            } else {
                                f32::NEG_INFINITY..f32::INFINITY
                            };
                            let piece_lines = piece.line_range();
                            let (lo, hi) = line_band(piece.layout, &band);
                            let vis_lines = lo.max(piece_lines.start)..hi.min(piece_lines.end);
                            if vis_lines.is_empty() {
                                continue;
                            }
                            let spans_here = piece.spans(&spec.spans);
                            let drawn_spans = elided.map(|e| e.spans(&spans_here));
                            let spans = drawn_spans.as_deref().unwrap_or(&spans_here);
                            let display = build_piece_display(spec, spec.display_str(n.input.as_deref()), elided, &piece);
                            let base_line = flow.piece_line_offset(&piece);
                            emit_layout_runs(
                                rec,
                                piece.layout,
                                vis_lines,
                                base_line,
                                piece_origin,
                                tk,
                                inv_s,
                                clip,
                                Some(i),
                                &key,
                                &display,
                                Some(&piece),
                                base_style,
                                &base_family,
                                &mono_family,
                                spans,
                                color,
                                o,
                                redacted,
                                false,
                                false,
                                &color_at,
                                &deco_at,
                                &link_at,
                            );
                        }
                    }
                }
            }
        }

        // Collapsed caret highlights (above glyphs, non-blinking) and editing/browse carets.
        if !redacted {
            self.snapshot_highlight_carets(i, &key, r, s, inv_s, o, tk, gliding, origin, clip);
        }
        self.snapshot_text_carets(i, inv_s, o, color, clip, carets);

        if pushed_text_clip
            && let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut())
        {
            rec.pop_one();
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildSnapshotTextCoreExt {
    fn snapshot_leaf_text(&mut self, args: SnapshotTextArgs, link_fx: &selection::links::LinkFx, sel_ranges: &[(usize, usize, usize)], mark_ranges: &[(usize, usize, usize)]);
}
