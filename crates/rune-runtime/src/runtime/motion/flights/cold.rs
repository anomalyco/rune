//! Outlined cold helpers for [`super`] shared-element matching and launch capture.
//!
//! Keeps reduced-motion matching, placeholder-receiver rebinding, mid-flight geometry handoff,
//! handover recording, duplicate-key warnings, and launch-capture lookup/fallback helpers out
//! of line so [`tracks::MotionState::match_elements`] and `capture_launch` stay compact.

use super::*;

pub(super) struct MatchEnv<'a> {
    pub(super) tree: &'a types::TreeState, pub(super) old: types::OldTreeView<'a>,
    pub(super) old_geom: types::NodeGeom<'a>, pub(super) paint: &'a paint_state::PaintState,
    pub(super) tx: &'a Tx, pub(super) root_dy: f32, pub(super) scale: f32,
}

pub(super) struct MidFlightArgs {
    pub(super) from: NodeId, pub(super) to: NodeId, pub(super) from_i: usize,
    pub(super) from_parent_inh: Option<Inh>, pub(super) from_spatial_off: [f32; 2],
    pub(super) row: f32, pub(super) anim: LayoutAnim,
}

impl tracks::MotionState {
    #[cold] #[inline(never)]
    pub(super) fn warn_duplicate_match(&mut self, commit: &mut commit::CommitState, key: &Rc<str>) {
        let message = || format!("duplicate matched id {key:?}: the last element in tree order is matched; give each element its own id");
        commit.push_key_warning(message);
        #[cfg(debug_assertions)]
        if !self.matched_warned.contains(key) {
            self.matched_warned.insert(key.clone());
            eprintln!("rune: {}", message());
        }
    }
}

#[cold] #[inline(never)]
pub(super) fn match_elements_reduced(by_id: &ArrivalMap<'_>, old: Vec<(Rc<str>, NodeId)>, env: &MatchEnv<'_>, scene: &mut Scene) {
    for (key, from) in old.into_iter().rev() {
        if let Some(i) = matched_arrival_index(by_id, &key, from, env.tree, scene) {
            let n = env.tree.node(i);
            if n.transition().is_some_and(|t| t.insertion == rune_motion::Effect::IDENTITY && t.springs.enter == rune_motion::Spring::NONE) {
                scene.enter_now(n.id);
            }
            let token = matched_flight_anim(n, env.tx).token;
            if token != 0 { scene.bind_reduced_match_completion(n.id, token); }
        }
    }
}

#[cold] #[inline(never)]
pub(super) fn rebind_placeholder_receivers(
    launches: &mut Launches, by_id: &ArrivalMap<'_>, old: &[(Rc<str>, NodeId)], env: &MatchEnv<'_>, scene: &Scene,
) {
    let pairs: Vec<(NodeId, usize)> = old
        .iter()
        .filter_map(|(key, from)| matched_arrival_index(by_id, key, *from, env.tree, scene).map(|i| (*from, i)))
        .collect();
    if !pairs.is_empty() {
        for source in launches.waiting_sources() {
            let receiver = placeholder_receiver(env.tree, &env.old, &pairs, source);
            launches.set_waiting_receiver(source, receiver);
        }
        launches.rebind_recent_receivers(env.tree, |receiver| {
            placeholder_receiver(env.tree, &env.old, &pairs, receiver)
        });
    }
}

fn ancestor_scene_offset_old(old: &types::OldTreeView<'_>, scene: &Scene, parent: Option<usize>) -> [f32; 2] {
    let mut off = [0.0f32; 2];
    let mut cur = parent;
    let mut limit = old.saved_slot_len();
    while let Some(pi) = cur {
        if limit == 0 { break; }
        limit -= 1;
        let Some(n) = old.old_node(pi) else { break };
        if let Some(o) = scene.get(n.id, prop::OFFSET) {
            off[0] += o.x;
            off[1] += o.y;
        }
        cur = n.parent();
    }
    off
}

#[cold] #[inline(never)]
pub(super) fn match_geometry_from_flight(env: &MatchEnv<'_>, scene: &mut Scene, built: &HashMap<NodeId, usize>, args: MidFlightArgs) {
    // Mid-flight toggle: `from` drew along its blended flight frame rather than its
    // parent's full zoom, so continue from that exact drawn rect and speed.
    let paint = env.paint;
    let Some(from_node) = env.old.old_node(args.from_i) else { return };
    let held = args.from_parent_inh.map_or((1.0, [0.0; 2], [0.0; 2]), |h| paint.inh_cold_of(&h).held);
    let dxy = args.from_parent_inh.map_or([0.0, args.row], |h| {
        let cover = paint.inh_cold_of(&h).cover;
        [h.dx - cover[0] + args.from_spatial_off[0], h.dy - cover[1] + args.from_spatial_off[1] + args.row]
    });
    let anc_off = ancestor_scene_offset_old(&env.old, scene, from_node.parent());
    let row_h = built.get(&args.from).and_then(|&k| paint.row_h.get(k)).copied().unwrap_or(-1.0);
    let from_p = scene.presented(args.from);
    let p_rect = from_p.map_or_else(|| env.old_geom.local_old(&env.old, args.from_i), |p| p.rect);
    let from_own_sc = from_p.map_or(1.0, |p| p.transform.scale.x)
        * if from_node.scale_track() { scene.get(args.from, P_SCALE).unwrap_or(from_node.static_scale) } else { from_node.static_scale }
        * tracks::interaction_scale(scene, from_node, env.old_geom.target_old(&env.old, args.from_i));
    let delta = tracks::flight_rest_delta(scene, from_node, p_rect, from_own_sc, row_h, held, dxy, anc_off, env.root_dy);
    let travel = scene.store().sample(args.from, prop::TRAVEL).unwrap_or(rune_motion::Vec2::new(1.0, 1.0));
    let radius_scale = 1.0 + (held.0 - 1.0) * (0.5 * (travel.x + travel.y)).clamp(0.0, 1.0);
    scene.match_geometry_from_flight(args.from, args.to, delta, radius_scale, args.anim);
}

#[cold] #[inline(never)]
pub(super) fn record_matched_handovers(
    motion: &mut tracks::MotionState, scene: &mut Scene, built: &HashMap<NodeId, usize>,
    paint: &paint_state::PaintState, paths: (&str, &str), scale: f32,
) {
    for h in scene.take_handovers() {
        let start = [h.start.x, h.start.y, h.start.w, h.start.h];
        let from_rect = built
            .get(&h.from)
            .and_then(|&k| paint.drawn.get(k).map(|&d| crate::runtime::elements::spatial_offset_xywh_from(paint, scale, k, d)))
            .unwrap_or(start);
        motion.record_handover(tracks::RecordedHandover {
            from_path: paths.0.to_owned(), to_path: paths.1.to_owned(), to_id: h.to, from_rect, start_rect: start,
        });
    }
}

#[cold] #[inline(never)]
pub(super) fn capture_launch_miss(
    launches: &mut Launches, tracing: bool, target: String, gate: Option<crate::Live<f32>>, reason: &'static str,
) {
    launches.push_trace(tracing, LaunchTraceEvent::miss(target, reason));
    if let Some(g) = gate { launches.release_gates(vec![g]); }
}

#[cold] #[inline(never)]
pub(super) fn find_launch_source(
    tree: &types::TreeState, geom: types::NodeGeom<'_>, paint: &paint_state::PaintState,
    i: usize, scale: f32, viewport: (f32, f32),
) -> Option<(NodeId, [f32; 2], Option<[f32; 4]>, [f32; 4])> {
    tree.walk_preorder(i).filter(|&j| !(tree.is_present(i) && tree.is_exiting(j))).find_map(|j| {
        let jn = tree.node(j);
        let (Some(spec), Some(laid)) = (&jn.text(), &jn.text_layout()) else { return None };
        let (r, raw_clip) = painted_source(tree, paint, j, scale)?;
        if r[2] <= 0.0 || r[3] <= 0.0 { return None; }
        let (_, origin) = text_extent(geom.inset(jn), spec, laid.view(), r, scale);
        let has_clip = raw_clip[0] > -1e4 || raw_clip[1] > -1e4 || raw_clip[2] < 1e4 || raw_clip[3] < 1e4;
        let from_clip = has_clip.then_some([
            raw_clip[0].max(0.0), raw_clip[1].max(0.0), raw_clip[2].min(viewport.0), raw_clip[3].min(viewport.1),
        ]).filter(|c| c[2] > c[0] && c[3] > c[1]);
        let mut sr = [r[0], r[1], r[0] + r[2], r[1] + r[3]];
        if let Some(fc) = from_clip { sr = [sr[0].max(fc[0]), sr[1].max(fc[1]), sr[2].min(fc[2]), sr[3].min(fc[3])]; }
        Some((jn.id, origin, from_clip, sr))
    })
}

#[cold] #[inline(never)]
pub(super) fn composite_launch_fill(tree: &types::TreeState, i: usize, clearance: f32) -> Option<Color> {
    if !clearance.is_finite() || clearance <= 0.0 { return None; }
    // Composite solid and tinted field surfaces in front-to-back order.
    let mut surface = Color::TRANSPARENT;
    for j in std::iter::successors(Some(i), |&j| tree.parent_of(j)) {
        let fill = tree.node(j).vis.fill;
        if fill.a <= 0.0 { continue; }
        let weight = (1.0 - surface.a) * fill.a;
        let alpha = surface.a + weight;
        surface = surface.mix(fill, weight / alpha).alpha(alpha);
        if alpha >= 1.0 { return Some(surface); }
    }
    None
}

/// The editor whose placeholder must wait for an input launch from `source`: `source` itself
/// while it stays mounted, else the one empty input holding the same relative keyed path under
/// the nearest paired element that carried it across (including direct `El::matched` on the
/// input). Scoped strictly to that paired subtree—and, after climbing past an inert childless
/// flight anchor, to that anchor's host container—so a shared leaf key or outer matched shell
/// never receives the guard.
fn placeholder_receiver(tree: &types::TreeState, old: &types::OldTreeView<'_>, pairs: &[(NodeId, usize)], source: NodeId) -> NodeId {
    if pairs.is_empty() || tree.slot_of_id(source).is_some() { return source; }
    let Some(si) = old.old_slot_by_id(source, tree.slot_of_id(source)) else { return source };
    if old.old_node(si).is_none_or(|n| n.input.is_none()) { return source; }
    let mut anchor_host: Option<usize> = None;
    let mut ancestor = Some(si);
    while let Some(p) = ancestor {
        let Some(old_n) = old.old_node(p) else { break };
        let Some(&(_, ni)) = pairs.iter().find(|&&(from, _)| from == old_n.id) else {
            ancestor = old_n.parent();
            continue;
        };
        if let Some(host) = anchor_host && !tree.contains_descendant(host, ni) && !tree.contains_descendant(ni, host) {
            return source;
        }
        let rel = keyed_path_in_old(old, p, si);
        let mut matched_input = None;
        let mut ambiguous = false;
        for j in tree.walk_present_from(ni) {
            if anchor_host.is_some_and(|host| !tree.contains_descendant(host, j)) { continue; }
            if tree.node(j).input.is_none() || keyed_path_in_tree(tree, ni, j) != rel { continue; }
            if matched_input.is_some() { ambiguous = true; break; }
            matched_input = Some(j);
        }
        if ambiguous { return source; }
        if let Some(j) = matched_input {
            let jn = tree.node(j);
            let Some(inp) = &jn.input else { return source };
            return if inp.edit.text.is_empty() && inp.edit.preedit().is_none() { jn.id } else { source };
        }
        // Only climb past an inert childless flight anchor (`{card}/editor` ->
        // `editor-flight-anchor`), locking any outer match to that anchor's host container;
        // never climb out of a real paired card (even when empty) into an outer matched shell.
        let has_children = tree.first_present_child(ni).is_some();
        if anchor_host.is_some() || !tree.node(ni).inert() || has_children { return source; }
        let Some(host) = tree.parent_of(ni) else { return source };
        anchor_host = Some(host);
        ancestor = old_n.parent();
    }
    source
}

/// The keys on the way from below `ancestor` down to `node`, root first: an input's relative
/// keyed path inside the card it lives in.
fn keyed_path_in_old<'a>(old: &types::OldTreeView<'a>, ancestor: usize, node: usize) -> Vec<Option<&'a str>> {
    let mut keys = Vec::new();
    let mut cur = node;
    for _ in 0..old.saved_slot_len().saturating_add(1) {
        if cur == ancestor {
            keys.reverse();
            return keys;
        }
        let Some(n) = old.old_node(cur) else { return Vec::new() };
        keys.push(n.key.as_deref());
        let Some(parent) = n.parent().filter(|&p| p != cur) else { return Vec::new() };
        cur = parent;
    }
    Vec::new()
}

fn keyed_path_in_tree(tree: &types::TreeState, ancestor: usize, node: usize) -> Vec<Option<&str>> {
    let mut keys = Vec::new();
    let mut cur = node;
    for _ in 0..tree.live_len().saturating_add(1) {
        if cur == ancestor {
            keys.reverse();
            return keys;
        }
        keys.push(tree.node(cur).key.as_deref());
        let Some(parent) = tree.parent_of(cur).filter(|&p| p != cur) else { return Vec::new() };
        cur = parent;
    }
    Vec::new()
}
