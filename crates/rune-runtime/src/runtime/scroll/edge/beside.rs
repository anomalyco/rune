//! Sticky-band fades and soft-fade deferral under [`crate::ScrollFade::below_sticky`].
use super::*;

/// Pre-band paint clip edges preserved for sticky children of `parent` while scrolled siblings
/// clip and fade against the stuck header or leading/trailing frozen column group.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct StickyBand {
    pub parent: usize,
    pub top: Option<f32>,
    pub left: Option<f32>,
    pub right: Option<f32>,
}

/// Looks up `parent`'s active [`StickyBand`] in `O(1)` when it is the most recently pushed
/// parent (the hot path for sibling cells) and `O(log n)` otherwise via sorted binary search.
#[inline]
#[doc(hidden)] pub fn sticky_band_for(bands: &[StickyBand], parent: usize) -> Option<StickyBand> {
    let &last = bands.last()?;
    if last.parent == parent {
        return Some(last);
    }
    if parent > last.parent {
        return None;
    }
    bands
        .binary_search_by_key(&parent, |b| b.parent)
        .ok()
        .map(|idx| bands[idx])
}

/// Inserts or merges `band` into `bands`, maintaining ascending `parent` order with `O(1)`
/// amortized push/merge during monotonic pre-order walks.
#[inline]
#[doc(hidden)] pub fn upsert_sticky_band(bands: &mut Vec<StickyBand>, band: StickyBand) {
    if let Some(last) = bands.last_mut() {
        if last.parent == band.parent {
            if band.top.is_some() {
                last.top = band.top;
            }
            if band.left.is_some() {
                last.left = band.left;
            }
            if band.right.is_some() {
                last.right = band.right;
            }
            return;
        }
        if band.parent > last.parent {
            bands.push(band);
            return;
        }
    } else {
        bands.push(band);
        return;
    }
    match bands.binary_search_by_key(&band.parent, |b| b.parent) {
        Ok(idx) => {
            let cur = &mut bands[idx];
            if band.top.is_some() {
                cur.top = band.top;
            }
            if band.left.is_some() {
                cur.left = band.left;
            }
            if band.right.is_some() {
                cur.right = band.right;
            }
        }
        Err(idx) => bands.insert(idx, band),
    }
}

impl RuntimeCore {
    /// Whether node `i` must defer `soft_fade_isolate` so an enclosing horizontal
    /// [`crate::ScrollFade::below_sticky`] viewport's side fade reaches a descendant
    /// [`crate::El::sticky_left`] / [`crate::El::sticky_right`] row intact for
    /// [`Self::fade_beside_sticky`] to inset the band clip/fade and exempt stuck cells.
    ///
    /// Restricted strictly to ancestors between an active horizontal `below_sticky` scroll viewport
    /// and a physical left/right sticky descendant owned by that same viewport, on a side currently
    /// carrying horizontal fade and hidden scroll extent. Unrelated scrollers, outer wrappers of
    /// nested horizontal scrollers, and vertical-only sticky/held subtrees retain fade isolation.
    #[doc(hidden)] pub fn defers_soft_fade_to_sticky_x(
        &self,
        i: usize,
        fade: [f32; 4],
    ) -> bool {
        if (fade[0] == 0.0 && fade[2] == 0.0) || !self.scroll.sticky_frame.has_below_sticky_x() {
            return false;
        }
        let mask = self.scroll.sticky_frame.sticky_x_ancestor_mask(i);
        let want_left = fade[0] != 0.0 && (mask & 1) != 0;
        let want_right = fade[2] != 0.0 && (mask & 2) != 0;
        if !want_left && !want_right {
            return false;
        }
        let Some(viewport) =
            std::iter::successors(self.tree.nodes[i].parent(), |&a| self.tree.nodes[a].parent())
                .find(|&a| {
                    let nd = &self.tree.nodes[a];
                    nd.scroll.is_some() && nd.scroll_axes.x()
                })
        else {
            return false;
        };
        let vp_node = &self.tree.nodes[viewport];
        let edges = vp_node.scroll_edges;
        if !edges.fade_style.below_sticky || edges.fade <= 0.0 {
            return false;
        }
        let Some(st) = self.scroll.scrolls.get(&vp_node.id) else {
            return false;
        };
        if st.x.max <= 0.0 {
            return false;
        }
        let (left_hidden, right_hidden) = match st.x.flow {
            crate::el::Flow::Ltr => (st.x.offset, (st.x.max - st.x.offset).max(0.0)),
            crate::el::Flow::Rtl => ((st.x.max - st.x.offset).max(0.0), st.x.offset),
        };
        (want_left && !edges.fade_style.end_only && left_hidden > 0.0)
            || (want_right && right_hidden > 0.0)
    }

    /// Whether node `i` must defer `soft_fade_isolate` so an enclosing vertical
    /// [`crate::ScrollFade::below_sticky`] viewport's edge fade does not wrap a descendant
    /// [`crate::El::sticky_top`] / [`crate::El::sticky_bottom`] (or held) element in an isolated
    /// `marker.fade` layer that dims it despite `exempt_sticky_fade`.
    ///
    /// Restricted strictly to ancestors between an active vertical `below_sticky` scroll viewport
    /// and a top/bottom sticky (or held) descendant owned by that same viewport, on a side
    /// currently carrying vertical fade, positive edge width, and hidden scroll extent (including
    /// `stick_bottom` slack via [`Self::stuck_offset`]). Unrelated scrollers, outer wrappers of
    /// nested vertical scrollers, and unscrolled sides retain fade isolation.
    #[doc(hidden)] pub fn defers_soft_fade_to_sticky_y(
        &self,
        i: usize,
        fade: [f32; 4],
    ) -> bool {
        if (fade[1] == 0.0 && fade[3] == 0.0) || !self.scroll.sticky_frame.has_below_sticky_y() {
            return false;
        }
        let mask = self.scroll.sticky_frame.sticky_y_ancestor_mask(i);
        if mask == 0 {
            return false;
        }
        let has_top = (mask & 1) != 0;
        let has_bottom = (mask & 2) != 0;
        let Some(viewport) =
            std::iter::successors(self.tree.nodes[i].parent(), |&a| self.tree.nodes[a].parent())
                .find(|&a| {
                    let nd = &self.tree.nodes[a];
                    nd.scroll.is_some() && nd.scroll_axes.y()
                })
        else {
            return false;
        };
        let vp_node = &self.tree.nodes[viewport];
        let edges = vp_node.scroll_edges;
        if !edges.fade_style.below_sticky || edges.fade <= 0.0 {
            return false;
        }
        let Some(st) = self.scroll.scrolls.get(&vp_node.id) else {
            return false;
        };
        let stuck = self
            .scene
            .presented(vp_node.id)
            .and_then(|p| self.stuck_offset(viewport, p.rect.edges()[3]));
        let top_hidden = stuck.unwrap_or(st.offset) + f64::from(st.slack.height());
        let bottom_hidden = if stuck.is_some() {
            f64::from((-st.slack.height()).max(0.0))
        } else {
            (st.max - top_hidden).max(0.0)
        };
        // `edge_fade_with_blur` (`edge.rs:103-115`) skips blur on the top edge under `below_sticky`
        // (`fade[1]` stays non-zero), but moves an active bottom edge's fade into the viewport's
        // scroll-fade-blur layer (leaving `fade[3] == 0.0`). Still defer `soft_fade_isolate` for
        // `sticky_bottom` ancestors when the bottom fade is blurred so `note_nested_sticky_sfb_exempt`
        // can exempt the stuck footer instead of being blocked by a wrapper isolated on `fade[1]`.
        let (bottom_style, bottom_width) = edges.fade_style.edge(edges.fade, true);
        let bottom_blurred = !self.host.system_reduced_transparency && bottom_style.blur > 0.0;
        let want_top = has_top && fade[1] != 0.0;
        let want_bottom = has_bottom && (fade[3] != 0.0 || bottom_blurred);
        (want_top && !edges.fade_style.end_only && top_hidden > 0.0)
            || (want_bottom && bottom_width > 0.0 && bottom_hidden > 0.0)
    }

    /// Under [`crate::ScrollFade::below_sticky`], insets the horizontal paint clip and fade of
    /// `row` to the inner edges of any direct [`crate::El::sticky_left`] /
    /// [`crate::El::sticky_right`] children currently stuck against their horizontal scroll
    /// viewport. Scrolled siblings fade smoothly into the frozen group and clip cleanly behind
    /// translucent frozen cells, while the stuck children restore the viewport's outer paint clip
    /// from [`StickyBand`] and stay unfaded.
    #[inline]
    #[doc(hidden)] pub fn fade_beside_sticky(&mut self, row: usize, s: f32) {
        self.fade_beside_sticky_at_scale_with_own(row, s, None, true, None);
    }

    /// Like [`Self::fade_beside_sticky`], also insetting and repacking horizontal clip/fade edges
    /// on `row`'s own already-emitted instances starting at `first_instance` (excluding
    /// `faded_slot`) when `row` scrolls strictly inside its horizontal `below_sticky` viewport.
    #[inline]
    #[doc(hidden)] pub fn fade_beside_sticky_with_own(
        &mut self,
        row: usize,
        s: f32,
        first_instance: usize,
        faded_slot: Option<usize>,
    ) {
        self.fade_beside_sticky_at_scale_with_own(row, s, None, true, Some((first_instance, faded_slot)));
    }

    /// Like [`Self::fade_beside_sticky`], parameterized for isolated scaled walks
    /// (`scale_ratio = Some(ratio)`, `record_band = false`) so scaled captures apply the exact
    /// same horizontal band clips and fades to scrolled siblings without mutating live
    /// `sticky_bands`.
    #[inline]
    #[doc(hidden)] pub fn fade_beside_sticky_at_scale(
        &mut self,
        row: usize,
        s: f32,
        scale_ratio: Option<f32>,
        record_band: bool,
    ) {
        self.fade_beside_sticky_at_scale_with_own(row, s, scale_ratio, record_band, None);
    }

    /// Shared implementation for [`Self::fade_beside_sticky_at_scale`] and
    /// [`Self::fade_beside_sticky_with_own`].
    #[doc(hidden)] pub fn fade_beside_sticky_at_scale_with_own(
        &mut self,
        row: usize,
        s: f32,
        scale_ratio: Option<f32>,
        record_band: bool,
        own_instances: Option<(usize, Option<usize>)>,
    ) {
        if !self.scroll.sticky_frame.has_below_sticky_x()
            || !self.scroll.sticky_frame.is_ancestor(row)
        {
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
                    let snap_base = !inh.snap_off()
                        && !n.vis_flags.no_pixel_snap()
                        && im.turn == 0
                        && p.transform.rotate == 0.0
                        && !has_presented_3d(&self.scene, n)
                        && !n.vis.has_layer_affine()
                        && presented_press_scale_xy(&self.scene, n, self.node_target(c)).is_none();
                    let [snapped_left, _, snapped_right, _] =
                        if snap_base && (im.scale - 1.0).abs() <= 1e-5 {
                            let mut rigid = inh.rigid;
                            rigid[0] += dx;
                            let exact = [grid(raw_left, s) * s, 0.0, grid(raw_right, s) * s, 0.0];
                            paint::state::pixel_snap::snap(
                                exact,
                                [0.0; 4],
                                rigid.map(|v| v * s),
                                None,
                                |_, c| c,
                            )
                            .0
                        } else if snap_base
                            && scale_ratio.is_some_and(|rt| {
                                (im.scale - rt).abs() <= 1e-5 && cold.anchor == cold.anchor_to
                            })
                        {
                            [
                                (grid(raw_left, s) * s).round(),
                                0.0,
                                (grid(raw_right, s) * s).round(),
                                0.0,
                            ]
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
        if record_band {
            upsert_sticky_band(
                &mut self.scroll.sticky_bands,
                StickyBand {
                    parent: row,
                    top: None,
                    left: band_left,
                    right: band_right,
                },
            );
        }
        let new_clip_id =
            self.paint
                .store_inh_clips(inh.clip_id, inh_clip, inh_paint_clip, &mut next_cold);
        let new_cold = self.paint.store_inh_cold(inh.cold, next_cold);
        let row_inh = &mut self.paint.inh_scratch[row];
        row_inh.clip_id = new_clip_id;
        row_inh.cold = new_cold;
        if let Some((first_instance, faded_slot)) = own_instances
            && viewport != row
            && im.turn == 0
            && first_instance < self.instances.len()
            && self.scroll.sticky_x_of(&self.tree.nodes, row).is_none()
        {
            let patch_left = band_left.is_some();
            let patch_right = band_right.is_some();
            for (idx, inst) in self.instances[first_instance..].iter_mut().enumerate() {
                let abs = first_instance + idx;
                if inst.params[1] == crate::render::KIND_LAYER_END
                    || faded_slot.is_some_and(|at| abs == at || abs == at + 1)
                {
                    continue;
                }
                let mut next_clip = inst.clip;
                let left_moved = patch_left && inh_paint_clip[0] > next_clip[0];
                let right_moved = patch_right && inh_paint_clip[2] < next_clip[2];
                if left_moved {
                    next_clip[0] = inh_paint_clip[0];
                }
                if right_moved {
                    next_clip[2] = inh_paint_clip[2];
                }
                inst.clip = next_clip;
                if (left_moved || right_moved) && inst.fade[3] != 0 {
                    let mut radii = crate::render::unpack_clip_radii(inst.fade[3]);
                    if left_moved {
                        radii[0] = 0.0;
                        radii[3] = 0.0;
                    }
                    if right_moved {
                        radii[1] = 0.0;
                        radii[2] = 0.0;
                    }
                    inst.fade[3] = crate::render::pack_clip_radii(next_clip, radii);
                }
                let packed = crate::render::pack_fade(
                    next_cold.paint_fade,
                    next_cold.paint_fade_origin,
                    next_clip,
                );
                if patch_left {
                    inst.fade[0] = (inst.fade[0] & 0xffff_0000) | (packed[0] & 0x0000_ffff);
                    inst.fade[2] = (inst.fade[2] & 0xffff_ff00) | (packed[2] & 0x0000_00ff);
                }
                if patch_right {
                    inst.fade[1] = (inst.fade[1] & 0xffff_0000) | (packed[1] & 0x0000_ffff);
                    inst.fade[2] = (inst.fade[2] & 0xff00_ffff) | (packed[2] & 0x00ff_0000);
                }
            }
        }
    }
}
