//! Horizontal sticky-band fades under [`crate::ScrollFade::below_sticky`].
use super::*;

/// Pre-band paint clip edges preserved for sticky children of `parent` while scrolled siblings
/// clip and fade against the stuck header or leading/trailing frozen column group.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct StickyBand {
    pub parent: usize,
    pub top: Option<f32>,
    pub left: Option<f32>,
    pub right: Option<f32>,
}

impl RuntimeCore {
    /// Under [`crate::ScrollFade::below_sticky`], insets the horizontal paint clip and fade of
    /// `row` to the inner edges of any direct [`crate::El::sticky_left`] /
    /// [`crate::El::sticky_right`] children currently stuck against their horizontal scroll
    /// viewport. Scrolled siblings fade smoothly into the frozen group and clip cleanly behind
    /// translucent frozen cells, while the stuck children restore the viewport's outer paint clip
    /// from [`StickyBand`] and stay unfaded.
    pub(in crate::runtime) fn fade_beside_sticky(&mut self, row: usize, s: f32) {
        if !self.scroll.sticky_frame.is_ancestor(row) {
            return;
        }
        let row_frame = self.scroll.sticky_frame[row];
        if !row_frame[4].is_finite() || !row_frame[5].is_finite() {
            return;
        }
        let inh = self.paint.inh_scratch[row];
        let cold_in = self.paint.inh_cold_of(&inh);
        if cold_in.paint_fade[0] == 0.0 && cold_in.paint_fade[2] == 0.0 {
            return;
        }
        let Some(viewport) = std::iter::successors(Some(row), |&a| self.tree.nodes[a].parent())
            .find(|&a| {
                let nd = &self.tree.nodes[a];
                nd.scroll.is_some() && nd.scroll_axes.x()
            })
        else {
            return;
        };
        let vp_node = &self.tree.nodes[viewport];
        let edges = vp_node.scroll_edges;
        if !edges.fade_style.below_sticky || edges.fade <= 0.0 {
            return;
        }
        let Some(st) = self.scroll.scrolls.get(&vp_node.id) else {
            return;
        };
        if st.x.max <= 0.0 {
            return;
        }
        let (left_hidden, right_hidden) = match st.x.flow {
            crate::el::Flow::Ltr => (st.x.offset, (st.x.max - st.x.offset).max(0.0)),
            crate::el::Flow::Rtl => ((st.x.max - st.x.offset).max(0.0), st.x.offset),
        };
        let im = *self.paint.inh_mod_of(&inh);
        let cold = *cold_in;
        let nodes = &self.tree.nodes;
        let mut max_right_px: Option<f32> = None;
        let mut min_left_px: Option<f32> = None;
        let mut c = row + 1;
        while c < nodes.len() {
            let Some(parent) = nodes[c].parent() else {
                break;
            };
            if parent < row {
                break;
            }
            if parent == row
                && !nodes[c].hidden()
                && nodes[c].above.is_none()
                && let Some((edge, inset)) = self.scroll.sticky_x_of(nodes, c)
                && let Some(p) = self.scene.presented(nodes[c].id)
            {
                let n = &nodes[c];
                let own = self
                    .scene
                    .get(n.id, prop::OFFSET)
                    .unwrap_or(rune_motion::Vec2::ZERO);
                let top = p.rect.y - own.y + inh.dy + self.paint.row_dy_at(c);
                let left = p.rect.x - own.x + inh.dx;
                let row_h = self.paint.row_h_at(c);
                let h = if row_h >= 0.0 { row_h } else { p.rect.h };
                let dx = sticky::shift(edge, inset, [top, top + h, left, left + p.rect.w], row_frame);
                let stuck = match edge {
                    crate::el::StickyEdge::Left => dx > 0.0,
                    crate::el::StickyEdge::Right => dx < 0.0,
                    _ => false,
                };
                if stuck {
                    let raw_left =
                        cold.anchor_to[0] + (p.rect.x + inh.dx + dx - cold.anchor[0]) * im.scale;
                    let raw_right = cold.anchor_to[0]
                        + (p.rect.x + p.rect.w + inh.dx + dx - cold.anchor[0]) * im.scale;
                    let snap_ok = !inh.snap_off()
                        && !n.vis_flags.no_pixel_snap()
                        && im.turn == 0
                        && p.transform.rotate == 0.0
                        && !has_presented_3d(&self.scene, n)
                        && !n.vis.has_layer_affine()
                        && presented_press_scale_xy(&self.scene, n).is_none()
                        && (im.scale - 1.0).abs() <= 1e-5;
                    let [snapped_left, _, snapped_right, _] = if snap_ok {
                        let mut rigid = inh.rigid;
                        rigid[0] += dx;
                        let exact = [grid(raw_left, s) * s, 0.0, grid(raw_right, s) * s, 0.0];
                        paint::pixel_snap::snap(
                            exact,
                            [0.0; 4],
                            rigid.map(|v| v * s),
                            None,
                            |_, c| c,
                        )
                        .0
                    } else {
                        [raw_left * s, 0.0, raw_right * s, 0.0]
                    };
                    match edge {
                        crate::el::StickyEdge::Left => {
                            max_right_px =
                                Some(max_right_px.map_or(snapped_right, |cur| cur.max(snapped_right)));
                        }
                        crate::el::StickyEdge::Right => {
                            min_left_px =
                                Some(min_left_px.map_or(snapped_left, |cur| cur.min(snapped_left)));
                        }
                        _ => {}
                    }
                }
            }
            c += 1;
        }
        if max_right_px.is_none() && min_left_px.is_none() {
            return;
        }
        let k = im.scale * s;
        let (inh_clip, mut inh_paint_clip) = self.paint.inh_clips_of(&inh);
        let mut next_cold = cold;
        let mut band_left = None;
        let mut band_right = None;

        if !edges.fade_style.end_only
            && let Some(edge_px) = max_right_px
            && edge_px > inh_paint_clip[0]
        {
            let (es, ew) = edges.fade_style.edge(edges.fade, false);
            let (w, o) = super::edge_ramp(es, ew * k, left_hidden, k);
            if w != 0.0 {
                band_left = Some(inh_paint_clip[0]);
                next_cold.paint_fade[0] = w;
                next_cold.paint_fade_origin[0] = edge_px - o * paint::soft_edges::fade_extent(w);
                inh_paint_clip[0] = edge_px;
            }
        }

        if let Some(edge_px) = min_left_px
            && edge_px < inh_paint_clip[2]
        {
            let (es, ew) = edges.fade_style.edge(edges.fade, true);
            let (w, o) = super::edge_ramp(es, ew * k, right_hidden, k);
            if w != 0.0 {
                band_right = Some(inh_paint_clip[2]);
                next_cold.paint_fade[2] = w;
                next_cold.paint_fade_origin[2] = edge_px + o * paint::soft_edges::fade_extent(w);
                inh_paint_clip[2] = edge_px;
            }
        }

        if band_left.is_none() && band_right.is_none() {
            return;
        }
        if let Some(last) = self.scroll.sticky_bands.last_mut().filter(|b| b.parent == row) {
            if band_left.is_some() {
                last.left = band_left;
            }
            if band_right.is_some() {
                last.right = band_right;
            }
        } else {
            self.scroll.sticky_bands.push(StickyBand {
                parent: row,
                top: None,
                left: band_left,
                right: band_right,
            });
        }
        let new_clip_id =
            self.paint
                .store_inh_clips(inh.clip_id, inh_clip, inh_paint_clip, &mut next_cold);
        let new_cold = self.paint.store_inh_cold(inh.cold, next_cold);
        let inh = &mut self.paint.inh_scratch[row];
        inh.clip_id = new_clip_id;
        inh.cold = new_cold;
    }
}
