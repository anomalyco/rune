use rune_layout::prelude::{CompactLength, CoreStyle, Display, FlexboxContainerStyle};
use super::super::{Color, HashMap, HashSet, LayoutEngine, Node, P_FILL, P_HOVER, P_HOVER_C, P_OUTLINE, P_PRESS, P_PRESS_C, RuntimeCore, anchor, group_paint_lit, over, paint, paint_tracks, premul, types};
pub use rune_el::runtime::elements::inspect::{FlexAlign, FlexDirection, FlexInfo, FlexJustify, FlexWrap, FrameDamage, PresentedDamage};
#[doc(hidden)] pub use rune_el::runtime::elements::inspect::LastDamage;

#[inline]
fn resolve_compact(raw: CompactLength, basis: f32) -> f32 {
    match raw.tag() {
        CompactLength::LENGTH_TAG => raw.value(),
        CompactLength::PERCENT_TAG => raw.value() * basis.max(0.0),
        _ => 0.0,
    }
}

/// Resolves `margin: [left, top, right, bottom]` and optional `FlexInfo` lazily from Taffy's
/// retained `CompactStyle`. Mirrors horizontal margin edges when laid out inside an RTL parent.
#[doc(hidden)] pub fn margin_and_flex(
    style: &rune_layout::CompactStyle,
    node: &Node,
    parent: Option<&Node>,
    geom: types::NodeGeom<'_>,
    viewport_w: f32,
) -> ([f32; 4], Option<FlexInfo>) {
    let margin_basis = parent
        .map_or(viewport_w, |p| {
            let pins = geom.inset(p);
            geom.w(p) - pins[0] - pins[2]
        })
        .max(0.0);
    let m = CoreStyle::margin(style);
    let mut margin = [
        resolve_compact(m.left.into_raw(), margin_basis),
        resolve_compact(m.top.into_raw(), margin_basis),
        resolve_compact(m.right.into_raw(), margin_basis),
        resolve_compact(m.bottom.into_raw(), margin_basis),
    ];
    if parent
        .is_some_and(|p| p.flow() == crate::el::Flow::Rtl && node.pin() == crate::el::Pin::Flowing)
    {
        margin.swap(0, 2);
    }
    let layout = (style.display() == Display::Flex).then(|| {
        let g = style.gap();
        let nins = geom.inset(node);
        let (nw, nh) = geom.size(node);
        let inner_w = (nw - nins[0] - nins[2]).max(0.0);
        let inner_h = (nh - nins[1] - nins[3]).max(0.0);
        FlexInfo {
            direction: style.flex_direction().into(),
            wrap: style.flex_wrap().into(),
            gap: [
                resolve_compact(g.height.into_raw(), inner_h),
                resolve_compact(g.width.into_raw(), inner_w),
            ],
            align: FlexboxContainerStyle::align_items(style).keyword.into(),
            align_self: style.align_self().map(|a| a.keyword.into()),
            justify: FlexboxContainerStyle::justify_content(style).keyword.into(),
            grow: style.flex_grow(),
            shrink: style.flex_shrink(),
        }
    });
    (margin, layout)
}

/// Walks up from `tree.node(i)` to find the innermost enclosing `memo` / `region` `(path, version)`.
#[doc(hidden)] pub fn innermost_memo(tree: &types::TreeState, i: usize) -> Option<(String, u64)> {
    let mut cur = i;
    let mut steps = 0usize;
    let limit = tree.live_len();
    loop {
        if let Some((id, version)) = tree.node(cur).cold.get().and_then(|c| c.memo.as_ref()) {
            return Some((id.to_string(), *version));
        }
        steps += 1;
        if steps >= limit {
            return None;
        }
        cur = anchor::step_up_tree(tree, cur)?;
    }
}


impl RuntimeCore {
    /// Snapshot of the last commit's rebuilt/repainted element paths and the last presented
    /// frame's damage rectangles (in logical window points).
    pub fn frame_damage(&self) -> FrameDamage {
        let mut rebuilt = Vec::new();
        let mut repainted = Vec::new();
        if self.commit.commits > 0 {
            for i in self.tree.walk_present() {
                let n = self.tree.node(i);
                if n.rebuilt() {
                    rebuilt.push(n.path.to_string());
                    if n.repainted() {
                        repainted.push(n.path.to_string());
                    }
                }
            }
        }
        FrameDamage::from_parts(self.commit.commits, rebuilt, repainted, self.frame.last_damage.to_public())
    }

    #[inline]
    #[doc(hidden)] pub fn record_presented_damage_whole(&mut self, reason: &'static str) {
        self.frame.last_damage.record_whole(reason);
    }

    #[inline]
    #[doc(hidden)] pub fn record_presented_damage_i32(&mut self, rects: &[[i32; 4]]) {
        self.frame
            .last_damage
            .record_i32_bounds(rects, self.env.scale);
    }

    #[allow(dead_code)]
    #[inline]
    #[doc(hidden)] pub fn record_presented_damage_u32(&mut self, rects: &[[u32; 4]]) {
        self.record_presented_damage_u32_at_scale(rects, self.env.scale);
    }

    /// Records CPU-painted damage rectangles whose pixel coordinates were rasterized at `scale`
    /// (for example a `2.0x` boot-capped web `CpuCanvas` backing buffer on a `3.0x` display).
    #[allow(dead_code)]
    #[inline]
    #[doc(hidden)] pub fn record_presented_damage_u32_at_scale(&mut self, rects: &[[u32; 4]], scale: f32) {
        self.frame.last_damage.record_u32_bounds(rects, scale);
    }

    #[inline]
    #[doc(hidden)] pub fn record_gpu_present_damage(
        &mut self,
        present_rect: Option<&[[i32; 4]]>,
        whole_why: Option<&'static str>,
    ) {
        match present_rect {
            Some(rects) => self.record_presented_damage_i32(rects),
            None => self.record_presented_damage_whole(whole_why.unwrap_or("whole")),
        }
    }
}

impl types::TreeState {
    /// Authored geometry goals, before scroll and spring sampling, in parent space.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn trace_goals<'a>(&'a self, layout: &'a LayoutEngine) -> impl Iterator<Item = (&'a str, [f32; 7])> {
        let geom = self.geom(layout);
        let slots = self.slots_slice();
        self.walk_nodes().map(move |(i, n)| {
            let l = geom.local(slots, i);
            (
                n.path.as_str(),
                [
                    l.x,
                    l.y,
                    l.w,
                    l.h,
                    n.vis.offset[0],
                    n.vis.offset[1],
                    n.static_scale,
                ],
            )
        })
    }

    /// Elements that draw nothing and hold nothing: no paint of their own, no text, no field,
    /// no focus, no children. Hit and hover zones, spacers. A trace flags them: nobody can see
    /// them come, go or move.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn blank_leaves(&self) -> HashSet<&str> {
        let mut parents = vec![false; self.slot_cap()];
        for n in self.iter_nodes() {
            if let Some(p) = n.parent() {
                parents[p] = true;
            }
        }
        self.iter_slot_nodes()
            .filter(move |&(i, n)| {
                let v = &n.vis;
                !parents[i]
                    && n.text().is_none()
                    && n.input.is_none()
                    && !n.focus.enabled
                    && n.material.is_none()
                    && n.native_view.is_none()
                    && v.fill.a == 0.0
                    && (v.border_width() == 0.0
                        || v.border().a == 0.0
                            && v.border_bottom.is_none_or(|c| c.a == 0.0)
                            && v.border_linear.as_deref().is_none_or(|rg| rg.stops.iter().all(|&(_, c)| c.a == 0.0))
                            && n.focus.border.is_none_or(|c| c.a == 0.0))
                    && v.shadows.is_empty()
                    && !v.has_surface()
                    && v.icon.is_none()
                    && v.gradient.is_none()
                    && v.radial.is_none()
                    && v.outline.is_none()
                    && !v.has_shape()
                    && v.grid.is_none()
                    && v.pixels.is_none()
                    && v.web_image.is_none()
                    && v.effect.is_none()
                    && v.hover().a == 0.0
                    && v.press().a == 0.0
            })
            .map(|(_, n)| n.path.as_str())
            .collect()
    }

    /// Video elements' playback state by element path, for `--tree`.
    #[cfg(feature = "media")]
    #[doc(hidden)] pub fn videos(&self) -> HashMap<String, crate::native_surface::Snapshot> {
        crate::runtime::hooks::inspect_videos(self.slots_slice())
    }

    /// Whether node `i` in `nodes` is secure itself or lies inside a secure ancestor (or a
    /// portal owned by one), matching accessibility subtree suppression.
    #[doc(hidden)] pub fn node_is_secure_in(nodes: &[Node], i: usize) -> bool {
        let Some(first) = nodes.get(i) else {
            return false;
        };
        if first.in_secure() || first.is_secure() {
            return true;
        }
        let limit = nodes.len();
        let mut cur = first.parent();
        let mut steps = 1usize;
        while let Some(j) = cur {
            if steps >= limit {
                break;
            }
            let Some(n) = nodes.get(j) else {
                break;
            };
            if n.in_secure() || n.is_secure() {
                return true;
            }
            cur = n.parent();
            steps += 1;
        }
        false
    }

    /// Whether node `i` is secure itself or lies inside a secure ancestor (or a portal owned
    /// by one), matching accessibility subtree suppression.
    #[inline]
    #[doc(hidden)] pub fn node_is_secure(&self, i: usize) -> bool {
        if self.fresh_input_indices().is_some() {
            return self.has_secure_nodes
                && self.get_node(i).is_some_and(|n| n.in_secure() || n.is_secure());
        }
        self.node_is_secure_slow(i)
    }

    #[inline(never)]
    fn node_is_secure_slow(&self, i: usize) -> bool {
        let Some(first) = self.get_node(i) else { return false };
        if first.in_secure() || first.is_secure() { return true; }
        let (limit, mut cur, mut steps) = (self.live_len(), first.parent(), 1usize);
        while let Some(j) = cur {
            if steps >= limit { break; }
            let Some(n) = self.get_node(j) else { break };
            if n.in_secure() || n.is_secure() { return true; }
            cur = n.parent();
            steps += 1;
        }
        false
    }

    /// Whether an element path is secure itself or lies inside a secure ancestor, hidden or
    /// revealed. Accessibility adapters and inspector queries use this alongside
    /// [`Runtime::elements`] to protect sensitive content. Unknown paths (including synthetic
    /// flight paths) return false.
    #[doc(hidden)] pub fn element_is_secure(&self, path: &str) -> bool {
        let idx = self.find_path(path, |_| true).or_else(|| {
            let base = path
                .rsplit_once("#link-")
                .or_else(|| path.rsplit_once("#mark-"))
                .map(|(head, _)| head)?;
            self.find_path(base, |_| true)
        });
        idx.is_some_and(|i| self.node_is_secure(i))
    }

    /// Effective static layer opacity ([`El::layer_opacity`]) for node `i`: its own value
    /// multiplied by every ancestor's, clamped to `0.0..=1.0`.
    #[doc(hidden)] pub fn effective_layer_opacity(&self, i: usize) -> f32 {
        std::iter::successors(Some(i), |&j| self.node(j).parent())
            .map(|j| self.node(j).vis.layer_opacity)
            .product::<f32>()
            .clamp(0.0, 1.0)
    }
}

impl RuntimeCore {
    /// Effective resolved surface fill for node `i`, including `El::system_material` fallback,
    /// `group_fill` / `hover_fill` / `press_fill` replacements, and composited `focus_highlight` /
    /// `focus_fill` / `hover` / `press` overlays, prior to element opacity. Returns `None` when
    /// transparent (`alpha <= 0.0005`).
    #[doc(hidden)] pub fn effective_surface_fill(&self, i: usize) -> Option<Color> {
        let n = self.tree.node(i);
        let node_id = n.id;
        let focus_flat = n.focus.flat_within && self.focus_within(i);
        let store = self.scene.store();
        let hov_v = if !focus_flat
            && (n.vis.tracks_hover_paint() || store.is_animating(node_id, P_HOVER_C))
        {
            self.scene_get_at(i, node_id, P_HOVER)
                .unwrap_or(0.0)
                .clamp(0.0, 1.0)
        } else {
            0.0
        };
        let prs_v = if n.vis.tracks_press() || store.is_animating(node_id, P_PRESS_C) {
            self.scene_get_at(i, node_id, P_PRESS)
                .unwrap_or(0.0)
                .clamp(0.0, 1.0)
        } else {
            0.0
        };
        let group_fill = n.vis.cold.get().and_then(|c| c.group_fill);
        let grp_v = if group_fill.is_some() {
            let parent_group = n
                .parent()
                .and_then(|p| self.paint.inh_scratch.get(p))
                .map_or(0.0, |h| self.paint.inh_mod_of(h).group);
            group_paint_lit(
                &self.scene,
                self.kbd.focus.keyboard(),
                self.kbd.focus.path(),
                n,
                parent_group,
            )
        } else {
            0.0
        };
        let is_native_material = n.material.is_some()
            && self.paint.tracks_native_materials()
            && !self.paint.material_fallback(node_id);
        let rest_fill = if is_native_material {
            Color::TRANSPARENT
        } else if n.material.is_some() {
            let fallback = crate::system_material::fallback_fill(n.vis.fill, self.env.system_dark);
            self.color(node_id, P_FILL, fallback)
        } else {
            self.color(node_id, P_FILL, n.vis.fill)
        };
        let (resolved_fill, _) = paint_tracks::replace_color(
            rest_fill,
            (group_fill, grp_v),
            (if focus_flat { None } else { n.vis.hover_fill }, hov_v),
            (n.vis.press_fill, prs_v),
        );
        let srgb = self.paint.srgb_blend;
        let mut overlay = [0.0f32; 4];
        if let Some(c) = n.focus.highlight
            && self.highlight_visible(i)
        {
            overlay = over(premul(c, 1.0, srgb), overlay);
        }
        if let Some(c) = n.focus.fill
            && self.focus_ring_visible(i)
        {
            overlay = over(premul(c, 1.0, srgb), overlay);
        }
        if !focus_flat
            && (n.vis.hover().a > 0.0 || store.is_animating(node_id, P_HOVER_C))
            && hov_v > 0.0
        {
            overlay = over(
                premul(self.color(node_id, P_HOVER_C, n.vis.hover()), hov_v, srgb),
                overlay,
            );
        }
        if (n.vis.press().a > 0.0 || store.is_animating(node_id, P_PRESS_C)) && prs_v > 0.0 {
            overlay = over(
                premul(self.color(node_id, P_PRESS_C, n.vis.press()), prs_v, srgb),
                overlay,
            );
        }
        let final_fill = if overlay[3] <= 0.0 {
            resolved_fill
        } else {
            let base_pre = premul(resolved_fill, 1.0, srgb);
            paint::blend::unpremul_to_color(over(overlay, base_pre), srgb)
        };
        (final_fill.a > 0.0005).then_some(final_fill)
    }

    /// Resolved visible outline painted on node `i` (active focus ring, falling back to
    /// `El::outline` with animated `P_OUTLINE` colour) in logical points, prior to element
    /// opacity. Returns `None` for `display: contents` nodes or when no visible outline resolves
    /// (`width <= 0.0`, `color.a <= 0.0`, or non-finite geometry).
    #[doc(hidden)] pub fn presented_outline_at(
        &self,
        i: usize,
        default_ring: Option<usize>,
    ) -> Option<crate::el::Outline> {
        let n = self.tree.node(i);
        if n.is_contents_active() {
            return None;
        }
        let focus_ring = self.node_focus_ring(i, default_ring);
        let (ol, is_focus_ring) = match focus_ring {
            Some(ring) => (ring, true),
            None => (n.vis.cold.rare_extra_get().and_then(|e| e.outline)?, false),
        };
        let color = if is_focus_ring {
            ol.color
        } else {
            self.color(n.id, P_OUTLINE, ol.color)
        };
        (color.a > 0.0 && ol.width > 0.0 && ol.width.is_finite() && ol.offset.is_finite())
            .then_some(crate::el::Outline { width: ol.width, offset: ol.offset, color })
    }

    /// Visible outlines (active focus rings and `El::outline`) for every presented node that
    /// draws one, keyed by element path, for `--tree` JSON.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn presented_outlines_by_path(&self) -> HashMap<String, crate::el::Outline> {
        let default_ring = self.default_ring_owner();
        self.tree.walk_nodes().filter_map(|(i, n)| {
            self.scene_presented_at(i, n.id)?;
            let ol = self.presented_outline_at(i, default_ring)?;
            Some((n.path.to_string(), ol))
        }).collect()
    }
}
