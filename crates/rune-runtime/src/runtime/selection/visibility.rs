//! Visibility checks for selectable text across hit-testing, group drags, Select All, copy,
//! `Cx::selection_rects`, and selection highlight culling.
use super::*;

/// Whether pixel rect `[x, y, w, h]` has positive area and overlaps `clip` (`[x0, y0, x1, y1]`).
#[inline]
#[doc(hidden)] pub fn rect_in_clip(rect: [f32; 4], clip: [f32; 4]) -> bool {
    rect[2] > 0.0
        && rect[3] > 0.0
        && rect[0] + rect[2] > clip[0]
        && rect[0] < clip[2]
        && rect[1] + rect[3] > clip[1]
        && rect[1] < clip[3]
}

impl RuntimeCore {
    /// Whether mounted text node `i` is hidden from the user and must not take selection hits,
    /// participate in Select All / group drags / copy, or emit selection rects:
    /// - `opacity(0.0)`, `live_opacity(0.0)`, `layer_opacity(0.0)`, or unhovered `group_opacity(0.0, _)`
    ///   on itself or any ancestor (preserving frame-0 active presence entrances);
    /// - `scale(0.0)` / `live_scale(0.0)` on itself or any ancestor;
    /// - collapsed zero-area clipping ancestor (`clip_soft`, `clip_rounded`, `collapsing`, `scroll`, `mask`)
    ///   or zero-area self-clipping text (`truncate`, `truncate_fade`, `clip_rounded`, `collapsing`);
    /// - elided inline child or unresolved anchored overlay.
    ///
    /// Texts scrolled outside a positive-area `El::scroll` viewport are NOT hidden: they remain
    /// part of Select All and cross-scroll drags while paint clips their highlights to the viewport.
    #[doc(hidden)] pub fn is_text_hidden(&self, i: usize) -> bool {
        let mut cur = Some(i);
        let mut opacity = 1.0_f32;
        let mut layer_opacity = 1.0_f32;
        while let Some(j) = cur {
            let n = self.tree.node(j);
            if self.node_target(j) == [0.0; 4]
                && n.parent().is_some_and(|p| self.tree.node(p).text().is_some_and(|t| !t.cold.inline_boxes.is_empty() || !t.cold.line_widgets.is_empty()))
            {
                return true;
            }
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
                    self.anchor_of(j).is_some()
                };
                if !resolved && !(self.subtree_exiting(j) && self.paint.last_anchor_targets.contains_key(&n.id)) {
                    return true;
                }
            }
            if let Some(p) = self.scene_presented_at(j, n.id) {
                let mut own = p.opacity;
                if own <= 0.001 {
                    let entering = p.phase == PresencePhase::Entering
                        && (self.scene.store().is_moving(n.id, prop::PRESENCE)
                            || self.scene.store().is_moving(n.id, prop::PRESENCE_OPACITY));
                    if !entering {
                        return true;
                    }
                    own = self.scene_get_at(j, n.id, prop::OPACITY).unwrap_or(n.vis.opacity).clamp(0.0, 1.0);
                }
                if n.vis.group_opacity.is_some() {
                    let parent_group = std::iter::successors(n.parent(), |&k| self.tree.node(k).parent())
                        .find(|&k| {
                            let an = self.tree.node(k);
                            an.vis.tracks_hover_paint() || an.vis_flags.hover_group()
                        })
                        .map_or(0.0, |k| self.scene_get_at(k, self.tree.node(k).id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0));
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
                    self.scene_get_at(j, n.id, P_SCALE).unwrap_or(n.static_scale)
                } else {
                    n.static_scale
                };
                let [wf, hf] = crate::runtime::motion::tracks::size_frac(&self.scene, n);
                let pw = p.rect.w * wf.unwrap_or(1.0);
                let ph = p.rect.h * hf.unwrap_or(1.0);
                if (p.transform.scale.x * static_k).abs() <= 1e-6
                    || (p.transform.scale.y * static_k).abs() <= 1e-6
                    || n.vis.cold.get().and_then(|c| c.affine.as_deref()).is_some_and(crate::el::SubtreeTransform::is_singular)
                    || is_3d_culled_or_singular(presented_rotate_x(&self.scene, n), presented_rotate_y(&self.scene, n), &n.vis, [pw, ph])
                {
                    return true;
                }
                if !p.mask.is_none() {
                    let mw = pw - p.mask.inset.0[0] - p.mask.inset.0[2];
                    let mh = ph - p.mask.inset.0[1] - p.mask.inset.0[3];
                    if mw <= 0.0 || mh <= 0.0 {
                        return true;
                    }
                }
                if j != i {
                    let axes = if n.vis.clip_radius.is_some() || n.collapsing() || n.scroll.is_some() {
                        Some(crate::el::ClipAxes::Both)
                    } else {
                        n.vis.clip.map(|_| n.vis.clip_axes)
                    };
                    if let Some(axes) = axes && ((axes.x() && pw <= 0.0) || (axes.y() && ph <= 0.0)) {
                        return true;
                    }
                } else {
                    let self_clips = n.vis.clip_radius.is_some()
                        || n.collapsing()
                        || n.elided.is_some()
                        || n.text().is_some_and(|t| t.truncate || t.truncate_fade);
                    if self_clips {
                        let ins = self.node_inset(n);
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
}
