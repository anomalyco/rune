//! Elements that fly to their place on one screen path: `El::matched` pairs and `Tx::launch`.

#[doc(hidden)] pub use super::launches::LaunchTraceEvent;
#[doc(hidden)] pub use super::launches::{Launches, VisibleRect};
use super::launches::{Airborne, LaunchEffect, LaunchPhase, Launched};
use super::*;

mod cold;

type ArrivalMap<'a> = HashMap<&'a str, (usize, bool, &'a Rc<str>)>;

const LAZY_INDEX_MIN_LEN: usize = 9;
const NODE_SCAN_MISS_LIMIT: usize = 1;
const ID_SCAN_MISS_LIMIT: usize = 2;

/// Per-call `NodeId -> usize` lookup (zero rest residency): direct-index hint, bounded reverse
/// scan on early misses or tiny slices, then lazy `FxHashMap`. Assumes per-snapshot `NodeId`
/// uniqueness on hint hit (matching `NodeIndex` and `painted_source`); misses keep last-wins.
#[derive(Default)]
struct LazyIdIndex { map: Option<HashMap<NodeId, usize>>, misses: usize }

impl LazyIdIndex {
    #[inline] fn as_map(&self) -> Option<&HashMap<NodeId, usize>> { self.map.as_ref() }
    fn get_or_build_ids(&mut self, ids: &[NodeId]) -> &HashMap<NodeId, usize> {
        self.map.get_or_insert_with(|| build_id_map(ids))
    }
    #[inline] fn get_tree_node(&mut self, tree: &types::TreeState, hint: usize, id: NodeId) -> Option<usize> {
        if tree.get_node(hint).is_some_and(|n| n.id == id) { return Some(hint); }
        if tree.is_empty() { return None; }
        if let Some(map) = &self.map { return map.get(&id).copied(); }
        if tree.live_len() < LAZY_INDEX_MIN_LEN || self.misses < NODE_SCAN_MISS_LIMIT {
            self.misses = self.misses.saturating_add(1);
            return tree.walk_nodes().filter(|(_, n)| n.id == id).map(|(k, _)| k).last();
        }
        self.map.get_or_insert_with(|| build_tree_node_map(tree)).get(&id).copied()
    }
    #[cfg(test)]
    #[inline] fn get_node(&mut self, nodes: &[Node], hint: usize, id: NodeId) -> Option<usize> {
        if nodes.get(hint).is_some_and(|n| n.id == id) { return Some(hint); }
        if nodes.is_empty() { return None; }
        if let Some(map) = &self.map { return map.get(&id).copied(); }
        if nodes.len() < LAZY_INDEX_MIN_LEN || self.misses < NODE_SCAN_MISS_LIMIT {
            self.misses = self.misses.saturating_add(1);
            return nodes.iter().rposition(|n| n.id == id);
        }
        self.map.get_or_insert_with(|| build_node_map(nodes)).get(&id).copied()
    }
    #[inline] fn get_id(&mut self, ids: &[NodeId], hint: usize, id: NodeId) -> Option<usize> {
        if ids.get(hint) == Some(&id) { return Some(hint); }
        if ids.is_empty() { return None; }
        if let Some(map) = &self.map { return map.get(&id).copied(); }
        if ids.len() < LAZY_INDEX_MIN_LEN || self.misses < ID_SCAN_MISS_LIMIT {
            self.misses = self.misses.saturating_add(1);
            return ids.iter().rposition(|&existing| existing == id);
        }
        self.map.get_or_insert_with(|| build_id_map(ids)).get(&id).copied()
    }
}

#[cold] #[inline(never)]
fn build_tree_node_map(tree: &types::TreeState) -> HashMap<NodeId, usize> {
    let mut map = HashMap::with_capacity_and_hasher(tree.live_len(), Default::default());
    for (k, n) in tree.walk_nodes() { map.insert(n.id, k); }
    map
}

#[cfg(test)]
#[cold] #[inline(never)]
fn build_node_map(nodes: &[Node]) -> HashMap<NodeId, usize> {
    let mut map = HashMap::with_capacity_and_hasher(nodes.len(), Default::default());
    for (k, n) in nodes.iter().enumerate() { map.insert(n.id, k); }
    map
}

#[cold] #[inline(never)]
fn build_id_map(ids: &[NodeId]) -> HashMap<NodeId, usize> {
    let mut map = HashMap::with_capacity_and_hasher(ids.len(), Default::default());
    for (k, &id) in ids.iter().enumerate() { map.insert(id, k); }
    map
}

/// A poll can insert or remove rows before input commits in the same frame.
/// Layout belongs to the current nodes, but the source's rect and its parent's
/// clip still belong to the last paint. Never borrow a different node's slot.
fn painted_source(tree: &types::TreeState, paint: &paint_state::PaintState, i: usize, scale: f32) -> Option<([f32; 4], [f32; 4])> {
    let built = |j: usize| {
        let id = tree.node(j).id;
        if tree.built_ids.get(j) == Some(&id) { Some(j) } else { tree.built_ids.iter().position(|&old| old == id) }
    };
    let (oi, raw) = { let oi = built(i)?; (oi, *paint.drawn.get(oi)?) };
    let rect = if raw == [0.0; 4] { raw } else { crate::runtime::elements::spatial_offset_xywh_from(paint, scale, oi, raw) };
    let parent = tree.node(i).parent().and_then(built);
    let clip = crate::runtime::elements::spatial_clip_px_from(paint, oi, screen_clip_of(parent, &paint.inh_scratch, &paint.inh_mods, &paint.inh_clips, &paint.inh_cold, &paint.turn_scratch));
    Some((rect, clip.map(|v| v / scale)))
}

impl tracks::MotionState {
    /// Starts the text flights and launches handlers asked for this frame.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn capture_flights(
        &mut self,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        paint: &mut paint_state::PaintState,
        text: &mut TextSystem,
        scale: f32,
        viewport: (f32, f32),
        t: f64,
        tracing: bool,
        tx: &mut Tx,
    ) {
        for (source, target) in tx.take_cold(|cold| &mut cold.text_flights) {
            self.capture_text_flight(tree, geom, paint, text, scale, viewport, t, source, target);
        }
        for request in tx.take_cold(|cold| &mut cold.launches) {
            self.capture_launch(tree, geom, paint, scale, viewport, request, tracing);
        }
    }

    /// Flights drawn within a quarter of a device pixel of where their layout would show them,
    /// and moving under that a frame (60 Hz) faster than it: as good as landed, kept in the
    /// air only by their springs' settle tails. They draw on the same pixels landed.
    #[doc(hidden)] pub fn landing_flights(&self, scene: &Scene, scale: f32) -> Vec<NodeId> {
        let near = 0.25 / scale.max(1.0);
        let within = |v: rune_motion::Vec2| v.x.abs().max(v.y.abs()) <= near;
        self.flying.iter().map(|f| f.0).filter(|&id| {
            let Some([p, v]) = scene.path_lead(id) else { return false };
            let [bp, bv] = self.launches.lead(scene, id);
            let add = |a: rune_motion::Vec2, b: rune_motion::Vec2| rune_motion::Vec2::new(a.x + b.x, a.y + b.y);
            let v = add(v, bv);
            within(add(p, bp)) && within(rune_motion::Vec2::new(v.x / 60.0, v.y / 60.0))
        }).collect()
    }

    /// Releases `Tx::launch_gated` live gates once their flights are visually settled (within
    /// 1.5 pt of rest), without snapping the flight's own sub-pixel spring tail. Returns whether
    /// any live gate flipped to `1.0` so `step_motion` can re-latch live bindings immediately.
    #[inline]
    #[doc(hidden)] pub fn release_settled_gates(&mut self, scene: &Scene) -> bool {
        if self.launches.launches.is_empty() { return false; }
        self.release_settled_gates_cold(scene)
    }
    #[cold]
    #[inline(never)]
    fn release_settled_gates_cold(&mut self, scene: &Scene) -> bool {
        let mut released = Vec::new();
        for launch in &mut self.launches.launches {
            if let LaunchPhase::Airborne(Airborne::Launched(f)) = &mut launch.phase
                && f.gate.is_some()
                && f.drawn.is_some()
            {
                let settled = match scene.path_lead(f.id) {
                    None => !scene.store().has(f.id, prop::TRAVEL),
                    Some([p, _]) => {
                        let ([ox, oy], _) = f.blend(scene);
                        (p.x + ox).abs().max((p.y + oy).abs()) <= 1.5
                    }
                };
                if settled && let Some(g) = f.gate.take() {
                    released.push(g);
                }
            }
        }
        if released.is_empty() { false } else { self.launches.release_gates(released) }
    }

    /// Lands flight `id` at its layout, as if it had landed: it rides its parent from here.
    #[doc(hidden)] pub fn land_flight(&mut self, scene: &mut Scene, id: NodeId, tracing: bool) {
        self.flying.retain(|f| f.0 != id);
        self.launches.keep(&self.flying, tracing);
        self.flight_clips.keep(&self.flying);
        scene.land_path(id);
    }

    /// Shared-element motion (`El::matched`): each of the last commit's matched elements that
    /// left the tree hands its geometry, radius, fill and opacity to the element with its id that
    /// just mounted. Costs nothing without matched elements; else O(matched), plus one pass over
    /// the old nodes when a pair matches.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn match_elements(
        &mut self,
        tree: &types::TreeState,
        old_geom: types::NodeGeom<'_>,
        paint: &paint_state::PaintState,
        scene: &mut Scene,
        commit: &mut commit::CommitState,
        nodes: &[Node],
        new_geom: types::NodeGeom<'_>,
        arrivals: &[(Rc<str>, usize, bool)],
        tx: &Tx,
        instant: bool,
        reduced_motion: bool,
        root_dy: f32,
        scale: f32,
    ) {
        let mut by_id: HashMap<&str, (usize, bool, &Rc<str>)> =
            HashMap::with_capacity_and_hasher(arrivals.len(), Default::default());
        for (key, i, arriving) in arrivals {
            if by_id.insert(&**key, (*i, *arriving, key)).is_some() {
                self.warn_duplicate_match(commit, key);
            }
        }
        let mut ordered: Vec<(usize, &Rc<str>)> = by_id.values().map(|&(i, _, key)| (i, key)).collect();
        rune_core::sort::small_sort_unstable_by(&mut ordered, |a, b| a.0 < b.0);
        let current: Vec<(Rc<str>, NodeId)> =
            ordered.into_iter().map(|(i, key)| (Rc::clone(key), nodes[i].id)).collect();
        let old = std::mem::replace(&mut self.matched, current);
        // Under Reduce Motion the old one exits and the new one enters, each by its own
        // transition (a crossfade in place) and with the parents it leaves or enters with.
        if instant || tx.commit.lands() || old.is_empty() { return; }
        let env = cold::MatchEnv { tree, old_geom, paint, nodes, tx, root_dy, scale };
        if reduced_motion {
            cold::match_elements_reduced(&by_id, old, &env, scene);
            return;
        }
        // While both trees are available, a pending input launch whose source left with a paired
        // element moves its placeholder receiver to the arriving input (committing at takeoff), and
        // an already-airborne launch whose bubble stays live carries its guard across card re-matches.
        if self.launches.pending() || self.launches.has_live_airborne_source(tree) {
            cold::rebind_placeholder_receivers(&mut self.launches, &by_id, &old, &env, scene);
        }
        self.apply_matched_pairs(&by_id, old, &env, scene, new_geom);
    }

    #[cold] #[inline(never)]
    fn apply_matched_pairs(
        &mut self,
        by_id: &ArrivalMap<'_>,
        old: Vec<(Rc<str>, NodeId)>,
        env: &cold::MatchEnv<'_>,
        scene: &mut Scene,
        new_geom: types::NodeGeom<'_>,
    ) {
        let (tree, paint, nodes, tx, root_dy, scale) = (env.tree, env.paint, env.nodes, env.tx, env.root_dy, env.scale);
        let mut old_index = LazyIdIndex::default();
        let mut built_index = LazyIdIndex::default();
        // Descendants first: matching an element unmounts its old subtree, matched ones included.
        for (key, from) in old.into_iter().rev() {
            let Some(i) = matched_arrival_index(by_id, &key, from, nodes, tree, scene) else { continue };
            let to = nodes[i].id;
            let Some(from_i) = old_index.get_tree_node(tree, i, from) else { continue };
            // Scroll offsets and ancestor zoom live outside the scene: start where `from` was seen
            // on screen. They come from the last build, which a commit earlier in the same frame
            // (a glide's poll before the key that closes it) leaves in place, so look nodes up by id.
            let direct_parent = tree.node(from_i).parent();
            let from_parent_direct = direct_parent.and_then(|p| built_index.get_id(&tree.built_ids, p, tree.node(p).id));
            let from_parent_built = from_parent_direct.or_else(|| {
                std::iter::successors(direct_parent.and_then(|p| tree.node(p).parent()), |&p| tree.node(p).parent())
                    .find_map(|p| built_index.get_id(&tree.built_ids, p, tree.node(p).id))
            });
            let from_parent_inh = from_parent_direct.and_then(|k| paint.inh_scratch.get(k)).copied();
            let from_spatial_off = flight_clip::spatial_child_offset_pt(from_parent_direct, paint, scale);
            let (from_seen, from_override_stops, from_clip_stops) =
                self.flight_clips.drawn_with_stops(from).unwrap_or_else(|| {
                    let seen = if self.launches.flying(from) {
                        flight_clip::Seen::UNCLIPPED
                    } else {
                        flight_clip::seen_of(from_parent_built, paint, scale)
                    };
                    (seen, None, None)
                });
            let from_stops = if flight_clip::has_stop_fade(from_seen.fade) {
                from_override_stops
                    .or_else(|| tree.has_fade_stops.then_some(tree.fade_stops))
                    .or(from_clip_stops)
                    .or_else(|| self.flight_clips.fade_stops())
            } else {
                None
            };
            let from_built = built_index.get_id(&tree.built_ids, from_i, from);
            let row = from_built.and_then(|k| paint.row_dy.get(k)).copied().unwrap_or(0.0);
            let flight_anim = matched_flight_anim(&nodes[i], tx);
            let rest_fill = tree.node(from_i).vis.fill;
            let fill = if scene.store().is_animating(from, P_FILL) { scene.get(from, P_FILL).unwrap_or(rest_fill) } else { rest_fill };
            let opacity = scene.get(from, prop::OPACITY);
            let anim = LayoutAnim::new(flight_anim).screen();
            if self.flying.iter().any(|f| f.0 == from) && !self.launches.launched(from) {
                let built = built_index.get_or_build_ids(&tree.built_ids);
                cold::match_geometry_from_flight(env, scene, built, cold::MidFlightArgs { from, to, from_i, from_parent_inh, from_spatial_off, row, anim });
            } else {
                let (scale, anchor, anchor_to) = if self.launches.launched(from) {
                    from_parent_inh.map_or((1.0, [0.0; 2], [0.0; 2]), |h| paint.inh_cold_of(&h).still)
                } else {
                    from_built
                        .and_then(|k| paint.inh_scratch.get(k))
                        .map_or((1.0, [0.0; 2], [0.0; 2]), |h| {
                            let c = paint.inh_cold_of(h);
                            (paint.inh_mod_of(h).scale, c.anchor, c.anchor_to)
                        })
                };
                let source = from_parent_inh.map_or([0.0; 2], |h| if self.launches.launched(from) {
                    let cover = paint.inh_cold_of(&h).cover;
                    [h.dx - cover[0], h.dy - cover[1]]
                } else {
                    [h.dx + from_spatial_off[0], h.dy + from_spatial_off[1]]
                });
                let offset = rune_motion::Vec2::new(source[0], source[1] + row - root_dy);
                scene.match_geometry_scaled(
                    from,
                    to,
                    scale,
                    rune_motion::Vec2::new(anchor[0], anchor[1] - root_dy),
                    rune_motion::Vec2::new(anchor_to[0], anchor_to[1] - root_dy),
                    offset,
                    anim,
                );
            }
            let (from_path, to_path) = (tree.node(from_i).path.as_str(), nodes[i].path.as_str());
            if let Some(built) = built_index.as_map() {
                cold::record_matched_handovers(self, scene, built, paint, (from_path, to_path), scale);
            } else {
                for h in scene.take_handovers() {
                    let start = [h.start.x, h.start.y, h.start.w, h.start.h];
                    let from_k = if h.from == from { from_built } else { built_index.get_id(&tree.built_ids, from_i, h.from) };
                    let from_rect = from_k
                        .and_then(|k| paint.drawn.get(k).map(|&d| crate::runtime::elements::spatial_offset_xywh_from(paint, scale, k, d)))
                        .unwrap_or(start);
                    self.record_handover(tracks::RecordedHandover {
                        from_path: from_path.to_owned(), to_path: to_path.to_owned(), to_id: h.to, from_rect, start_rect: start,
                    });
                }
            }
            let live = |p: crate::live::Property| nodes[i].live.iter().any(|b| b.property == p);
            if fill != nodes[i].vis.fill && !live(crate::live::Property::Fill) {
                scene.set(to, P_FILL, fill);
                scene.animate(to, P_FILL, nodes[i].vis.fill, Anim { token: 0, ..flight_anim });
            }
            if let Some(o) = opacity.filter(|&o| o != nodes[i].vis.opacity) && !live(crate::live::Property::Opacity) {
                scene.set(to, prop::OPACITY, o);
                scene.animate(to, prop::OPACITY, nodes[i].vis.opacity, Anim { token: 0, ..flight_anim });
            }
            // Its content mounted with it and flies as part of what was seen, so none of it fades
            // in on its own (each fresh level under a present parent otherwise would).
            for j in i + 1..nodes.len() {
                if !std::iter::successors(nodes[j].parent(), |&p| nodes[p].parent()).any(|p| p == i) { break; }
                scene.enter_now(nodes[j].id);
            }
            self.flying.retain(|f| f.0 != to);
            self.flying.push((to, new_geom.local(nodes, i)));
            let in_place = nodes[i].vis.flight_in_place;
            let unclipped = tx.cold().is_some_and(|cold| cold.unclipped_flights) && !in_place;
            self.launches.unclip(to, unclipped);
            if !in_place && !unclipped {
                self.flight_clips.set(to, from_seen, from_stops);
            } else {
                self.flight_clips.remove(to);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn capture_text_flight(
        &mut self,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        paint: &mut paint_state::PaintState,
        text: &mut TextSystem,
        scale: f32,
        viewport: (f32, f32),
        t: f64,
        source: String,
        target: String,
    ) {
        let Some((i, n)) = tree.walk_nodes().find(|(_, n)| crate::flight::selects(&source, &n.path, n.key.as_deref())) else { return };
        let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout()) else { return };
        let Some((r, clip)) = painted_source(tree, paint, i, scale) else { return };
        if spec.redacted || spec.display_str(n.input.as_deref()).is_empty() { return; }
        let (rect, origin) = text_extent(geom.inset(n), spec, laid.view(), r, scale);
        let clip = [rect.x.max(clip[0]).max(0.0), rect.y.max(clip[1]).max(0.0),
            (rect.x + rect.w).min(clip[2]).min(viewport.0), (rect.y + rect.h).min(clip[3]).min(viewport.1)];
        if rect.w <= 0.0 || clip[2] <= clip[0] || clip[3] <= clip[1] { return; }
        if paint.is_snapshot() {
            self.flights.push(TextFlight::new(source, target, rect, clip, Vec::new(), scale, t));
            return;
        }
        paint.glyph_scratch.clear();
        text.set_glyph_inks(spec.color, &[]);
        // From outlines where text draws them, which a flight's zoom magnifies without blurring.
        text.set_emit(text.moving_emit());
        if let Some(tab) = n.cold.get().and_then(|c| c.tabular_layout.as_deref()) {
            text.glyphs_for_tabular(tab, [origin[0] * scale, origin[1] * scale], 1.0, false, f32::NEG_INFINITY..f32::INFINITY, &mut paint.glyph_scratch);
        } else {
            for p in laid.view().pieces() {
                text.glyphs_in_lines(p.layout, p.line_range(), [origin[0] * scale + p.x, origin[1] * scale + p.y], 1.0, false, &mut paint.glyph_scratch);
            }
        }
        text.set_emit(crate::text::outline::Emit::Atlas);
        let color = spec.color;
        let srgb = paint.srgb_blend();
        // Colour glyphs live in the image atlas, which may move them before the flight ends.
        let glyphs = paint.glyph_scratch.iter().filter(|q| q.color == 0 && q.rect[1] < clip[3] * scale && q.rect[1] + q.rect[3] > clip[1] * scale)
            .map(|q| glyph(q, premul(color, 1.0, srgb), clip.map(|v| v * scale), [0.0; 4])).collect();
        self.flights.push(TextFlight::new(source, target, rect, clip, glyphs, scale, t).with_outline_generation(text.atlas.outlines.generation()));
    }

    /// `Tx::launch`, before the commit: where the source's text starts on screen (on the source
    /// itself, or on its first drawn text descendant when `source` is a container row).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn capture_launch(
        &mut self,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        paint: &paint_state::PaintState,
        scale: f32,
        viewport: (f32, f32),
        request: crate::flight::LaunchRequest,
        tracing: bool,
    ) {
        let crate::flight::LaunchRequest { source, target, gate, clearance } = request;
        let Some((i, n)) = tree.walk_nodes().find(|(_, n)| crate::flight::selects(&source, &n.path, n.key.as_deref())) else {
            cold::capture_launch_miss(&mut self.launches, tracing, target, gate, "source_not_found");
            return;
        };
        let Some((src_id, origin, from_clip, source_rect)) = cold::find_launch_source(tree, geom, paint, i, scale, viewport) else {
            cold::capture_launch_miss(&mut self.launches, tracing, target, gate, "source_no_text");
            return;
        };
        // The keyed source owns the fill even when its text lives in a child.
        let from_fill = n.vis.launch_fill.or_else(|| cold::composite_launch_fill(tree, i, clearance));
        self.launches.wait(if n.text().is_some() { n.id } else { src_id }, target, origin, from_clip, source_rect, from_fill, gate, clearance, tracing);
    }

    /// `Tx::launch`, in the commit: each destination that just mounted starts with its first
    /// text where its source's text was seen (slot-aligned when scrolled deeply inside its clip),
    /// at its own size, and flies to its place clipped to its launching slot's bottom edge.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn launch_elements(
        &mut self,
        tree: &types::TreeState,
        paint: &paint_state::PaintState,
        scene: &mut Scene,
        nodes: &[Node],
        new_geom: types::NodeGeom<'_>,
        commit: &commit::CommitState,
        tx: &Tx,
        instant: bool,
        now: f64,
        scale: f32,
        reduced_motion: bool,
        tracing: bool,
    ) {
        let mounts = self.launches.commit();
        if mounts.is_empty() { return; }
        if instant || tx.commit.lands() || reduced_motion {
            let reason = if reduced_motion { "reduced_motion" } else if tx.commit.lands() { "settle" } else { "instant" };
            for LaunchEffect::Mount { attempt, .. } in mounts { self.launches.miss(attempt, reason, tracing); }
            return;
        }
        let mut old_index = LazyIdIndex::default();
        let mut built_index = LazyIdIndex::default();
        for mount in mounts {
            let LaunchEffect::Mount { attempt, source, receiver, target, from, from_clip, source_rect, from_fill, gate, clearance } = mount;
            let Some(i) = nodes.iter().position(|n| crate::flight::selects(&target, &n.path, n.key.as_deref())) else {
                self.launches.miss(attempt, "target_not_found", tracing);
                continue;
            };
            let to = nodes[i].id;
            if !matches!(scene.phase(to), Some(PresencePhase::Exiting { .. }))
                && old_index.get_tree_node(tree, i, to).is_some()
            {
                self.launches.miss(attempt, "target_already_mounted", tracing);
                continue;
            }
            let within = |mut j: usize| {
                for _ in 0..nodes.len() {
                    match nodes[j].parent() {
                        Some(p) if p == i => return true,
                        Some(p) if p != j => j = p,
                        _ => return false,
                    }
                }
                false
            };
            // Its first text, or its own top-left.
            let t = new_geom.target(nodes, i);
            let rel = (i..nodes.len()).take_while(|&j| j == i || within(j)).find_map(|j| {
                let (Some(spec), Some(laid)) = (&nodes[j].text(), &nodes[j].text_layout()) else { return None };
                let r = new_geom.target(nodes, j);
                let (_, origin) = text_extent(new_geom.inset(&nodes[j]), spec, laid.view(), [r[0], r[1], r[2] - r[0], r[3] - r[1]], scale);
                Some([origin[0] - t[0], origin[1] - t[1]])
            }).unwrap_or([0.0; 2]);
            // Scroll offsets live outside the scene: subtract the destination's. Under a still
            // scale, its screen point maps back through it to where it is laid out. Both come
            // from the last build, which a commit earlier in the same frame leaves in place.
            let (mut shift, mut zoom) = ([0.0; 2], (1.0, [0.0; 2], [0.0; 2]));
            if let Some(h) = std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent())
                .find_map(|p| built_index.get_id(&tree.built_ids, p, nodes[p].id))
                .and_then(|k| paint.inh_scratch.get(k))
            {
                let c = paint.inh_cold_of(h);
                shift = [h.dx - c.cover[0], h.dy - c.cover[1]];
                zoom = c.still;
            }
            let (k, anchor, anchor_to) = zoom;
            let (w, h) = (t[2] - t[0], t[3] - t[1]);
            // When the source scrolled deeply inside its slot (e.g. a 14+ line prompt in a 180 pt
            // editor), the origin-aligned target sits completely above the visible slot; align its
            // top to the slot's top so it feeds cleanly up out of the editor instead of skipping.
            // Scale `rel[1]` and `h` by `k` so ancestor zoom matches screen-space `from`/`from_clip`.
            let mut from_adj = from;
            let mut hidden_top = 0.0;
            if let Some(fc) = from_clip {
                let screen_top = from[1] - rel[1] * k;
                let screen_bottom = screen_top + h * k;
                if screen_bottom <= fc[1] + 24.0 {
                    from_adj[1] = fc[1] + rel[1] * k;
                } else {
                    hidden_top = (fc[1] - screen_top).max(0.0);
                }
            }
            let at = |axis: usize| anchor[axis] + (from_adj[axis] - anchor_to[axis]) / k - rel[axis] - shift[axis];
            let start = MRect::new(at(0), at(1), w, h);
            let spring = tx.motion.map_or(crate::tok::motion::REFLOW, MotionSource::spring);
            scene.launch(to, start, LayoutAnim::new(spring).screen());
            let rise = super::launches::Rise::new(from_adj[1] - rel[1] * k, start.x - t[0], commit.flight_target_y(nodes, new_geom, i) - start.y, clearance, nodes, new_geom, i);
            // A rising launch passes over scrolling text. Keep its backing
            // solid from takeoff so the moving words never mix with it.
            let fill = nodes[i].vis.fill;
            if fill.a > 0.0 {
                scene.set(to, P_FILL, from_fill.unwrap_or_else(|| if rise.is_some() { fill } else { fill.alpha(0.0) }));
                scene.animate(to, P_FILL, fill, spring);
            }
            self.flying.retain(|f| f.0 != to);
            self.flying.push((to, new_geom.local(nodes, i)));
            self.flight_clips.remove(to);
            self.launches.launched_from(source, receiver, now);
            self.launches.push_trace(
                tracing,
                LaunchTraceEvent {
                    ev: "takeoff",
                    target: target.clone(),
                    from: Some(from_adj),
                    from_clip,
                    start: Some([start.x, start.y, start.w, start.h]),
                    to: Some([t[0], t[1], w, h]),
                    reason: None,
                },
            );
            self.launches.take_off(
                attempt,
                Launched {
                    id: to,
                    source,
                    target,
                    rise,
                    shift,
                    drawn: None,
                    drift: [0.0; 2],
                    pass: None,
                    folded: [0.0; 2],
                    folded_at: [0.0; 2],
                    from_clip,
                    hidden_top,
                    source_rect,
                    gate,
                },
            );
        }
    }

}

impl RuntimeCore {
    /// Physical-pixel clip `[l, t, r, b]` that node `i` (with presented top `rect_top_pt` in
    /// logical points) actually paints under: its airborne `slot_clip` when lifted by a launch,
    /// its `flight_clips` transition when flying as a matched element, or its parent's screen clip
    /// adjusted for any active retained layer.
    #[doc(hidden)] pub fn presented_node_clip_px(&self, i: usize, rect_top_pt: f32) -> [f32; 4] {
        let n = self.tree.node(i);
        let s = self.env.scale;
        if self.motion.launches().flying(n.id) {
            let target_y = self.commit.flight_target_y_tree(&self.tree, self.tree.geom(&self.commit.layout), i);
            let dest_top = n
                .parent()
                .and_then(|p| self.paint.inh_scratch.get(p))
                .map_or(target_y, |h| {
                    let c = self.paint.inh_cold_of(h);
                    let (k, a, ato) = c.still;
                    let dy = h.dy - c.cover[1];
                    ato[1] + (target_y + dy - a[1]) * k
                });
            let mut clip = self
                .motion
                .launches()
                .slot_clip(&self.scene, n.id, rect_top_pt, dest_top, s)
                .unwrap_or(crate::render::NO_CLIP);
            let parent_clip = self.screen_clip_of_parent(n.parent());
            let parent_paint = n
                .parent()
                .and_then(|p| self.paint.inh_scratch.get(p))
                .map_or(parent_clip, |h| self.paint.inh_paint_clip_of(h));
            let parent_paint_top = parent_paint[1].max(parent_clip[1]);
            if let Some(spill) = self.motion.launches().rise_spill(n.id) {
                let bottom = self.motion.launches().rise_bottom_tree(n.id, n.parent(), &self.tree, &self.paint, s)
                    .unwrap_or_else(|| parent_paint[3].min(parent_clip[3]));
                clip[3] = clip[3].min(bottom + spill * s);
            }
            if self
                .motion
                .launches()
                .source_top(n.id)
                .is_some_and(|st| st * s >= parent_paint_top - 1.0)
            {
                clip[1] = clip[1].max(parent_paint_top);
            }
            clip
        } else {
            self.motion.flight_clips().drawn_px(n.id, s).unwrap_or_else(|| {
                let c = self.screen_clip_of_parent(n.parent());
                crate::runtime::elements::spatial_clip_px_from(&self.paint, i, c)
            })
        }
    }

    /// Visible screen rect `[l, t, r, b]` (logical points) of live node `id` after a paint pass,
    /// distinguishing missing/unpainted geometry from a painted box clipped to zero visible area.
    #[doc(hidden)] pub fn visible_node_rect(&self, id: NodeId) -> VisibleRect {
        if !self.tree.built || self.paint.drawn.len() != self.tree.slot_cap() {
            return VisibleRect::Missing;
        }
        let Some(i) = self.tree.slot_of_id(id) else { return VisibleRect::Missing };
        if !self.motion.launches().flying(id) && self.subtree_exiting(i) {
            return VisibleRect::Missing;
        }
        let Some(&raw) = self.paint.drawn.get(i) else { return VisibleRect::Missing };
        if raw[2] <= 0.0 || raw[3] <= 0.0 {
            return VisibleRect::Missing;
        }
        let rect = self.offset_xywh_for_presented(i, raw);
        let s = self.env.scale.max(1e-6);
        let clip = self.presented_node_clip_px(i, rect[1]);
        let [l, t] = [rect[0].max(clip[0] / s), rect[1].max(clip[1] / s)];
        let [rr, bb] = [(rect[0] + rect[2]).min(clip[2] / s), (rect[1] + rect[3]).min(clip[3] / s)];
        if rr > l && bb > t { VisibleRect::Rect([l, t, rr, bb]) } else { VisibleRect::ClippedOut }
    }

    #[doc(hidden)] pub fn receiver_mounted(&self, id: NodeId) -> bool {
        self.tree.slot_of_id(id).is_some_and(|i| !self.subtree_exiting(i))
    }

    #[inline]
    #[doc(hidden)] pub fn step_placeholder_clearance(&mut self) {
        if !self.motion.launches().has_recent_sources() { return; }
        self.step_placeholder_clearance_cold();
    }
    #[cold]
    #[inline(never)]
    fn step_placeholder_clearance_cold(&mut self) {
        if self.reduced_motion {
            self.motion.launches_mut().clear_recent_sources();
            return;
        }
        let mut recent = self.motion.launches_mut().take_recent_sources();
        self.motion.launches().step_recent_sources(
            &mut recent,
            |id| self.visible_node_rect(id),
            |id| self.receiver_mounted(id),
            self.t,
        );
        self.motion.launches_mut().restore_recent_sources(recent);
    }
}

fn matched_arrival_index(
    by_id: &ArrivalMap<'_>,
    key: &str,
    from: NodeId,
    nodes: &[Node],
    tree: &types::TreeState,
    scene: &Scene,
) -> Option<usize> {
    let Some(&(i, true, _)) = by_id.get(key) else { return None };
    let is_exiting = matches!(scene.phase(from), Some(PresencePhase::Exiting { .. }));
    (from != nodes[i].id && tree.slot_of_id(from).is_none() && scene.contains(from) && !is_exiting)
        .then_some(i)
}

fn matched_flight_anim(node: &Node, tx: &Tx) -> Anim {
    node.matched_motion
        .as_deref()
        .copied()
        .or_else(|| tx.motion.map(MotionSource::anim))
        .or_else(|| node.matched.as_ref().and_then(|m| m.1).map(Anim::from))
        .unwrap_or_else(|| Anim::from(crate::tok::motion::REFLOW))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bare_node(id: u64) -> Node {
        Node {
            id: NodeId(id),
            path: types::NodePath::from("n"),
            key: types::NodeKey::NONE,
            handlers: Default::default(),
            cold: types::NodeColdSlot::NONE,
            vis: crate::el::Visual::default(),
            taffy: rune_layout::SlotId::default(),
            epoch: 1,
            flags: types::NodeFlags::default(),
            parent_idx: types::ParentIdx::from_option(None),
            role_tag: crate::el::RoleTag::GROUP,
            vis_flags: crate::el::VisualFlags::default(),
            hover_within_idx: types::NodeTables::NO_HOVER_WITHIN,
            motion_idx: types::NodeTables::DEFAULT_MOTION,
            geom_flags: types::NodeGeomFlags::ZERO,
            layout_flags: types::NodeLayoutFlags::default(),
            lang_idx: types::NodeTables::NO_LANG,
        }
    }

    #[test]
    fn lazy_index_skips_map_on_aligned_empty_and_small_slices() {
        let mut idx = LazyIdIndex::default();
        assert_eq!(idx.get_id(&[], 0, NodeId(1)), None);
        assert!(idx.as_map().is_none());

        let small = [NodeId(1), NodeId(7), NodeId(3), NodeId(7), NodeId(5), NodeId(6), NodeId(8), NodeId(9)];
        for _ in 0..4 {
            assert_eq!(idx.get_id(&small, 99, NodeId(7)), Some(3));
        }
        assert!(idx.as_map().is_none());

        let mut aligned = LazyIdIndex::default();
        let ids: Vec<NodeId> = (10..22).map(NodeId).collect();
        for (i, &id) in ids.iter().enumerate() {
            assert_eq!(aligned.get_id(&ids, i, id), Some(i));
        }
        assert!(aligned.as_map().is_none());
    }

    #[test]
    fn lazy_index_promotes_lazily_and_keeps_last_wins() {
        let mut ids: Vec<NodeId> = (1..13).map(NodeId).collect();
        ids[1] = NodeId(42);
        ids[9] = NodeId(42);
        let mut idx = LazyIdIndex::default();
        assert_eq!(idx.get_id(&ids, 99, NodeId(42)), Some(9));
        assert!(idx.as_map().is_none());
        assert_eq!(idx.get_id(&ids, 99, NodeId(42)), Some(9));
        assert!(idx.as_map().is_none());
        assert_eq!(idx.get_id(&ids, 99, NodeId(42)), Some(9));
        assert!(idx.as_map().is_some());
        assert_eq!(idx.get_id(&ids, 99, NodeId(777)), None);

        let first = std::ptr::from_ref(idx.get_or_build_ids(&ids));
        let second = std::ptr::from_ref(idx.get_or_build_ids(&ids));
        assert_eq!(first, second);
    }

    #[test]
    fn lazy_node_index_promotes_after_single_miss() {
        let mut nodes: Vec<Node> = (1..13).map(bare_node).collect();
        nodes[2].id = NodeId(55);
        nodes[10].id = NodeId(55);
        let mut idx = LazyIdIndex::default();
        assert_eq!(idx.get_node(&nodes, 4, NodeId(5)), Some(4));
        assert!(idx.as_map().is_none());
        assert_eq!(idx.get_node(&nodes, 99, NodeId(55)), Some(10));
        assert!(idx.as_map().is_none());
        assert_eq!(idx.get_node(&nodes, 99, NodeId(55)), Some(10));
        assert!(idx.as_map().is_some());
        assert_eq!(idx.get_node(&nodes, 99, NodeId(888)), None);
    }
}
