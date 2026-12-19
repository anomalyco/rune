//! Hit-testing, endpoint ordering, and clipped caret/line/range geometry for the embedding-host
//! virtual-list selection bridge (`#4291`).

use std::cmp::Ordering;

use crate::Direction;
use crate::runtime::selectable::virtual_selection::EndRef;
use crate::runtime::{RuntimeCore, intersect, links};
use rune_text::{Flow, TextFlow};

use super::types::{
    VirtualEndpointGeometry, VirtualEndpointState, VirtualRangeGeometry, VirtualSelectionAffinity,
    VirtualSelectionEndpoint, VirtualSelectionHit, VirtualSelectionQuery, VirtualSelectionRect,
};

/// Default caret bar width in logical view points (matches `platform::ios::text::geometry`).
const CARET_WIDTH: f32 = 2.0;

#[derive(Clone, Copy)]
#[doc(hidden)] pub enum ResolvedEndpoint {
    Mounted { list_node: usize, row_index: usize, node: usize, clamped_byte: usize },
    Unmounted { list_node: usize, row_index: usize },
    Missing,
}

impl ResolvedEndpoint {
    #[inline]
    #[doc(hidden)] pub fn state(self) -> VirtualEndpointState {
        match self {
            Self::Mounted { .. } => VirtualEndpointState::Mounted,
            Self::Unmounted { .. } => VirtualEndpointState::Unmounted,
            Self::Missing => VirtualEndpointState::Missing,
        }
    }
}

fn find_line_for_cursor<'a>(
    layout: &'a crate::text::BrokenParagraph,
    at: usize,
    affinity: crate::text::Affinity,
) -> Option<crate::text::LineView<'a>> {
    let mut last: Option<crate::text::LineView<'a>> = None;
    for (li, line) in layout.lines().enumerate() {
        let range = line.text_range();
        if range.start > range.end {
            continue;
        }
        if at < range.end {
            if at == range.start
                && li > 0
                && affinity == crate::text::Affinity::Upstream
                && let Some(prev) = layout.get(li - 1)
                && prev.break_reason() != crate::text::BreakReason::Explicit
            {
                return Some(prev);
            }
            return Some(line);
        }
        last = Some(line);
    }
    last
}

fn cluster_rtl(
    layout: &crate::text::BrokenParagraph,
    at: usize,
    affinity: crate::text::Affinity,
    fallback_rtl: bool,
) -> bool {
    let probe = if affinity == crate::text::Affinity::Upstream {
        at.checked_sub(1).unwrap_or(at)
    } else {
        at
    };
    if let Some(cl) = layout.cluster_at_byte(probe) {
        return cl.is_rtl();
    }
    if let Some(prev) = at.checked_sub(1)
        && let Some(cl) = layout.cluster_at_byte(prev)
    {
        return cl.is_rtl();
    }
    fallback_rtl
}

fn direction_at_byte(flow: TextFlow<'_>, byte: usize, affinity: crate::text::Affinity) -> Direction {
    let rtl = match flow {
        TextFlow::Custom(_) => false,
        TextFlow::Columns(cl) => cluster_rtl(&cl.layout, byte, affinity, cl.layout.is_rtl()),
        TextFlow::Single(_) | TextFlow::Paragraphs(_) => {
            let p = flow.piece_at(byte);
            let base = p.flow == Flow::Rtl;
            if p.is_blank() {
                base
            } else {
                cluster_rtl(p.layout, p.shaped(byte), affinity, base)
            }
        }
    };
    if rtl { Direction::Rtl } else { Direction::Ltr }
}

fn line_x_bounds(flow: TextFlow<'_>, byte: usize, affinity: crate::text::Affinity) -> Option<(f32, f32)> {
    match flow {
        TextFlow::Custom(c) => c.line_x_bounds(byte, affinity),
        TextFlow::Columns(cl) => {
            let line = find_line_for_cursor(&cl.layout, byte, affinity)?;
            let m = line.metrics();
            let col_x = cl.column_for_byte(byte, affinity).map_or(0.0, |c| c.x);
            let x0 = col_x + m.inline_min_coord + m.offset;
            Some((x0, x0 + m.advance.max(0.0)))
        }
        TextFlow::Single(_) | TextFlow::Paragraphs(_) => {
            let p = flow.piece_at(byte);
            if p.is_blank() {
                let x = flow.blank_start(&p, 0.0);
                return Some((x, x));
            }
            let line = find_line_for_cursor(p.layout, p.shaped(byte), affinity)?;
            let m = line.metrics();
            let x0 = p.x + m.inline_min_coord + m.offset;
            Some((x0, x0 + m.advance.max(0.0)))
        }
    }
}

fn node_direction(flow: TextFlow<'_>, byte: usize) -> Direction {
    let rtl = match flow {
        TextFlow::Custom(_) => false,
        TextFlow::Columns(cl) => cl.layout.is_rtl(),
        TextFlow::Single(_) | TextFlow::Paragraphs(_) => flow.piece_at(byte).flow == Flow::Rtl,
    };
    if rtl { Direction::Rtl } else { Direction::Ltr }
}

fn clip_xywh(r: [f32; 4], clip: [f32; 4], zoom: f32) -> Option<[f32; 4]> {
    let c = intersect(r, clip);
    (c[2] > c[0] && c[3] > c[1]).then_some([
        c[0] * zoom,
        c[1] * zoom,
        (c[2] - c[0]) * zoom,
        (c[3] - c[1]) * zoom,
    ])
}

impl RuntimeCore {
    /// Resolves `group` (full tree path, key, or key path) to a live `El::selection_group(true)`
    /// node index.
    #[doc(hidden)] pub fn resolve_selection_group(&self, group: &str) -> Option<usize> {
        if group.is_empty() {
            return None;
        }
        let idx = self
            .selection_live(group)
            .or_else(|| self.live_named(None, group))?;
        self.tree.nodes[idx].selection_group().then_some(idx)
    }

    /// Resolves `ep` against the current committed tree without building any unmounted row.
    #[doc(hidden)] pub fn resolve_host_endpoint(&self, ep: &VirtualSelectionEndpoint) -> ResolvedEndpoint {
        self.resolve_host_endpoint_with_state(ep, None)
    }

    pub(super) fn resolve_host_endpoint_with_state(
        &self,
        ep: &VirtualSelectionEndpoint,
        state: Option<crate::states::StatesRef<'_>>,
    ) -> ResolvedEndpoint {
        let Some(list_node) = self.selection_live(ep.list_path()) else {
            return ResolvedEndpoint::Missing;
        };
        let Some(v) = self.commit.virtuals.get(ep.list_path()) else {
            return ResolvedEndpoint::Missing;
        };
        if v.selection.scope.inert || v.selection.scope.selection_off {
            return ResolvedEndpoint::Missing;
        }
        let row_index = match state {
            Some(s) => v.index_of_with_source(ep.row_key(), s),
            None => v.index_of(ep.row_key()),
        };
        let Some(row_index) = row_index else {
            return ResolvedEndpoint::Missing;
        };
        if !v.is_mounted(row_index) {
            return ResolvedEndpoint::Unmounted { list_node, row_index };
        }
        let full = ep.full_path();
        let Some(node) = self.selection_live(&full).filter(|&i| self.is_selectable(i)) else {
            return ResolvedEndpoint::Missing;
        };
        let content = self.content_of(node);
        let clamped_byte = content.floor_char_boundary(ep.byte_offset().min(content.len()));
        ResolvedEndpoint::Mounted { list_node, row_index, node, clamped_byte }
    }

    /// Clipped hit-test of window point `(window_x, window_y)` (after zoom) to an element-addressed
    /// endpoint inside selection group `group`. Returns `None` over no mounted virtual-list
    /// selectable text, clipped-out text, or non-finite coordinates.
    #[doc(hidden)] pub fn virtual_selection_hit_test(
        &self,
        group: &str,
        window_x: f32,
        window_y: f32,
    ) -> Option<VirtualSelectionHit> {
        if !window_x.is_finite() || !window_y.is_finite() {
            return None;
        }
        let g = self.resolve_selection_group(group)?;
        let zoom = self.host.zoom.k.max(1e-4);
        let (x, y) = (window_x / zoom, window_y / zoom);
        let viewport = [0.0, 0.0, self.viewport.0, self.viewport.1];
        if x < viewport[0] || x > viewport[2] || y < viewport[1] || y > viewport[3] {
            return None;
        }
        // Traverse in reverse tree order so topmost overlapping nodes (e.g. sticky headers) win.
        for j in self.group_texts(g).into_iter().rev() {
            let Some(shown) = self.shown_box(j) else { continue };
            let vis = intersect(shown, viewport);
            if vis[0] >= vis[2] || vis[1] >= vis[3] {
                continue;
            }
            if x < vis[0] || x > vis[2] || y < vis[1] || y > vis[3] {
                continue;
            }
            let n = &self.tree.nodes[j];
            let Some(spec) = n.text_spec() else { continue };
            let z = self.paint.drawn_scale.get(j).copied().unwrap_or(1.0).max(1e-4);
            let (rect, ux, uy) = self.unturned_box_and_point(j, x, y);
            if ux < rect[0] || ux > rect[2] || uy < rect[1] || uy > rect[3] {
                continue;
            }
            let (raw_byte, affinity, direction) = if let Some(pt) = spec.positioned() {
                let tf = super::super::positioned::PositionedTransform::from_window_box(self.tree.tables.node_inset(n), pt, rect, z);
                let Some([sx, sy]) = tf.to_source(ux, uy) else { continue };
                let at = pt.hit(sx, sy).0.min(pt.len());
                let clamped = spec.content_str().floor_char_boundary(at);
                (clamped, VirtualSelectionAffinity::Downstream, Direction::Ltr)
            } else {
                let Some(laid) = n.text_layout() else { continue };
                let flow = laid.view();
                let s = self.env.scale;
                let [ox, oy] = links::origin(self.tree.tables.node_inset(n), spec, flow, rect, s, z);
                let px = s / z;
                let hit = flow.hit((ux - ox) * px, (uy - oy) * px);
                let mapped = n.elided.map_or(hit.index, |e| e.content(hit.index));
                let clamped = spec.content.floor_char_boundary(mapped.min(spec.content.len()));
                let dir = direction_at_byte(flow, hit.index.min(spec.content.len()), hit.side);
                (clamped, VirtualSelectionAffinity::from_affinity(hit.side), dir)
            };
            let Some(ve) = self.virtual_end_of(EndRef::Mounted(j), raw_byte) else {
                continue;
            };
            return Some(VirtualSelectionHit {
                endpoint: VirtualSelectionEndpoint::from_virtual_end(&ve, raw_byte),
                affinity,
                direction,
            });
        }
        None
    }

    /// Compares two virtual-list endpoints in document order without building unmounted rows.
    ///
    /// - Distinct rows: compares `v.index_of(row_key)` (after validating mounted `child_path`s).
    /// - Same row, distinct `child_path`s: compares pre-order tree index when mounted, or returns
    ///   [`VirtualSelectionQuery::Unmounted`] when unmounted.
    /// - Same `(list_path, row_key, child_path)`: compares UTF-8 byte offsets (clamped to char
    ///   boundaries when mounted).
    /// - Distinct lists in the same `selection_group`: compares list node order.
    #[doc(hidden)] pub fn compare_virtual_endpoints(
        &self,
        a: &VirtualSelectionEndpoint,
        b: &VirtualSelectionEndpoint,
    ) -> VirtualSelectionQuery<Ordering> {
        self.compare_virtual_endpoints_with_state(a, b, None)
    }

    #[doc(hidden)] pub fn compare_virtual_endpoints_with_app(
        &self,
        app: &dyn crate::runtime::ViewDriver,
        a: &VirtualSelectionEndpoint,
        b: &VirtualSelectionEndpoint,
    ) -> VirtualSelectionQuery<Ordering> {
        self.compare_virtual_endpoints_with_state(a, b, Some(app.states_ref()))
    }

    pub(super) fn compare_virtual_endpoints_with_state(
        &self,
        a: &VirtualSelectionEndpoint,
        b: &VirtualSelectionEndpoint,
        state: Option<crate::states::StatesRef<'_>>,
    ) -> VirtualSelectionQuery<Ordering> {
        let ra = self.resolve_host_endpoint_with_state(a, state);
        let rb = self.resolve_host_endpoint_with_state(b, state);
        let (la, ia) = match ra {
            ResolvedEndpoint::Mounted { list_node, row_index, .. }
            | ResolvedEndpoint::Unmounted { list_node, row_index } => (list_node, row_index),
            ResolvedEndpoint::Missing => return VirtualSelectionQuery::Missing,
        };
        let (lb, ib) = match rb {
            ResolvedEndpoint::Mounted { list_node, row_index, .. }
            | ResolvedEndpoint::Unmounted { list_node, row_index } => (list_node, row_index),
            ResolvedEndpoint::Missing => return VirtualSelectionQuery::Missing,
        };
        if a.list_path() != b.list_path() {
            let ga = self.commit.virtuals.get(a.list_path()).and_then(|v| v.selection.scope.group_path.as_deref());
            let gb = self.commit.virtuals.get(b.list_path()).and_then(|v| v.selection.scope.group_path.as_deref());
            return if ga.is_some() && ga == gb {
                VirtualSelectionQuery::Ready(la.cmp(&lb))
            } else {
                VirtualSelectionQuery::Missing
            };
        }
        if ia != ib {
            return VirtualSelectionQuery::Ready(ia.cmp(&ib));
        }
        if a.child_path() == b.child_path() {
            let ord = match (ra, rb) {
                (
                    ResolvedEndpoint::Mounted { clamped_byte: ba, .. },
                    ResolvedEndpoint::Mounted { clamped_byte: bb, .. },
                ) => ba.cmp(&bb),
                _ => a.byte_offset().cmp(&b.byte_offset()),
            };
            return VirtualSelectionQuery::Ready(ord);
        }
        match (ra, rb) {
            (ResolvedEndpoint::Mounted { node: na, .. }, ResolvedEndpoint::Mounted { node: nb, .. }) => {
                VirtualSelectionQuery::Ready(na.cmp(&nb))
            }
            _ => VirtualSelectionQuery::Unmounted,
        }
    }

    /// Clipped caret and visual line geometry for `endpoint` in window points (after zoom),
    /// returning `Unmounted` vs `Missing` when the row is unmounted or its key/node is gone.
    #[doc(hidden)] pub fn virtual_selection_endpoint_geometry(
        &self,
        app: &dyn crate::runtime::ViewDriver,
        endpoint: &VirtualSelectionEndpoint,
        affinity: VirtualSelectionAffinity,
    ) -> VirtualSelectionQuery<VirtualEndpointGeometry> {
        let (node, clamped_byte) = match self.resolve_host_endpoint_with_state(endpoint, Some(app.states_ref())) {
            ResolvedEndpoint::Mounted { node, clamped_byte, .. } => (node, clamped_byte),
            ResolvedEndpoint::Unmounted { .. } => return VirtualSelectionQuery::Unmounted,
            ResolvedEndpoint::Missing => return VirtualSelectionQuery::Missing,
        };
        let n = &self.tree.nodes[node];
        let Some(spec) = n.text_spec() else {
            return VirtualSelectionQuery::Missing;
        };
        let valid = self.tree.built && self.paint.drawn.len() == self.tree.nodes.len();
        let rect = if valid { self.drawn_box(node) } else { n.target };
        let z = if valid {
            self.paint.drawn_scale.get(node).copied().unwrap_or(1.0).max(1e-4)
        } else {
            1.0
        };
        let clip = self.node_visible_clip(node, None);
        let zoom = self.host.zoom.k;
        let zero_drawn = valid && self.paint.drawn.get(node).is_none_or(|d| d[2] <= 0.0 || d[3] <= 0.0);

        if let Some(pt) = spec.positioned() {
            let tf = super::super::positioned::PositionedTransform::from_window_box(self.tree.tables.node_inset(n), pt, rect, z);
            let Some(c) = pt.caret(clamped_byte.min(pt.len())) else {
                return VirtualSelectionQuery::Ready(VirtualEndpointGeometry {
                    caret_rect: [0.0; 4],
                    line_rect: [0.0; 4],
                    visible: false,
                    direction: Direction::Ltr,
                    affinity,
                    clamped_byte_offset: clamped_byte,
                });
            };
            let cx = tf.ox + c[0] * tf.sx;
            let cy0 = tf.oy + c[1] * tf.sy;
            let cy1 = cy0 + (c[3] * tf.sy).max(1.0);
            let (caret_rect, line_rect, visible) =
                finish_endpoint_rects(cx, cy0, cy1, rect[0], rect[2], clip, zoom, z, zero_drawn);
            return VirtualSelectionQuery::Ready(VirtualEndpointGeometry {
                caret_rect,
                line_rect,
                visible,
                direction: Direction::Ltr,
                affinity,
                clamped_byte_offset: clamped_byte,
            });
        }

        let Some(laid) = n.text_layout() else {
            return VirtualSelectionQuery::Missing;
        };
        let flow = laid.view();
        let s = self.env.scale;
        let [ox, oy] = links::origin(self.tree.tables.node_inset(n), spec, flow, rect, s, z);
        let drawn_byte = n.elided.map_or(clamped_byte, |e| e.range(clamped_byte, clamped_byte).0);
        let aff = affinity.to_affinity();
        let bb = flow.caret(drawn_byte, aff, 0.0);
        let cx = ox + (bb.x0 / s) * z;
        let (ly0_px, ly1_px) = flow.line_bounds(drawn_byte, aff);
        let cy0 = oy + (if bb.y1 > bb.y0 { bb.y0 } else { ly0_px } / s) * z;
        let cy1 = if bb.y1 > bb.y0 {
            oy + (bb.y1 / s) * z
        } else if ly1_px > ly0_px {
            oy + (ly1_px / s) * z
        } else {
            cy0 + spec.style.line_px() * z
        };
        let (lx0, lx1) = line_x_bounds(flow, drawn_byte, aff)
            .map(|(a, b)| (ox + (a / s) * z, ox + (b / s) * z))
            .unwrap_or((rect[0], rect[2]));
        let direction = direction_at_byte(flow, drawn_byte, aff);
        let (caret_rect, line_rect, visible) =
            finish_endpoint_rects(cx, cy0, cy1, lx0, lx1, clip, zoom, z, zero_drawn);

        VirtualSelectionQuery::Ready(VirtualEndpointGeometry {
            caret_rect,
            line_rect,
            visible,
            direction,
            affinity,
            clamped_byte_offset: clamped_byte,
        })
    }

    /// Clipped selection highlight rectangles for `anchor..focus` in window points (after zoom),
    /// with `contains_start` / `contains_end` flags and endpoint mount status (`Mounted` /
    /// `Unmounted` / `Missing`). Never builds unmounted rows.
    #[doc(hidden)] pub fn virtual_selection_range_geometry(
        &self,
        app: &dyn crate::runtime::ViewDriver,
        anchor: &VirtualSelectionEndpoint,
        focus: &VirtualSelectionEndpoint,
    ) -> VirtualRangeGeometry {
        let state = Some(app.states_ref());
        let ra = self.resolve_host_endpoint_with_state(anchor, state);
        let rb = self.resolve_host_endpoint_with_state(focus, state);
        let (sa, sb) = (ra.state(), rb.state());
        if sa == VirtualEndpointState::Missing || sb == VirtualEndpointState::Missing {
            return VirtualRangeGeometry {
                rects: Vec::new(),
                start_state: sa,
                end_state: sb,
                backward: false,
            };
        }
        if anchor.list_path() != focus.list_path() {
            return VirtualRangeGeometry {
                rects: Vec::new(),
                start_state: VirtualEndpointState::Missing,
                end_state: VirtualEndpointState::Missing,
                backward: false,
            };
        }
        let backward = match self.compare_virtual_endpoints_with_state(anchor, focus, state) {
            VirtualSelectionQuery::Ready(Ordering::Greater) => true,
            VirtualSelectionQuery::Ready(Ordering::Less | Ordering::Equal) => false,
            VirtualSelectionQuery::Unmounted => {
                // Distinct `child_path`s in the same unmounted row: nothing is mounted inside it.
                return VirtualRangeGeometry {
                    rects: Vec::new(),
                    start_state: VirtualEndpointState::Unmounted,
                    end_state: VirtualEndpointState::Unmounted,
                    backward: false,
                };
            }
            VirtualSelectionQuery::Missing => {
                return VirtualRangeGeometry {
                    rects: Vec::new(),
                    start_state: VirtualEndpointState::Missing,
                    end_state: VirtualEndpointState::Missing,
                    backward: false,
                };
            }
        };
        let ((start_ep, start_res), (end_ep, end_res)) = if backward {
            ((focus, rb), (anchor, ra))
        } else {
            ((anchor, ra), (focus, rb))
        };
        let ranges = self.host_mounted_ranges_between(start_ep, end_ep, state);
        if ranges.is_empty() {
            return VirtualRangeGeometry {
                rects: Vec::new(),
                start_state: start_res.state(),
                end_state: end_res.state(),
                backward,
            };
        }
        let start_node = match start_res {
            ResolvedEndpoint::Mounted { node, .. } => Some(node),
            _ => None,
        };
        let end_node = match end_res {
            ResolvedEndpoint::Mounted { node, .. } => Some(node),
            _ => None,
        };
        let zoom = self.host.zoom.k;
        let valid = self.tree.built && self.paint.drawn.len() == self.tree.nodes.len();
        let mut rects = Vec::new();
        for (i, a, b) in ranges {
            if a >= b {
                continue;
            }
            if valid && self.paint.drawn.get(i).is_none_or(|d| d[2] <= 0.0 || d[3] <= 0.0) {
                continue;
            }
            let clip = self.node_visible_clip(i, None);
            if clip[2] <= clip[0] || clip[3] <= clip[1] {
                continue;
            }
            let n = &self.tree.nodes[i];
            let Some(spec) = n.text_spec() else { continue };
            let rect = if valid { self.drawn_box(i) } else { n.target };
            let z = if valid {
                self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4)
            } else {
                1.0
            };
            let is_start_node = start_node == Some(i);
            let is_end_node = end_node == Some(i);

            if let Some(pt) = spec.positioned() {
                let len = pt.len();
                let (a, b) = (a.min(len), b.min(len));
                if a >= b {
                    continue;
                }
                let tf = super::super::positioned::PositionedTransform::from_window_box(self.tree.tables.node_inset(n), pt, rect, z);
                let raw = pt.range_boxes(a, b);
                let total = raw.len();
                for (k, r) in raw.into_iter().enumerate() {
                    let [rx, ry, rw, rh] = tf.rect_xywh(r);
                    if let Some(clipped) = clip_xywh([rx, ry, rx + rw, ry + rh], clip, zoom) {
                        rects.push(VirtualSelectionRect {
                            rect: clipped,
                            contains_start: is_start_node && k == 0,
                            contains_end: is_end_node && k + 1 == total,
                            direction: Direction::Ltr,
                        });
                    }
                }
                continue;
            }
            let Some(laid) = n.text_layout() else { continue };
            let flow = laid.view();
            let len = spec.content.len();
            let (a, b) = (a.min(len), b.min(len));
            if a >= b {
                continue;
            }
            let (da, db) = n.elided.map_or((a, b), |e| e.range(a, b));
            let s = self.env.scale;
            let [ox, oy] = links::origin(self.tree.tables.node_inset(n), spec, flow, rect, s, z);
            let raw = flow.range_boxes(da, db, true);
            let total = raw.len();
            let dir = node_direction(flow, da);
            for (k, (bb, _)) in raw.into_iter().enumerate() {
                let unclipped = [
                    ox + (bb.x0 / s) * z,
                    oy + (bb.y0 / s) * z,
                    ox + (bb.x1 / s) * z,
                    oy + (bb.y1 / s) * z,
                ];
                if let Some(clipped) = clip_xywh(unclipped, clip, zoom) {
                    rects.push(VirtualSelectionRect {
                        rect: clipped,
                        contains_start: is_start_node && k == 0,
                        contains_end: is_end_node && k + 1 == total,
                        direction: dir,
                    });
                }
            }
        }
        VirtualRangeGeometry {
            rects,
            start_state: start_res.state(),
            end_state: end_res.state(),
            backward,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_endpoint_rects(
    cx: f32,
    cy0: f32,
    cy1: f32,
    lx0: f32,
    lx1: f32,
    clip: [f32; 4],
    zoom: f32,
    z: f32,
    zero_drawn: bool,
) -> ([f32; 4], [f32; 4], bool) {
    if zero_drawn || clip[2] <= clip[0] || clip[3] <= clip[1] {
        return ([0.0; 4], [0.0; 4], false);
    }
    let visible = cx >= clip[0] - 1.0 && cx <= clip[2] + 1.0 && cy1 > clip[1] && cy0 < clip[3];
    if !visible {
        return ([0.0; 4], [0.0; 4], false);
    }
    let top = cy0.max(clip[1]);
    let bot = cy1.min(clip[3]);
    let h = (bot - top).max(0.0);
    if h <= 0.0 {
        return ([0.0; 4], [0.0; 4], false);
    }
    let avail_w = (clip[2] - clip[0]).max(0.0);
    let caret_w = (CARET_WIDTH * z).min(avail_w);
    let caret_x = cx.clamp(clip[0], (clip[2] - caret_w).max(clip[0]));
    let caret_rect = [caret_x * zoom, top * zoom, caret_w * zoom, h * zoom];
    let line_rect = if lx1 > lx0 {
        clip_xywh([lx0, cy0, lx1, cy1], clip, zoom).unwrap_or([caret_x * zoom, top * zoom, 0.0, h * zoom])
    } else {
        [cx.clamp(clip[0], clip[2]) * zoom, top * zoom, 0.0, h * zoom]
    };
    (caret_rect, line_rect, true)
}
