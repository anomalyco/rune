//! Plain-text, inline-icon, and span geometry helpers retained when `text-selection` is disabled
//! outside unit-test builds so non-selectable text tooltips (`El::text_help`), named inline-icon
//! accessibility rects, `Runtime::text_offset_at`, `Runtime::text_at_in`, and plain-text
//! `El::on_hover_offset` keep working without compiling interactive selection, drag, clipboard, or
//! copy machinery. Text-input branches inside `node_glyph_offset_at` return `None` because
//! `text-edit` implies `text-selection` and is disabled here too.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_variables, clippy::too_many_arguments)]

use super::links::origin;
use super::positioned::PositionedTransform;
use crate::el::{ClipAxes, SubtreeTransform, TextSpec};
use crate::runtime::{
    AppDriver, Node, P_HOVER, P_SCALE, PresencePhase, RuntimeCore, Tx, anchor_index_live,
    group_factor, group_lit, is_3d_culled_or_singular, is_elided_inline_child, presented_rotate_x,
    presented_rotate_y, prop,
};
use crate::text::{INLINE_BOX, PillChip, PositionedItem, TextFlow, bare_icons_in_lines};

const BAND_OVERLAP_EPS: f32 = 1.0 / 64.0 + 1e-4;

#[inline]
fn dist_axis(lo: f32, hi: f32, v: f32) -> f32 {
    (lo - v).max(v - hi).max(0.0)
}

#[doc(hidden)] pub fn group_bands(
    boxes: &[(usize, [f32; 4])],
) -> Vec<(f32, f32, usize, usize)> {
    let mut bands: Vec<(f32, f32, usize, usize)> = Vec::new();
    for (k, &(_, r)) in boxes.iter().enumerate() {
        match bands.last_mut() {
            Some(b) if b.1 - r[1] > BAND_OVERLAP_EPS => {
                b.1 = b.1.max(r[3]);
                b.3 = k + 1;
            }
            _ => bands.push((r[1], r[3], k, k + 1)),
        }
    }
    bands
}

#[doc(hidden)] pub fn pick_band_text(
    boxes: &[(usize, [f32; 4])],
    bands: &[(f32, f32, usize, usize)],
    anchor: Option<usize>,
    x: f32,
    y: f32,
) -> Option<usize> {
    let rank = |&(j, r): &(usize, [f32; 4])| {
        let inside = x >= r[0] && x < r[2] && y >= r[1] && y < r[3];
        (
            !inside,
            dist_axis(r[0], r[2], x),
            dist_axis(r[1], r[3], y),
            Some(j) != anchor,
        )
    };
    bands
        .iter()
        .filter(|b| y >= b.0 && y < b.1)
        .flat_map(|b| boxes[b.2..b.3].iter().copied())
        .min_by(|p, q| {
            let (a, b) = (rank(p), rank(q));
            a.0.cmp(&b.0)
                .then_with(|| a.1.total_cmp(&b.1))
                .then_with(|| a.2.total_cmp(&b.2))
                .then_with(|| a.3.cmp(&b.3))
        })
        .map(|(j, _)| j)
}

#[inline]
fn drawn(n: &Node, a: u32, b: u32) -> (u32, u32) {
    let (a, b) = n.elided.map_or((a as usize, b as usize), |e| {
        e.mark(a as usize, b as usize, true)
    });
    (a as u32, b as u32)
}

#[inline]
fn layout_len(n: &Node, spec: &TextSpec) -> usize {
    let len = spec.display_str(n.input.as_deref()).len();
    n.elided.map_or(len, |e| e.drawn_len(len))
}

fn push_replaced_inline_boxes(
    n: &Node,
    spec: &TextSpec,
    flow: TextFlow<'_>,
    a: usize,
    b: usize,
    ox: f32,
    oy: f32,
    px: f32,
    k: usize,
    out: &mut Vec<(usize, [f32; 4])>,
) {
    if spec.cold.inline_boxes.is_empty() || spec.cold.source.is_none() || a >= b {
        return;
    }
    let content = spec.display_str(n.input.as_deref());
    for piece in flow.pieces() {
        for li in piece.line_range() {
            let Some(line) = piece.layout.get(li) else {
                continue;
            };
            for item in line.items() {
                let PositionedItem::InlineBox(ib) = item else {
                    continue;
                };
                if ib.id & INLINE_BOX == 0 || ib.width <= 0.0 {
                    continue;
                }
                let Some(meta) = piece.layout.inline_boxes().find(|m| m.id == ib.id) else {
                    continue;
                };
                let at = piece.content(meta.index);
                if at < a || at >= b {
                    continue;
                }
                let orig_at = n.elided.map_or(at, |e| e.content(at));
                if content
                    .get(orig_at..)
                    .is_some_and(|s| s.starts_with('\u{2060}'))
                {
                    out.push((
                        k,
                        [
                            ox + (piece.x + ib.x) / px,
                            oy + (piece.y + ib.y) / px,
                            ox + (piece.x + ib.x + ib.width) / px,
                            oy + (piece.y + ib.y + ib.height) / px,
                        ],
                    ));
                }
            }
        }
    }
}

#[inline]
fn is_whitespace_cluster(drawn: &str, a: usize, b: usize) -> bool {
    drawn
        .get(a..b)
        .is_some_and(|s| s.chars().all(char::is_whitespace))
}

fn flow_glyph_byte(
    drawn: &str,
    flow: TextFlow<'_>,
    px: f32,
    py: f32,
    da_hint: usize,
) -> Option<(usize, usize)> {
    let contains = |a: usize, b: usize| -> bool {
        flow.range_boxes(a, b, true)
            .into_iter()
            .any(|(bb, _)| px >= bb.x0 && px <= bb.x1 && py >= bb.y0 && py <= bb.y1)
    };
    if da_hint < drawn.len() && drawn.is_char_boundary(da_hint) {
        let db = rune_text::segmenter::next_grapheme_boundary(drawn, da_hint);
        if db > da_hint && contains(da_hint, db) {
            return (!is_whitespace_cluster(drawn, da_hint, db)).then_some((da_hint, db));
        }
    }
    if da_hint > 0 && da_hint <= drawn.len() && drawn.is_char_boundary(da_hint) {
        let prev = rune_text::segmenter::prev_grapheme_boundary(drawn, da_hint);
        if prev < da_hint && contains(prev, da_hint) {
            return (!is_whitespace_cluster(drawn, prev, da_hint)).then_some((prev, da_hint));
        }
    }
    None
}

fn project_static_source_byte(spec: &TextSpec, ca: usize, cb: usize) -> Option<usize> {
    if let Some(src) = spec.cold.source.as_deref() {
        let (sa, _) = src.inner_source_range(ca as u32, cb as u32)?;
        let sa = sa as usize;
        (sa < src.text.len() && src.text.is_char_boundary(sa)).then_some(sa)
    } else {
        Some(ca)
    }
}

impl RuntimeCore {
    #[doc(hidden)] pub fn is_text_hidden(&self, i: usize) -> bool {
        let mut cur = Some(i);
        let mut opacity = 1.0_f32;
        let mut layer_opacity = 1.0_f32;
        while let Some(j) = cur {
            if is_elided_inline_child(&self.tree.nodes, j) {
                return true;
            }
            let n = &self.tree.nodes[j];
            if n.hidden() || n.vis.opacity <= 0.001 || n.vis.layer_opacity <= 0.001 {
                return true;
            }
            layer_opacity *= n.vis.layer_opacity;
            if layer_opacity <= 0.001 {
                return true;
            }
            if let Some(a) = &n.above {
                let resolved = if a.rect.is_some() {
                    a.explicit_target().is_some()
                } else {
                    anchor_index_live(&self.tree.nodes, j, a, |idx| self.subtree_exiting(idx))
                        .is_some()
                };
                if !resolved
                    && !(self.subtree_exiting(j)
                        && self.paint.last_anchor_targets.contains_key(&n.id))
                {
                    return true;
                }
            }
            if let Some(p) = self.scene.presented(n.id) {
                let mut own = p.opacity;
                if own <= 0.001 {
                    let entering = p.phase == PresencePhase::Entering
                        && (self.scene.store().is_moving(n.id, prop::PRESENCE)
                            || self.scene.store().is_moving(n.id, prop::PRESENCE_OPACITY));
                    if !entering {
                        return true;
                    }
                    own = self
                        .scene
                        .get(n.id, prop::OPACITY)
                        .unwrap_or(n.vis.opacity)
                        .clamp(0.0, 1.0);
                }
                if n.vis.group_opacity.is_some() {
                    let parent_group =
                        std::iter::successors(n.parent(), |&k| self.tree.nodes[k].parent())
                            .find(|&k| {
                                let an = &self.tree.nodes[k];
                                an.vis.tracks_hover_paint() || an.vis_flags.hover_group()
                            })
                            .map_or(0.0, |k| {
                                self.scene
                                    .get(self.tree.nodes[k].id, P_HOVER)
                                    .unwrap_or(0.0)
                                    .clamp(0.0, 1.0)
                            });
                    own *= group_factor(
                        &self.scene,
                        self.kbd.focus.keyboard(),
                        self.kbd.focus.path(),
                        n,
                        group_lit(&self.scene, n, parent_group),
                    );
                }
                opacity *= own;
                if opacity <= 0.001 {
                    return true;
                }
                let static_k = if n.scale_track() {
                    self.scene.get(n.id, P_SCALE).unwrap_or(n.static_scale)
                } else {
                    n.static_scale
                };
                if (p.transform.scale.x * static_k).abs() <= 1e-6
                    || (p.transform.scale.y * static_k).abs() <= 1e-6
                    || n.vis
                        .cold
                        .get()
                        .and_then(|c| c.affine.as_deref())
                        .is_some_and(SubtreeTransform::is_singular)
                    || is_3d_culled_or_singular(
                        presented_rotate_x(&self.scene, n),
                        presented_rotate_y(&self.scene, n),
                        &n.vis,
                    )
                {
                    return true;
                }
                let [wf, hf] = crate::runtime::motion::tracks::size_frac(&self.scene, n);
                let pw = p.rect.w * wf.unwrap_or(1.0);
                let ph = p.rect.h * hf.unwrap_or(1.0);
                if !p.mask.is_none() {
                    let mw = pw - p.mask.inset.0[0] - p.mask.inset.0[2];
                    let mh = ph - p.mask.inset.0[1] - p.mask.inset.0[3];
                    if mw <= 0.0 || mh <= 0.0 {
                        return true;
                    }
                }
                if j != i {
                    let axes =
                        if n.vis.clip_radius.is_some() || n.collapsing() || n.scroll.is_some() {
                            Some(ClipAxes::Both)
                        } else {
                            n.vis.clip.map(|_| n.vis.clip_axes)
                        };
                    if let Some(axes) = axes
                        && ((axes.x() && pw <= 0.0) || (axes.y() && ph <= 0.0))
                    {
                        return true;
                    }
                } else {
                    let self_clips = n.vis.clip_radius.is_some()
                        || n.collapsing()
                        || n.elided.is_some()
                        || n.text().is_some_and(|t| t.truncate || t.truncate_fade);
                    if self_clips {
                        let ins = self.tree.tables.node_inset(n);
                        let cw = pw - ins[0] - ins[2];
                        let ch = ph - ins[1] - ins[3];
                        let empty_auto_width = cw <= 0.0
                            && ch > 0.0
                            && n.vis.clip_radius.is_none()
                            && !n.collapsing()
                            && n.text().is_some_and(|t| t.content_str().is_empty());
                        if ch <= 0.0 || (cw <= 0.0 && !empty_auto_width) {
                            return true;
                        }
                    }
                }
            }
            cur = n.parent();
        }
        false
    }

    #[doc(hidden)] pub fn shown_box(&self, j: usize) -> Option<[f32; 4]> {
        if self.is_text_hidden(j) {
            return None;
        }
        let r = self.drawn_box(j);
        if !self.tree.built || self.paint.inh_scratch.len() != self.tree.nodes.len() {
            return Some(r);
        }
        if self
            .paint
            .drawn
            .get(j)
            .is_none_or(|d| d[2] <= 0.0 || d[3] <= 0.0)
        {
            return None;
        }
        let c = self.presented_clip_for(
            j,
            self.screen_clip_of_parent(Some(j))
                .map(|v| v / self.env.scale),
            true,
        );
        let v = [
            r[0].max(c[0]),
            r[1].max(c[1]),
            r[2].min(c[2]),
            r[3].min(c[3]),
        ];
        (v[0] < v[2] && v[1] < v[3]).then_some(v)
    }

    #[doc(hidden)] pub fn inline_icon_boxes(&self, i: usize, rect: [f32; 4]) -> Vec<(usize, [f32; 4])> {
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(laid)) = (n.text_spec(), n.text_layout()) else {
            return Vec::new();
        };
        let said = |p: &PillChip| {
            p.bare
                .as_deref()
                .is_some_and(|b| b.help.is_some() || (b.replace.is_none() && b.label.is_some()))
        };
        if !spec.cold.pills.iter().any(said) {
            return Vec::new();
        }
        let flow = laid.view();
        let s = self.env.scale;
        let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0);
        let ins = self.tree.tables.node_inset(n);
        let [ox, oy] = origin(ins, spec, flow, rect, s, z);
        let single_line = n.input.as_deref().is_some_and(|input| input.single_line);
        let scroll_x = if single_line { self.edit.input_scroll.get(n.path.as_str()).copied().unwrap_or(0.0) * z } else { 0.0 };
        let field_x = single_line.then(|| {
            let x0 = rect[0] + ins[0] * z;
            (x0, (rect[2] - ins[2] * z).max(x0))
        });
        let px = s / z.max(1e-4);
        let (mut out, mut found) = (Vec::new(), Vec::new());
        for piece in flow.pieces() {
            let pills_here = piece.pills(&spec.cold.pills);
            let drawn_pills = n.elided.map(|e| e.pills(&pills_here));
            let pills = drawn_pills.as_deref().unwrap_or(&pills_here);
            found.clear();
            bare_icons_in_lines(
                piece.layout,
                piece.line_range(),
                pills,
                s,
                [piece.x, piece.y],
                &mut found,
            );
            for &(k, at, size) in &found {
                if !said(&pills[k]) {
                    continue;
                }
                let k = if let Some(e) = n.elided {
                    let Some((orig, _)) = spec
                        .cold
                        .pills
                        .iter()
                        .enumerate()
                        .filter(|(_, p)| e.pill_range(p.start as usize, p.end as usize).is_some())
                        .nth(k)
                    else {
                        continue;
                    };
                    orig
                } else if piece.is_whole() {
                    k
                } else {
                    let start = piece.content(pills[k].start as usize) as u32;
                    let Some(k) = spec
                        .cold
                        .pills
                        .iter()
                        .position(|p| p.start == start && said(p))
                    else {
                        continue;
                    };
                    k
                };
                let mut r = [
                    ox + at[0] / px - scroll_x,
                    oy + at[1] / px,
                    ox + (at[0] + size[0]) / px - scroll_x,
                    oy + (at[1] + size[1]) / px,
                ];
                if let Some((cx0, cx1)) = field_x {
                    r = [r[0].max(cx0), r[1].max(rect[1]), r[2].min(cx1), r[3].min(rect[3])];
                    if !(r[2] > r[0] && r[3] > r[1]) {
                        continue;
                    }
                }
                out.push((k, r));
            }
        }
        out
    }

    #[doc(hidden)] pub fn span_boxes_indexed(
        &self,
        n: &Node,
        rect: [f32; 4],
        z: f32,
        spans: impl IntoIterator<Item = (usize, u32, u32)>,
    ) -> Vec<(usize, [f32; 4])> {
        let mut spans = spans.into_iter().peekable();
        if spans.peek().is_none() {
            return Vec::new();
        }
        let Some(spec) = n.text() else {
            return Vec::new();
        };
        let ins = self.tree.tables.node_inset(n);
        if let Some(pt) = spec.positioned() {
            let tf = PositionedTransform::from_window_box(ins, pt, rect, z);
            let mut out = Vec::with_capacity(spans.size_hint().0);
            for (k, start, end) in spans {
                pt.for_each_range_box(start as usize, end as usize, |r| {
                    out.push((k, tf.rect_x0y0x1y1(r)));
                });
            }
            return out;
        }
        let Some(laid) = n.text_layout() else {
            return Vec::new();
        };
        let flow = laid.view();
        let s = self.env.scale;
        let [ox, oy] = origin(ins, spec, flow, rect, s, z);
        let px = s / z.max(1e-4);
        let len = layout_len(n, spec);
        let mut out = Vec::with_capacity(spans.size_hint().0);
        for (k, start, end) in spans {
            let (a, b) = drawn(n, start, end);
            let (a, b) = ((a as usize).min(len), (b as usize).min(len));
            for (bb, _) in flow.range_boxes(a, b, false) {
                out.push((
                    k,
                    [
                        ox + bb.x0 / px,
                        oy + bb.y0 / px,
                        ox + bb.x1 / px,
                        oy + bb.y1 / px,
                    ],
                ));
            }
            push_replaced_inline_boxes(n, spec, flow, a, b, ox, oy, px, k, &mut out);
        }
        out
    }

    #[doc(hidden)] pub fn text_index_at(&self, i: usize, x: f32, y: f32) -> Option<usize> {
        let n = &self.tree.nodes[i];
        let spec = n.text()?;
        let z = self
            .paint
            .drawn_scale
            .get(i)
            .copied()
            .unwrap_or(1.0)
            .max(1e-4);
        let (rect, x, y) = self.unturned_box_and_point(i, x, y);
        let ins = self.tree.tables.node_inset(n);
        if let Some(pt) = spec.positioned() {
            let tf = PositionedTransform::from_window_box(ins, pt, rect, z);
            let [sx, sy] = tf.to_source(x, y)?;
            return Some(pt.hit(sx, sy).0);
        }
        let flow = n.text_layout()?.view();
        let s = self.env.scale;
        let [ox, oy] = origin(ins, spec, flow, rect, s, z);
        let px = s / z;
        let at = flow.hit((x - ox) * px, (y - oy) * px).index;
        Some(
            n.elided
                .map_or(at, |e| e.content(at))
                .min(spec.content_str().len()),
        )
    }

    #[doc(hidden)] pub fn node_glyph_offset_at(
        &self,
        i: usize,
        x: f32,
        y: f32,
    ) -> Option<usize> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let n = self.tree.nodes.get(i)?;
        if n.is_secure() || self.tree.node_is_secure(i) || n.input.is_some() {
            return None;
        }
        let spec = n.text()?;
        if spec.redacted {
            return None;
        }
        let content = spec.display_str(None);
        if content.is_empty() {
            return None;
        }
        let z = self
            .paint
            .drawn_scale
            .get(i)
            .copied()
            .unwrap_or(1.0)
            .max(1e-4);
        let (rect, ux, uy) = self.unturned_box_and_point(i, x, y);
        let ins = self.tree.tables.node_inset(n);
        if let Some(pt) = spec.positioned() {
            let tf = PositionedTransform::from_window_box(ins, pt, rect, z);
            let [sx, sy] = tf.to_source(ux, uy)?;
            let (_, Some(da)) = pt.hit(sx, sy) else {
                return None;
            };
            if da >= content.len() || !content.is_char_boundary(da) {
                return None;
            }
            let db = rune_text::segmenter::next_grapheme_boundary(content, da);
            if db <= da || is_whitespace_cluster(content, da, db) {
                return None;
            }
            let mut inside = false;
            pt.for_each_range_box(da, db, |r| {
                if sx >= r[0] && sx <= r[0] + r[2] && sy >= r[1] && sy <= r[1] + r[3] {
                    inside = true;
                }
            });
            return inside
                .then(|| project_static_source_byte(spec, da, db))
                .flatten();
        }
        let flow = n.text_layout()?.view();
        let s = self.env.scale;
        let [ox, oy] = origin(ins, spec, flow, rect, s, z);
        let px_scale = s / z;
        let (px, py) = ((ux - ox) * px_scale, (uy - oy) * px_scale);
        let at = flow.hit(px, py);
        let da_hint = at.before.unwrap_or(at.index);
        let (ca, cb) = if let Some(elision) = n.elided {
            let drawn = elision.drawn_text(spec, content);
            let (da, _) = flow_glyph_byte(&drawn, flow, px, py, da_hint)?;
            if da >= elision.head && da < elision.after() {
                return None;
            }
            let ca = elision.content(da);
            if ca >= content.len() || !content.is_char_boundary(ca) {
                return None;
            }
            let cb = rune_text::segmenter::next_grapheme_boundary(content, ca);
            if cb <= ca || is_whitespace_cluster(content, ca, cb) {
                return None;
            }
            (ca, cb)
        } else {
            flow_glyph_byte(content, flow, px, py, da_hint)?
        };
        project_static_source_byte(spec, ca, cb)
    }

    #[doc(hidden)] pub fn dispatch_text_hover_offset(
        &mut self,
        app: &mut dyn AppDriver,
        path: &str,
        offset: Option<usize>,
        tx: &mut Tx,
    ) -> bool {
        let gone = if offset.is_none() {
            self.pointer.text_hover.take_gone(path)
        } else {
            None
        };
        let live = self.node_index(path).and_then(|i| {
            if offset.is_some() && (self.node_disabled(i) || !self.allowed(i)) {
                return None;
            }
            self.tree.nodes[i].text_spec()?.cold.on_hover_offset.clone()
        });
        let exiting = || {
            offset
                .is_none()
                .then(|| {
                    self.tree
                        .find_path(path, |_| true)
                        .and_then(|i| self.tree.nodes[i].text_spec()?.cold.on_hover_offset.clone())
                })
                .flatten()
        };
        let Some(f) = live.or(gone).or_else(exiting) else {
            return false;
        };
        (f.0)(app.states(), offset, tx);
        true
    }
}
