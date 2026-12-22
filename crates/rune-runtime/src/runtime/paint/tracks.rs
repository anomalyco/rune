//! A node's paint: colours, shadow geometry, hover and press. Most of it never changes, so a
//! property gets a track only when it does, starting from what was last drawn.

use super::*;

/// Finds new nodes in the last build. Both trees are mostly in the same order, so it walks
/// them together, and on the first miss populates a reusable `map` of the entire `old` slice.
/// Call [`Self::rewind`] to start another pass over the same `old` slice without rebuilding `map`,
/// and [`Self::reset`] between commits when `old` changes (retaining bucket capacity).
#[derive(Debug, Default)]
#[doc(hidden)] pub struct Finder {
    next: usize,
    built: bool,
    partial: bool,
    #[doc(hidden)] pub map: HashMap<NodeId, usize>,
    #[cfg(debug_assertions)]
    old_ptr: usize,
    #[cfg(debug_assertions)]
    old_len: usize,
    #[cfg(debug_assertions)]
    skip_ptr: usize,
    #[cfg(debug_assertions)]
    skip_len: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    builds: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    indexed: u64,
}

impl Finder {
    /// Starts a new in-step pass over the **same** `old` slice, reusing any already-built `map`.
    #[inline]
    #[doc(hidden)] pub fn rewind(&mut self) {
        self.next = 0;
    }

    /// Clears cached entries for a new commit's `old` slice, keeping bucket capacity warm.
    #[inline]
    #[doc(hidden)] pub fn reset(&mut self) {
        self.next = 0;
        if self.built {
            self.map.clear();
            self.built = false;
            self.partial = false;
        }
    }

    /// Releases sparse map capacity at window rest.
    #[doc(hidden)] pub fn rest(&mut self) {
        self.reset();
        crate::runtime::rest::shrink_map(&mut self.map, 64);
    }

    #[inline]
    #[doc(hidden)] pub fn find(&mut self, old: &[Node], id: NodeId) -> Option<usize> {
        self.find_inner(
            old.len(),
            #[cfg(debug_assertions)]
            old.first().map_or(0, |n| std::ptr::from_ref(n) as usize),
            |i| old.get(i).map(|n| n.id),
            |f| for (i, n) in old.iter().enumerate() { f(i, n.id); },
            id,
            &[],
            false,
        )
    }

    /// [`Self::find`] backed by `TreeState` slot helpers.
    #[inline]
    #[doc(hidden)] pub fn find_in_tree(&mut self, old: &types::TreeState, id: NodeId) -> Option<usize> {
        self.find_inner(
            old.live_len(),
            #[cfg(debug_assertions)]
            old.get_node(0).map_or(0, |n| std::ptr::from_ref(n) as usize),
            |i| old.get_node(i).map(|n| n.id),
            |f| for (i, n) in old.walk_nodes() { f(i, n.id); },
            id,
            &[],
            false,
        )
    }

    /// Like [`Self::find`], skipping matched `CleanApplySpan` old intervals when lazily populating
    /// `map` so newly mounted nodes outside resting spans never trigger an `O(N)` full-tree index.
    #[inline]
    #[doc(hidden)] pub fn find_skipping(
        &mut self,
        old: &[Node],
        id: NodeId,
        skip: &[crate::runtime::commit::memo_reuse::CleanApplySpan],
    ) -> Option<usize> {
        self.find_inner(
            old.len(),
            #[cfg(debug_assertions)]
            old.first().map_or(0, |n| std::ptr::from_ref(n) as usize),
            |i| old.get(i).map(|n| n.id),
            |f| for (i, n) in old.iter().enumerate() { f(i, n.id); },
            id,
            skip,
            !skip.is_empty(),
        )
    }

    /// [`Self::find_skipping`] backed by `TreeState` slot helpers.
    #[inline]
    #[doc(hidden)] pub fn find_skipping_in_tree(
        &mut self,
        old: &types::TreeState,
        id: NodeId,
        skip: &[crate::runtime::commit::memo_reuse::CleanApplySpan],
    ) -> Option<usize> {
        self.find_inner(
            old.live_len(),
            #[cfg(debug_assertions)]
            old.get_node(0).map_or(0, |n| std::ptr::from_ref(n) as usize),
            |i| old.get_node(i).map(|n| n.id),
            |f| for (i, n) in old.walk_nodes() { f(i, n.id); },
            id,
            skip,
            !skip.is_empty(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn find_inner(
        &mut self,
        n_old: usize,
        #[cfg(debug_assertions)] old_ptr: usize,
        id_at: impl Fn(usize) -> Option<NodeId>,
        for_all: impl FnOnce(&mut dyn FnMut(usize, NodeId)),
        id: NodeId,
        skip: &[crate::runtime::commit::memo_reuse::CleanApplySpan],
        allow_partial: bool,
    ) -> Option<usize> {
        #[cfg(debug_assertions)]
        if self.built {
            debug_assert!(
                n_old == self.old_len && (n_old == 0 || old_ptr == self.old_ptr),
                "Finder reused across distinct old_nodes slices without reset()",
            );
            if self.partial && allow_partial {
                debug_assert!(
                    skip.len() == self.skip_len && (skip.is_empty() || skip.as_ptr() as usize == self.skip_ptr),
                    "Finder partial map reused across distinct CleanApplySpan slices",
                );
            }
        }
        let at = match id_at(self.next) {
            Some(nid) if nid == id => self.next,
            _ => {
                if !self.built || (self.partial && !allow_partial) {
                    self.map.clear();
                    if allow_partial && !skip.is_empty() {
                        let ordered = skip.windows(2).all(|w| w[0].old_start + w[0].len <= w[1].old_start);
                        if ordered {
                            let mut cur = 0usize;
                            for sp in skip {
                                if sp.len == 0 { continue; }
                                let s = sp.old_start.min(n_old);
                                let e = sp.old_start.saturating_add(sp.len).min(n_old);
                                for idx in cur..s {
                                    if let Some(nid) = id_at(idx) {
                                        self.map.insert(nid, idx);
                                        #[cfg(any(test, feature = "test-helpers"))]
                                        { self.indexed += 1; }
                                    }
                                }
                                cur = cur.max(e);
                            }
                            for idx in cur..n_old {
                                if let Some(nid) = id_at(idx) {
                                    self.map.insert(nid, idx);
                                    #[cfg(any(test, feature = "test-helpers"))]
                                    { self.indexed += 1; }
                                }
                            }
                        } else {
                            let mut ranges: Vec<(usize, usize)> = skip
                                .iter()
                                .filter(|sp| sp.len > 0)
                                .map(|sp| (sp.old_start.min(n_old), sp.old_start.saturating_add(sp.len).min(n_old)))
                                .collect();
                            rune_core::sort::small_sort_unstable_by(&mut ranges, |a, b| a.0 < b.0);
                            let mut cur = 0usize;
                            for (s, e) in ranges {
                                for idx in cur..s {
                                    if let Some(nid) = id_at(idx) {
                                        self.map.insert(nid, idx);
                                        #[cfg(any(test, feature = "test-helpers"))]
                                        { self.indexed += 1; }
                                    }
                                }
                                cur = cur.max(e);
                            }
                            for idx in cur..n_old {
                                if let Some(nid) = id_at(idx) {
                                    self.map.insert(nid, idx);
                                    #[cfg(any(test, feature = "test-helpers"))]
                                    { self.indexed += 1; }
                                }
                            }
                        }
                        self.partial = true;
                    } else {
                        let sparse = n_old.saturating_mul(4).max(128);
                        if self.map.capacity() > sparse {
                            self.map.shrink_to(n_old.max(64));
                        }
                        self.map.reserve(n_old);
                        for_all(&mut |i, nid| {
                            self.map.insert(nid, i);
                            #[cfg(any(test, feature = "test-helpers"))]
                            { self.indexed += 1; }
                        });
                        self.partial = false;
                    }
                    self.built = true;
                    #[cfg(debug_assertions)]
                    {
                        self.old_ptr = old_ptr;
                        self.old_len = n_old;
                        self.skip_ptr = skip.as_ptr() as usize;
                        self.skip_len = skip.len();
                    }
                    #[cfg(any(test, feature = "test-helpers"))]
                    { self.builds += 1; }
                }
                self.map.get(&id).copied()?
            }
        };
        self.next = at + 1;
        Some(at)
    }

    #[inline]
    #[doc(hidden)] pub fn advance(&mut self, next: usize) {
        self.next = next;
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn map_builds(&self) -> usize {
        self.builds
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn indexed_nodes(&self) -> u64 {
        self.indexed
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn map_capacity(&self) -> usize {
        self.map.capacity()
    }
}

/// Resolves `old` against `old_nodes`, falling back to `nodes[i]` when `old` was moved out of
/// `old_nodes` by a `same_path` memo reuse (leaving its paint and text fields unchanged on `nodes[i]`).
#[inline]
#[doc(hidden)] pub fn prev_node<'a>(old_nodes: &'a [Node], nodes: &'a [Node], old: Option<usize>, i: usize) -> Option<&'a Node> {
    old.map(|o| if old_nodes[o].is_moved_stub() { &nodes[i] } else { &old_nodes[o] })
}

/// The colour a node's text or icon draws in.
#[doc(hidden)] pub fn text_color(n: &Node) -> Option<Color> {
    n.text().map(|t| t.color).or_else(|| n.vis.icon.as_ref().map(|(_, c)| *c))
}

/// Text or icon colour `c` as it paints while its hover group is `group` hovered (0 to 1):
/// mixed toward its `El::group_color`.
#[doc(hidden)] pub fn group_tint(n: &Node, c: Color, group: f32) -> Color {
    match n.vis.group_color {
        Some(g) if group > 0.0 => c.mix(g, group),
        _ => c,
    }
}

/// Text or icon colour `c` while a press on the nearest `El::press_color` element is held (`pressed`,
/// 0 to 1): mixed toward that colour.
#[doc(hidden)] pub fn press_tint(c: Color, to: Option<Color>, pressed: f32) -> Color {
    match to {
        Some(p) if pressed > 0.0 => c.mix(p, pressed),
        _ => c,
    }
}

/// Resolves a rest fill or border colour through optional declarative group-hover, own hover,
/// and press replacements (group first, then own hover, then press so more specific state wins).
/// Returns `(color, replacement_weight)` where `replacement_weight` is in `0.0..=1.0` for
/// suppressing active fill gradients and gradient borders.
#[inline]
#[doc(hidden)] pub fn replace_color(
    rest: Color,
    (group, grp_v): (Option<Color>, f32),
    (hover, hov_v): (Option<Color>, f32),
    (press, prs_v): (Option<Color>, f32),
) -> (Color, f32) {
    let mut c = rest;
    let mut w = 0.0f32;
    if let Some(g) = group && grp_v > 0.0 {
        c = c.mix_premul(g, grp_v);
        w = grp_v;
    }
    if let Some(h) = hover && hov_v > 0.0 {
        c = c.mix_premul(h, hov_v);
        w = w + (1.0 - w) * hov_v;
    }
    if let Some(p) = press && prs_v > 0.0 {
        c = c.mix_premul(p, prs_v);
        w = w + (1.0 - w) * prs_v;
    }
    (c, w)
}

/// Resolves painted corner radii (in pixels or scaled points) through optional declarative
/// group-hover and own-hover radius overrides. Direct `hover` wins over `group`; both switch
/// discretely without animation, falling back to `rest` when neither hover predicate is active.
#[inline]
#[doc(hidden)] pub fn resolve_radius(
    rest: [f32; 4],
    (group, grp_v): (Option<f32>, f32),
    (hover, hov_v): (Option<f32>, f32),
    scale: f32,
) -> [f32; 4] {
    if let Some(h) = hover && hov_v > 0.0 {
        [h * scale; 4]
    } else if let Some(g) = group && grp_v > 0.0 {
        [g * scale; 4]
    } else {
        rest
    }
}

/// Which of a node's colours a live value owns. A commit leaves those tracks to the latch.
#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct LiveColors {
    #[doc(hidden)] pub fill: bool,
    #[doc(hidden)] pub text: bool,
    #[doc(hidden)] pub border: bool,
    #[doc(hidden)] pub shadow: bool,
    #[doc(hidden)] pub gradient: [bool; 2],
}

#[doc(hidden)] pub fn live_colors(n: &Node) -> LiveColors {
    let mut c = LiveColors::default();
    for b in n.live.iter() { c.add(b.property); }
    c
}

impl LiveColors {
    #[doc(hidden)] pub fn add(&mut self, p: crate::live::Property) {
        use crate::live::Property;
        match p {
            Property::Fill => self.fill = true,
            Property::TextColor => self.text = true,
            Property::Border => self.border = true,
            Property::Shadow => self.shadow = true,
            Property::GradientTop => self.gradient[0] = true,
            Property::GradientBottom => self.gradient[1] = true,
            _ => {}
        }
    }

    /// Puts back on `new` the colours `old` last latched for the bindings it kept, since the
    /// view authored its own placeholder colour.
    #[doc(hidden)] pub fn carry(self, old: &Node, new: &mut Node) {
        if self.fill { new.vis.fill = old.vis.fill; }
        if self.border { new.vis.set_border_color(old.vis.border()); }
        if self.text && let Some(c) = text_color(old) {
            if let Some(spec) = new.text_mut() { if spec.color != c { spec.color = c; } }
            else if new.vis.icon.as_ref().is_some_and(|(_, ic)| *ic != c) && let Some((_, ic)) = &mut new.vis.cold_mut().icon { *ic = c; }
        }
        if self.shadow && let Some(c) = old.vis.shadows.first().map(|s| s.color)
            && new.vis.shadows.first().is_some_and(|s| s.color != c)
        {
            new.vis.cold_mut().shadows.make_mut()[0].color = c;
        }
        for k in 0..2 {
            if self.gradient[k] && let Some(c) = old.vis.gradient.as_deref().map(|g| g[k])
                && new.vis.gradient.as_deref().is_some_and(|g| g[k] != c)
                && let Some(g) = new.vis.cold_mut().gradient.as_mut().map(std::rc::Rc::make_mut)
            {
                g[k] = c;
            }
        }
    }
}

/// Readies `p` (hover, press, press scale), which reads `rest` without a track, to move to
/// `to`: false when it has no track and `to` is `rest`, so there's nothing to do; otherwise it
/// has a track, made at `rest` if it had none.
#[doc(hidden)] pub fn ready_from_rest(scene: &mut Scene, id: NodeId, p: Prop<f32>, rest: f32, to: f32) -> bool {
    if scene.store().has(id, p) {
        return true;
    }
    if to == rest {
        return false;
    }
    scene.set(id, p, rest);
    true
}

/// A shadow's geometry as its track holds it.
#[doc(hidden)] pub fn shadow_geo(sh: &crate::el::Shadow) -> rune_motion::Rect {
    rune_motion::Rect { x: sh.x, y: sh.y, w: sh.blur, h: sh.spread }
}

/// Commits `to` on paint property `p` of node `id`, which last drew `from` (None if it's
/// new). Without a track a node draws its own value (`Runtime::color`, `shadow_at`), so it
/// needs none until the value changes, and a commit that leaves it changes nothing.
#[inline]
#[doc(hidden)] pub fn commit_paint<T: rune_motion::Animatable + PartialEq>(
    scene: &mut Scene,
    id: NodeId,
    p: Prop<T>,
    from: Option<T>,
    to: T,
    s: Spring,
    instant: bool,
) {
    if !instant && from == Some(to) {
        // Its track, if any, already heads to `to`: nothing else moves this property.
        return;
    }
    let tracked = scene.store().has(id, p);
    if from == Some(to) && !tracked {
        return;
    }
    if !tracked {
        match from {
            Some(from) if !instant => scene.set(id, p, from),
            _ => return,
        }
    }
    if instant {
        scene.set(id, p, to);
    } else {
        scene.animate(id, p, to, s);
    }
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn commit_cold_paint(
    scene: &mut Scene,
    retreating_shadows: &mut HashMap<NodeId, Vec<crate::runtime::motion::tracks::RetreatingShadow>>,
    old_nodes: &[Node],
    id: NodeId,
    vis: &Visual,
    old: Option<usize>,
    live: LiveColors,
    spring_c: Spring,
    spring_l: Spring,
    instant: bool,
    reduced_motion: bool,
) -> bool {
    use crate::runtime::motion::tracks::RetreatingShadow;
    fn prev_vis<'a>(old_nodes: &'a [Node], vis: &'a Visual, old: Option<usize>) -> Option<&'a Visual> {
        let o = old?;
        Some(if old_nodes[o].is_moved_stub() { vis } else { &old_nodes[o].vis })
    }
    let prev = prev_vis(old_nodes, vis, old);
    let fade_instant = instant || reduced_motion || spring_c == Spring::NONE;
    let prev_retreating = if retreating_shadows.is_empty() { None } else { retreating_shadows.remove(&id) };
    let mut next_retreating: Vec<RetreatingShadow> = Vec::new();
    let mut dropped_retreating = false;
    for (k, sh) in vis.shadows.iter().take(P_SHADOWS.len()).enumerate() {
        let alpha_cast = vis.shadow_is_alpha_cast(k);
        let prev_authored = prev.and_then(|o| o.shadows.get(k).copied().map(|s| (s, o.shadow_is_alpha_cast(k))));
        let prev_retreat = prev_retreating
            .as_ref()
            .and_then(|r| r.iter().find(|rs| rs.slot as usize == k).copied())
            .filter(|_| scene.store().is_animating(id, P_SHADOWS[k]));
        if let Some((w, w_alpha)) = prev_authored {
            // An inset ring where a box shadow was, or a swap between box and alpha cast, is a
            // different shadow kind: it lands rather than morphing between the two.
            let slot_instant = instant || w.inset != sh.inset || w_alpha != alpha_cast;
            if !(k == 0 && live.shadow) {
                commit_paint(scene, id, P_SHADOWS[k], Some(w.color), sh.color, spring_c, slot_instant);
            }
            commit_paint(scene, id, P_SHADOW_GEO[k], Some(shadow_geo(&w)), shadow_geo(sh), spring_l, slot_instant);
        } else if let Some(rs) = prev_retreat {
            let w = rs.shadow;
            let slot_instant = fade_instant || w.inset != sh.inset || rs.alpha_cast != alpha_cast;
            if slot_instant {
                if !(k == 0 && live.shadow) {
                    scene.store_mut().remove(id, P_SHADOWS[k]);
                }
                scene.store_mut().remove(id, P_SHADOW_GEO[k]);
                dropped_retreating = true;
            } else {
                if !(k == 0 && live.shadow) {
                    commit_paint(scene, id, P_SHADOWS[k], Some(w.color), sh.color, spring_c, false);
                }
                commit_paint(scene, id, P_SHADOW_GEO[k], Some(shadow_geo(&w)), shadow_geo(sh), spring_l, false);
            }
        } else if prev.is_some() {
            // Shadow added on a staying element: fade in on the colour spring at its own geometry.
            if fade_instant {
                if !(k == 0 && live.shadow) {
                    scene.store_mut().remove(id, P_SHADOWS[k]);
                }
                scene.store_mut().remove(id, P_SHADOW_GEO[k]);
            } else {
                if !(k == 0 && live.shadow) {
                    if sh.color.a > 0.0 {
                        scene.snap(id, P_SHADOWS[k], sh.color.alpha(0.0));
                        scene.animate(id, P_SHADOWS[k], sh.color, spring_c);
                    } else {
                        scene.store_mut().remove(id, P_SHADOWS[k]);
                    }
                }
                scene.store_mut().remove(id, P_SHADOW_GEO[k]);
            }
        } else {
            if !(k == 0 && live.shadow) {
                commit_paint(scene, id, P_SHADOWS[k], None, sh.color, spring_c, instant);
            }
            commit_paint(scene, id, P_SHADOW_GEO[k], None, shadow_geo(sh), spring_l, instant);
        }
    }
    for k in vis.shadows.len()..P_SHADOWS.len() {
        let prev_authored = prev.and_then(|o| o.shadows.get(k).copied().map(|s| (s, o.shadow_is_alpha_cast(k))));
        let prev_retreat = prev_retreating
            .as_ref()
            .and_then(|r| r.iter().find(|rs| rs.slot as usize == k).copied());
        if let Some((was, was_alpha)) = prev_authored {
            let live_anim = scene.store().is_animating(id, P_SHADOWS[k]);
            let live_color = if live_anim {
                scene.get(id, P_SHADOWS[k]).unwrap_or(was.color)
            } else {
                was.color
            };
            if !fade_instant && (live_color.a > 0.0 || live_anim) {
                let live_sh = if scene.store().is_animating(id, P_SHADOW_GEO[k])
                    && let Some(g) = scene.get(id, P_SHADOW_GEO[k])
                {
                    crate::el::Shadow { x: g.x, y: g.y, blur: g.w.max(0.0), spread: g.h, ..was }
                } else {
                    was
                };
                let gone = crate::el::Shadow { color: live_color.alpha(0.0), ..live_sh };
                scene.store_mut().remove(id, P_SHADOW_GEO[k]);
                if !live_anim {
                    scene.set(id, P_SHADOWS[k], was.color);
                }
                scene.animate(id, P_SHADOWS[k], gone.color, spring_c);
                next_retreating.push(RetreatingShadow { slot: k as u8, alpha_cast: was_alpha, shadow: gone });
            } else {
                scene.store_mut().remove(id, P_SHADOWS[k]);
                scene.store_mut().remove(id, P_SHADOW_GEO[k]);
                if prev_retreat.is_some() || live_anim {
                    dropped_retreating = true;
                }
            }
        } else if let Some(retreat) = prev_retreat {
            if !fade_instant && scene.store().is_animating(id, P_SHADOWS[k]) {
                next_retreating.push(retreat);
            } else {
                scene.store_mut().remove(id, P_SHADOWS[k]);
                scene.store_mut().remove(id, P_SHADOW_GEO[k]);
                dropped_retreating = true;
            }
        }
    }
    if !next_retreating.is_empty() {
        retreating_shadows.insert(id, next_retreating);
    }
    if let Some(&g) = vis.gradient.as_deref() {
        let was = prev_vis(old_nodes, vis, old).and_then(|o| o.gradient.as_deref().copied());
        for k in 0..2 {
            if !live.gradient[k] {
                commit_paint(scene, id, P_GRADIENT[k], was.map(|w| w[k]), g[k], spring_c, instant);
            }
        }
    }
    if let Some(rg) = &vis.radial {
        for (k, &(_, c)) in rg.stops.iter().take(P_RADIAL.len()).enumerate() {
            let was = prev_vis(old_nodes, vis, old).and_then(|o| o.radial.as_ref()?.stops.get(k).map(|s| s.1));
            commit_paint(scene, id, P_RADIAL[k], was, c, spring_c, instant);
        }
    }
    if let Some(ol) = vis.outline {
        let was = prev_vis(old_nodes, vis, old).and_then(|o| o.outline.map(|w| w.color));
        commit_paint(scene, id, P_OUTLINE, was, ol.color, spring_c, instant);
    }
    let was_b = prev_vis(old_nodes, vis, old).map(|o| o.brightness);
    let to_b = vis.brightness;
    if was_b != Some(to_b) || (instant && scene.store().has(id, P_BRIGHTNESS)) {
        let anim = vis.brightness_motion.as_deref().copied().unwrap_or(spring_c.into());
        let quiet = instant || matches!(anim.curve, rune_motion::Curve::Instant);
        let tracked = scene.store().has(id, P_BRIGHTNESS);
        if tracked || (was_b.is_some() && !quiet) {
            if !tracked {
                scene.set(id, P_BRIGHTNESS, was_b.unwrap_or(1.0));
            }
            if quiet {
                scene.set(id, P_BRIGHTNESS, to_b);
            } else if scene.store().target(id, P_BRIGHTNESS) != Some(to_b) {
                scene.animate(id, P_BRIGHTNESS, to_b, anim);
            }
        }
    }
    dropped_retreating
}

/// True when `nodes[i]` has the same parent, frame, visual, text colour, transition and
/// resting scene state as `old_nodes[old]`, so `apply`'s per-node diff has nothing to move.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn unchanged_node_resting(
    tree: &types::TreeState,
    scene: &Scene,
    motion: &crate::runtime::tracks::MotionState,
    nodes: &[Node],
    new_geom: types::NodeGeom<'_>,
    old_geom: types::NodeGeom<'_>,
    i: usize,
    old: Option<usize>,
    scene_rect: MRect,
    parent_virtual: Option<&crate::el::virtual_list::VirtualList>,
    reorder_jump: impl FnOnce() -> f32,
) -> bool {
    let Some(o_idx) = old else { return false };
    let o = tree.node(o_idx);
    if o.is_moved_stub() {
        return false;
    }
    let n = &nodes[i];
    if o.deferred_offscreen() != n.deferred_offscreen() {
        return false;
    }
    let plain_cold = |nd: &Node| {
        !nd.has_inline_cold()
            && nd.cold.get().is_none_or(|c| {
                c.transition.is_none()
                && c.rare.get().is_none_or(|r| {
                    r.matched.is_none()
                        && r.matched_motion.is_none()
                        && r.looping.is_none()
                        && r.loop_times.is_none()
                        && r.live.is_empty()
                        && r.retired_size_frac == 0
                        && r.transition_motion.is_none()
                        && r.transition_opacity_motion.is_none()
                        && r.frame_motion.is_none()
                        && r.opacity_motion.is_none()
                })
            })
    };
    new_geom.local(nodes, i) == old_geom.local_with_parent(o, o.parent().and_then(|p| tree.get_node(p)))
        && n.hidden() == o.hidden()
        && !n.vis_flags.ride_trailing()
        && !o.vis_flags.ride_trailing()
        && !o.scale_track()
        && n.static_scale == 1.0
        && !o.group_fade()
        && n.parent().map(|p| nodes[p].id) == o.parent().map(|p| tree.node(p).id)
        && plain_cold(n)
        && plain_cold(o)
        && (motion.flying.is_empty() || !motion.flying.iter().any(|f| f.0 == n.id))
        && !motion.has_retreating_shadows(n.id)
        && (tree.aspect_snap.is_empty() || !tree.aspect_snap.contains(&n.id))
        && !parent_virtual.is_some_and(crate::el::virtual_list::VirtualList::replaced_view)
        && memo_reuse::same_visual(&n.vis, &o.vis)
        && text_color(n) == text_color(o)
        && n.text().is_none_or(|t| {
            t.reveal < 0.0 || motion.reveal_caught_up_content(n.id, t.display_str(n.input.as_deref()))
        })
        && scene.is_resting_at(n.id, scene_rect)
        && (motion.stacks.is_empty()
            || n.parent().is_none_or(|p| nodes[p].growth.is_none())
            || reorder_jump() == 0.0)
}
