//! Text flights drawn as an overlay of glyph instances, from their source text to their landed text.
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;
use crate::runtime::element_path::{decode_key_segment, segment_matches_key};

const INLINE_FLIGHTS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlightTarget {
    /// No matching node seen in walk order yet.
    Missing,
    /// Only `PresencePhase::Exiting` matches seen; keeps the first matching slot for `find` parity.
    ExitingOnly(usize),
    /// At least one non-exiting match seen; stores the first matching slot in walk order.
    Live(usize),
}

impl FlightTarget {
    /// Records a matching node at `slot`. Returns `true` when transitioning into `Live`.
    #[inline]
    fn observe(&mut self, slot: usize, exiting: bool) -> bool {
        match (*self, exiting) {
            (Self::Live(_), _) | (Self::ExitingOnly(_), true) => false,
            (Self::Missing, true) => { *self = Self::ExitingOnly(slot); false }
            (Self::Missing, false) => { *self = Self::Live(slot); true }
            (Self::ExitingOnly(first), false) => { *self = Self::Live(first); true }
        }
    }
}

enum FlightTargets {
    Inline([FlightTarget; INLINE_FLIGHTS]),
    Indexed { flight_group: Vec<usize>, groups: Vec<FlightTarget> },
}

impl FlightTargets {
    #[inline]
    fn get(&self, idx: usize) -> FlightTarget {
        match self {
            Self::Inline(targets) => targets[idx],
            Self::Indexed { flight_group, groups } => groups[flight_group[idx]],
        }
    }
}

#[derive(Clone, Copy, Default)]
struct LeafInfo {
    plain_group: Option<usize>,
    max_scope_len: usize,
}

fn resolve_flight_targets(flights: &[TextFlight], tree: &types::TreeState, scene: &Scene) -> FlightTargets {
    resolve_flight_targets_in(flights, tree.walk_nodes(), |node| scene_access::is_exiting_phase(scene, node.id))
}

fn resolve_flight_targets_in<'a, I, F>(flights: &[TextFlight], nodes: I, is_exiting: F) -> FlightTargets
where
    I: Iterator<Item = (usize, &'a types::Node)>,
    F: FnMut(&types::Node) -> bool,
{
    match flights {
        [] => FlightTargets::Inline([FlightTarget::Missing; INLINE_FLIGHTS]),
        [flight] => resolve_flight_targets_single(flight, nodes, is_exiting),
        _ if flights.len() <= INLINE_FLIGHTS => resolve_flight_targets_inline(flights, nodes, is_exiting),
        _ => resolve_flight_targets_indexed(flights, nodes, is_exiting),
    }
}

fn resolve_flight_targets_single<'a, I, F>(flight: &TextFlight, nodes: I, mut is_exiting: F) -> FlightTargets
where
    I: Iterator<Item = (usize, &'a types::Node)>,
    F: FnMut(&types::Node) -> bool,
{
    let mut targets = [FlightTarget::Missing; INLINE_FLIGHTS];
    for (slot, node) in nodes {
        let Some(key) = node.key.as_deref() else { continue };
        if flight.lands(&node.path, Some(key)) && targets[0].observe(slot, is_exiting(node)) { break; }
    }
    FlightTargets::Inline(targets)
}

fn resolve_flight_targets_inline<'a, I, F>(flights: &[TextFlight], nodes: I, mut is_exiting: F) -> FlightTargets
where
    I: Iterator<Item = (usize, &'a types::Node)>,
    F: FnMut(&types::Node) -> bool,
{
    let mut targets = [FlightTarget::Missing; INLINE_FLIGHTS];
    // `flights.len() <= INLINE_FLIGHTS == 16 < u32::BITS`, so the shift never overflows.
    let mut active = (1u32 << flights.len()) - 1;
    for (slot, node) in nodes {
        let Some(key) = node.key.as_deref() else { continue };
        let path = node.path.as_str();
        let mut node_exiting: Option<bool> = None;
        let mut pending = active;
        while pending != 0 {
            let fi = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            if !flights[fi].lands(path, Some(key)) { continue; }
            let exiting = *node_exiting.get_or_insert_with(|| is_exiting(node));
            if targets[fi].observe(slot, exiting) { active &= !(1u32 << fi); }
        }
        if active == 0 { break; }
    }
    FlightTargets::Inline(targets)
}

fn resolve_flight_targets_indexed<'a, I, F>(flights: &[TextFlight], nodes: I, mut is_exiting: F) -> FlightTargets
where
    I: Iterator<Item = (usize, &'a types::Node)>,
    F: FnMut(&types::Node) -> bool,
{
    // Use SipHash (`std::collections::HashMap`) so caller-supplied keys cannot trigger HashDoS.
    let mut by_leaf: std::collections::HashMap<&str, LeafInfo> = std::collections::HashMap::with_capacity(flights.len());
    let mut by_scoped: std::collections::HashMap<&[u8], usize> = std::collections::HashMap::new();
    let mut groups: Vec<FlightTarget> = Vec::with_capacity(flights.len());
    let mut flight_group: Vec<usize> = Vec::with_capacity(flights.len());
    let mut max_scoped_sel_len = 0usize;

    for flight in flights {
        let sel = flight.target_key.as_str();
        let group = {
            let entry = by_leaf.entry(sel).or_default();
            if let Some(existing) = entry.plain_group {
                flight_group.push(existing);
                continue;
            }
            let next = groups.len();
            entry.plain_group = Some(next);
            groups.push(FlightTarget::Missing);
            flight_group.push(next);
            next
        };
        let mut has_scoped = false;
        for (at, _) in sel.match_indices('/') {
            if at == 0 { continue; } // `keyed_suffix_matches` rejects an empty scope prefix.
            has_scoped = true;
            let info = by_leaf.entry(&sel[at + 1..]).or_default();
            info.max_scope_len = info.max_scope_len.max(at);
        }
        if has_scoped {
            by_scoped.insert(sel.as_bytes(), group);
            max_scoped_sel_len = max_scoped_sel_len.max(sel.len());
        }
    }

    let mut remaining = groups.len();
    let mut scope_buf = if max_scoped_sel_len > 0 { vec![0u8; max_scoped_sel_len] } else { Vec::new() };
    for (slot, node) in nodes {
        let Some(key) = node.key.as_deref() else { continue };
        let Some(leaf) = by_leaf.get(key).copied() else { continue };
        let mut node_exiting: Option<bool> = None;
        if let Some(group) = leaf.plain_group && !matches!(groups[group], FlightTarget::Live(_)) {
            let exiting = *node_exiting.get_or_insert_with(|| is_exiting(node));
            if groups[group].observe(slot, exiting) {
                remaining -= 1;
                if remaining == 0 { break; }
            }
        }
        if leaf.max_scope_len > 0 {
            observe_scoped(
                node, key, slot, leaf.max_scope_len, &by_scoped, &mut scope_buf,
                &mut groups, &mut remaining, &mut node_exiting, &mut is_exiting,
            );
            if remaining == 0 { break; }
        }
    }
    FlightTargets::Indexed { flight_group, groups }
}

#[allow(clippy::too_many_arguments)]
fn observe_scoped<F: FnMut(&types::Node) -> bool>(
    node: &types::Node,
    key: &str,
    slot: usize,
    max_scope_len: usize,
    by_scoped: &std::collections::HashMap<&[u8], usize>,
    scope_buf: &mut [u8],
    groups: &mut [FlightTarget],
    remaining: &mut usize,
    node_exiting: &mut Option<bool>,
    is_exiting: &mut F,
) {
    let Some((above, own)) = node.path.as_str().rsplit_once('/') else { return };
    if !segment_matches_key(own, key) { return; }
    let key_bytes = key.as_bytes();
    let Some(tail_len) = key_bytes.len().checked_add(1) else { return };
    if tail_len > scope_buf.len() { return; }
    let mut cursor = scope_buf.len() - tail_len;
    scope_buf[cursor] = b'/';
    scope_buf[cursor + 1..].copy_from_slice(key_bytes);

    let max_len = max_scope_len.min(cursor);
    let mut scope_len = 0usize;
    let mut has_seg = false;
    for seg in above.rsplit('/') {
        let Some(decoded) = decode_key_segment(seg) else { continue };
        let bytes = decoded.as_bytes();
        let needed = bytes.len().saturating_add(usize::from(has_seg));
        if needed > max_len - scope_len { break; }
        if has_seg { cursor -= 1; scope_buf[cursor] = b'/'; }
        cursor -= bytes.len();
        scope_buf[cursor..cursor + bytes.len()].copy_from_slice(bytes);
        scope_len += needed;
        has_seg = true;
        if scope_len == 0 { continue; }
        if let Some(&group) = by_scoped.get(&scope_buf[cursor..]) && !matches!(groups[group], FlightTarget::Live(_)) {
            let exiting = *node_exiting.get_or_insert_with(|| is_exiting(node));
            if groups[group].observe(slot, exiting) {
                *remaining -= 1;
                if *remaining == 0 { break; }
            }
        }
    }
}

impl PaintStateTextFlightsExt for state::PaintState {
    /// All destination rectangles below come from this frame's completed growth/scroll build.
    /// The overlay only writes draw instances, never layout or app state.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn draw_text_flights(
        &mut self,
        flights: &mut Vec<TextFlight>,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        scene: &Scene,
        text: &mut TextSystem,
        images: &mut crate::pixels::ImageAtlas,
        instances: &mut Vec<Instance>,
        s: f32,
        now: f64,
        reduced: bool,
        viewport: (f32, f32),
    ) -> bool {
        if flights.is_empty() {
            return false;
        }
        self.draw_text_flights_cold(flights, tree, geom, scene, text, images, instances, s, now, reduced, viewport)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn draw_text_flights_cold(
        &mut self,
        flights: &mut Vec<TextFlight>,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        scene: &Scene,
        text: &mut TextSystem,
        images: &mut crate::pixels::ImageAtlas,
        instances: &mut Vec<Instance>,
        s: f32,
        now: f64,
        reduced: bool,
        viewport: (f32, f32),
    ) -> bool {
        let srgb = self.srgb_blend;
        let viewport = [0.0, 0.0, viewport.0, viewport.1];
        let outlines_gen = text.atlas.outlines.generation();
        flights.retain(|f| f.outline_generation == outlines_gen);
        if flights.is_empty() || tree.live_len() == 0 {
            flights.clear();
            return false;
        }
        let targets = resolve_flight_targets(flights, tree, scene);
        let mut flight_idx = 0usize;
        flights.retain_mut(|f| {
            let resolved = targets.get(flight_idx);
            flight_idx += 1;
            let FlightTarget::Live(i) = resolved else { return false };
            let n = tree.node(i);
            let (Some(spec), Some(layout)) = (&n.text(), n.text_layout().and_then(TextLayout::single)) else { return false };
            // Both ends are measured by their laid-out text, so a destination box wider than its
            // text (a body stretched across a column) doesn't scale the flight.
            let (target, origin) = text_extent(geom.inset(n), spec, TextFlow::Single(layout), self.drawn[i], s);
            let keep = !f.measure(target, now, reduced);
            // Land sub-quantum size residuals before snapping both edges. Otherwise a settled
            // height can alternate by one quantum while its still-moving top crosses the grid.
            let quantum = 1.0 / (64.0 * s);
            if (f.presented.w - target.w).abs() < quantum { f.presented.w = target.w; }
            if (f.presented.h - target.h).abs() < quantum { f.presented.h = target.h; }
            let edges = f.presented.edges().map(|v| grid(v, s));
            f.presented = MRect::new(edges[0], edges[1], edges[2] - edges[0], edges[3] - edges[1]);
            let p = f.progress(now, reduced);
            let (source_alpha, target_alpha) = f.alphas(target, now, reduced);
            let actual_clip = screen_clip_of(n.parent(), &self.inh_scratch, &self.inh_mods, &self.inh_clips, &self.inh_cold, &self.turn_scratch).map(|v| v / s);
            let actual_clip = [actual_clip[0].max(0.0), actual_clip[1].max(0.0), actual_clip[2].min(viewport[2]), actual_clip[3].min(viewport[3])];
            let current = f.presented;
            let zoom = current.w / f.source.w;
            let start_clip = [current.x + (f.source_clip[0] - f.source.x) * zoom,
                current.y + (f.source_clip[1] - f.source.y) * zoom,
                current.x + (f.source_clip[2] - f.source.x) * zoom,
                current.y + (f.source_clip[3] - f.source.y) * zoom];
            // A travelling overlay is above the composer and the growing bubble's mask. Using
            // that destination mask here can hide the text before it has reached the bubble.
            // The normal ancestor clip takes over only once the flight has landed.
            let end_clip = viewport;
            let clip = std::array::from_fn(|j| start_clip[j] + (end_clip[j] - start_clip[j]) * p);
            f.clip = if reduced { actual_clip } else { clip };
            f.source_alpha = source_alpha;
            f.target_alpha = target_alpha;
            let final_fade = n.parent().and_then(|p| self.inh_scratch.get(p)).map_or([0.0; 4], |h| self.inh_cold_of(h).fade.map(|v| v / s));
            let fade = [0.0; 4];
            if self.is_snapshot() {
                if source_alpha > 0.0 || target_alpha > 0.0 {
                    self.snapshot_warn("text_flight", n.key.as_deref());
                }
                return keep;
            }
            if source_alpha > 0.0 {
                let source_rect = if reduced { f.source } else { current };
                let source_clip = if reduced { f.source_clip } else { clip };
                for q in &f.glyphs {
                    instances.push(transformed(*q, f.source, source_rect, f.scale, source_alpha, source_clip, fade));
                }
            }
            self.glyph_scratch.clear();
            text.set_glyph_inks(spec.color, &[]);
            text.set_emit(text.moving_emit());
            if let Some(tab) = n.cold.get().and_then(|c| c.tabular_layout.as_deref()) {
                text.glyphs_for_tabular(tab, [origin[0] * s, origin[1] * s], 1.0, false, f32::NEG_INFINITY..f32::INFINITY, &mut self.glyph_scratch);
            } else {
                text.glyphs_for_layout(layout, s, [origin[0] * s, origin[1] * s], false, &mut self.glyph_scratch);
            }
            text.set_emit(crate::text::outline::Emit::Atlas);
            for q in &self.glyph_scratch {
                let Some(q) = glyph_or_image(q, text, images, premul(spec.color, 1.0, srgb), NO_CLIP, [0.0; 4]) else { continue };
                instances.push(transformed(q, target, current, s, target_alpha,
                    if reduced { actual_clip } else { clip }, if reduced { final_fade } else { fade }));
            }
            keep
        });
        !flights.is_empty()
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateTextFlightsExt {
    fn draw_text_flights(&mut self, flights: &mut Vec<TextFlight>, tree: &types::TreeState, geom: types::NodeGeom<'_>, scene: &Scene, text: &mut TextSystem, images: &mut crate::pixels::ImageAtlas, instances: &mut Vec<Instance>, s: f32, now: f64, reduced: bool, viewport: (f32, f32)) -> bool;
    fn draw_text_flights_cold(&mut self, flights: &mut Vec<TextFlight>, tree: &types::TreeState, geom: types::NodeGeom<'_>, scene: &Scene, text: &mut TextSystem, images: &mut crate::pixels::ImageAtlas, instances: &mut Vec<Instance>, s: f32, now: f64, reduced: bool, viewport: (f32, f32)) -> bool;
}

#[cfg(test)]
#[path = "text_flights_fast_tests.rs"]
mod text_flights_fast_tests;
