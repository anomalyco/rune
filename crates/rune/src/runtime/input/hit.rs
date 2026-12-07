//! Hit-test geometry, turned-layer coordinate mapping, target resolution and per-frame hit
//! registration.
use super::*;

/// Per-frame hit-test lists built during paint in paint order and queried by pointer, wheel and
/// overlay hit testing. Kept together under `#[repr(C)]` because the per-node paint walk and
/// `keep_swap` read and swap all five lists together.
#[repr(C)]
pub(in crate::runtime) struct HitState {
    pub(in crate::runtime) hits: Vec<(NodeId, [f32; 4])>,
    /// What a wheel chains up from, in paint order: what takes input, every scroll view and every
    /// painted surface (`Runtime::chain_start`).
    pub(in crate::runtime) wheel_hits: Vec<(NodeId, [f32; 4])>,
    pub(in crate::runtime) overlay_hits: Vec<[f32; 4]>,
    /// This frame's help elements: (node, visible rect in points, `hits.len()` before it, the
    /// link of its text when the help is that link's).
    pub(in crate::runtime) help_hits: Vec<(NodeId, [f32; 4], usize, Option<usize>)>,
    /// The first help element this frame that `El::help_open` holds open, noted as its hit is
    /// pushed, so the tooltip finds it without walking `help_hits`.
    pub(in crate::runtime) help_held: Option<NodeId>,
    /// This frame's drop targets: (node, visible rect in points, `hits.len()` before it). Kept
    /// apart from `hits`, so a drop zone doesn't cover the context menus and help under it.
    pub(in crate::runtime) drop_hits: Vec<(NodeId, [f32; 4], usize)>,
    /// Lazily populated list of cursor candidates outside `hits` (disabled controls and
    /// enabled handler-less elements with an explicit `El::cursor`), stored as
    /// `(paint_rank, node_index, is_disabled_control)` in ascending paint order so
    /// `cursor_target` never scans the whole tree on every `CursorMoved`.
    disabled_cursor_cache: std::cell::RefCell<DisabledCursorCache>,
}

#[derive(Default)]
struct DisabledCursorCache {
    stamp: Option<(u64, u64, bool, usize)>,
    entries: Vec<(u32, u32, bool)>,
    #[cfg(test)]
    rebuilds: usize,
}

impl HitState {
    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    pub(in crate::runtime) fn new() -> Self {
        Self {
            hits: Vec::new(),
            wheel_hits: Vec::new(),
            help_hits: Vec::new(),
            help_held: None,
            drop_hits: Vec::new(),
            overlay_hits: Vec::new(),
            disabled_cursor_cache: std::cell::RefCell::new(DisabledCursorCache::default()),
        }
    }

    pub(in crate::runtime) fn clear_disabled_cursor_cache(&mut self) {
        let cache = self.disabled_cursor_cache.get_mut();
        cache.stamp = None;
        crate::runtime::rest::shrink_clear(&mut cache.entries, 32);
    }

    #[inline]
    pub(in crate::runtime) fn overlay_hits(&self) -> &[[f32; 4]] { &self.overlay_hits }

    #[inline]
    pub(in crate::runtime) fn hits(&self) -> &[(NodeId, [f32; 4])] { &self.hits }

    #[inline]
    pub(in crate::runtime) fn drop_hits(&self) -> &[(NodeId, [f32; 4], usize)] { &self.drop_hits }

    #[inline]
    pub(in crate::runtime) fn hits_len(&self) -> usize { self.hits.len() }

    #[inline]
    pub(in crate::runtime) fn hits_since(&self, seq: usize) -> &[(NodeId, [f32; 4])] {
        &self.hits[seq.min(self.hits.len())..]
    }

    #[inline]
    pub(in crate::runtime) fn help_hits(&self) -> &[(NodeId, [f32; 4], usize, Option<usize>)] { &self.help_hits }

    #[inline]
    pub(in crate::runtime) fn has_help_hits(&self) -> bool { !self.help_hits.is_empty() }

    #[inline]
    pub(in crate::runtime) fn clear_help_hits(&mut self) { self.help_hits.clear(); self.help_held = None; }

    #[inline]
    pub(in crate::runtime) fn clear_drop_hits(&mut self) { self.drop_hits.clear(); }

    #[inline]
    pub(in crate::runtime) fn push_hit(&mut self, id: NodeId, rect: [f32; 4]) {
        self.hits.push((id, rect));
    }

    #[inline]
    pub(in crate::runtime) fn push_wheel_hit(&mut self, id: NodeId, rect: [f32; 4]) {
        if rect[2] > rect[0] && rect[3] > rect[1] {
            self.wheel_hits.push((id, rect));
        }
    }

    #[inline]
    pub(in crate::runtime) fn push_overlay_hit(&mut self, rect: [f32; 4]) {
        self.overlay_hits.push(rect);
    }

    /// During `build`: node `id` (or its `link`) has help and draws visible over `rect`
    /// (points, x0 y0 x1 y1), after the first `seq` hits.
    #[inline]
    pub(in crate::runtime) fn push_help_hit(&mut self, id: NodeId, rect: [f32; 4], seq: usize, link: Option<usize>) {
        if rect[2] > rect[0] && rect[3] > rect[1] {
            self.help_hits.push((id, rect, seq, link));
        }
    }

    /// During `build`: drop target `id` draws visible over `rect`, after the first `seq` hits.
    #[inline]
    pub(in crate::runtime) fn push_drop_hit(&mut self, id: NodeId, rect: [f32; 4], seq: usize) {
        if rect[2] > rect[0] && rect[3] > rect[1] {
            self.drop_hits.push((id, rect, seq));
        }
    }

    /// Topmost hit whose rect passes `contains`.
    #[inline]
    pub(in crate::runtime) fn top_hit(&self, mut contains: impl FnMut(NodeId, [f32; 4]) -> bool) -> Option<NodeId> {
        self.hits.iter().rev().find(|&&(id, r)| contains(id, r)).map(|&(id, _)| id)
    }

    /// Index and node of the topmost hit whose rect passes `contains`.
    #[inline]
    pub(in crate::runtime) fn top_hit_index(&self, mut contains: impl FnMut(NodeId, [f32; 4]) -> bool) -> Option<(usize, NodeId)> {
        self.hits.iter().enumerate().rev().find(|&(_, &(id, r))| contains(id, r)).map(|(k, &(id, _))| (k, id))
    }

    /// Walks hits top-to-bottom and returns the first match from `f`.
    #[inline]
    pub(in crate::runtime) fn find_hit<T>(&self, mut f: impl FnMut(NodeId, [f32; 4]) -> Option<T>) -> Option<T> {
        self.hits.iter().rev().find_map(|&(id, r)| f(id, r))
    }

    /// Walks drop targets top-to-bottom and returns the first match from `f`.
    #[inline]
    pub(in crate::runtime) fn find_drop_hit<T>(&self, mut f: impl FnMut(NodeId, [f32; 4]) -> Option<T>) -> Option<T> {
        self.drop_hits.iter().rev().find_map(|&(id, r, _)| f(id, r))
    }

    /// Walks wheel hits top-to-bottom and returns the first match from `f`.
    #[inline]
    pub(in crate::runtime) fn find_wheel_hit<T>(&self, mut f: impl FnMut(NodeId, [f32; 4]) -> Option<T>) -> Option<T> {
        self.wheel_hits.iter().rev().find_map(|&(id, r)| f(id, r))
    }

    /// Topmost help entry whose rect passes `contains`.
    #[inline]
    pub(in crate::runtime) fn top_help(&self, mut contains: impl FnMut(NodeId, [f32; 4], Option<usize>) -> bool) -> Option<(NodeId, usize, Option<usize>)> {
        self.help_hits.iter().rev().find(|&&(id, r, _, link)| contains(id, r, link)).map(|&(id, _, seq, link)| (id, seq, link))
    }

    /// Topmost resolved hit or drop zone at the point: whichever painted later wins.
    #[inline]
    pub(in crate::runtime) fn top_drop_or_hit(
        &self,
        mut contains: impl FnMut(NodeId, [f32; 4]) -> bool,
        mut resolve: impl FnMut(NodeId) -> Option<usize>,
    ) -> Option<usize> {
        let hit = self.hits.iter().enumerate().rev()
            .find_map(|(k, &(id, r))| contains(id, r).then(|| resolve(id)).flatten().map(|i| (k, i)));
        let zone = self.drop_hits.iter().rev()
            .find_map(|&(id, r, seq)| contains(id, r).then(|| resolve(id)).flatten().map(|i| (seq, i)));
        match (hit, zone) {
            (Some((k, h)), Some((seq, z))) => Some(if k >= seq { h } else { z }),
            (h, z) => h.or(z).map(|(_, i)| i),
        }
    }

    /// Every resolved hit and/or drop target at the point, topmost first in paint order, with each
    /// node listed once even when it has multiple hit rects or appears in both lists.
    pub(in crate::runtime) fn collect_hits(
        &self,
        interactive: bool,
        drop_targets: bool,
        mut contains: impl FnMut(NodeId, [f32; 4]) -> bool,
        mut resolve: impl FnMut(NodeId) -> Option<usize>,
        out: &mut Vec<usize>,
    ) {
        let mut seen = HashSet::default();
        let mut push = |id: NodeId, r: [f32; 4]| {
            if contains(id, r)
                && let Some(i) = resolve(id)
                && seen.insert(i)
            {
                out.push(i);
            }
        };
        match (interactive, drop_targets) {
            (true, false) => {
                for &(id, r) in self.hits.iter().rev() {
                    push(id, r);
                }
            }
            (false, true) => {
                for &(id, r, _) in self.drop_hits.iter().rev() {
                    push(id, r);
                }
            }
            (true, true) => {
                let mut hi = self.hits.len();
                let mut di = self.drop_hits.len();
                while hi > 0 || di > 0 {
                    if hi > 0 && (di == 0 || hi > self.drop_hits[di - 1].2) {
                        hi -= 1;
                        let (id, r) = self.hits[hi];
                        push(id, r);
                    } else {
                        di -= 1;
                        let (id, r, _) = self.drop_hits[di];
                        push(id, r);
                    }
                }
            }
            (false, false) => {}
        }
    }

    /// Whether `id` has any hit rects this frame, and if so whether any passes `contains`.
    #[inline]
    pub(in crate::runtime) fn has_node_hit(&self, id: NodeId, mut contains: impl FnMut(NodeId, [f32; 4]) -> bool) -> Option<bool> {
        let mut hits = self.hits.iter().filter(|(hit, _)| *hit == id).peekable();
        hits.peek()?;
        Some(hits.any(|&(id, r)| contains(id, r)))
    }
}

impl RuntimeCore {
    /// Node `i`'s edges as drawn this frame (points, x0 y0 x1 y1), or its layout box before
    /// it draws.
    pub(in crate::runtime) fn drawn_edges(&self, i: usize) -> [f32; 4] {
        self.paint.drawn.get(i).map_or_else(|| self.target_box_in_window(i), |d| [d[0], d[1], d[0] + d[2], d[1] + d[3]])
    }

    /// Window point (x, y) as node `i`'s handlers see it.
    pub(crate) fn pointer_event(&self, i: usize, x: f32, y: f32) -> PointerEvent {
        let r = self.tree.nodes[i].target;
        let [lx, ly] = self.to_local(i, x, y);
        PointerEvent {
            x: lx,
            y: ly,
            w: (r[2] - r[0]).max(0.0),
            h: (r[3] - r[1]).max(0.0),
            window_x: x,
            window_y: y,
            pressing: self.pointer.any_button_down(),
            touch: self.pointer.is_touch_input(),
        }
    }

    /// Window point (x, y) in node `i`'s own layout points: from its top-left as drawn, divided
    /// by the scale it draws at, so it follows scrolling, `live_offset`, `live_scale`,
    /// `El::scale` and `El::rotate`. From its layout box before it draws.
    pub(crate) fn to_local(&self, i: usize, x: f32, y: f32) -> [f32; 2] {
        let Some(d) = self.paint.drawn.get(i) else {
            let t = self.target_box_in_window(i);
            return [x - t[0], y - t[1]];
        };
        let k = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
        if self.paint.turn_scratch.is_empty() {
            return [(x - d[0]) / k, (y - d[1]) / k];
        }
        let (b, ux, uy) = self.unturned_box_and_point(i, x, y);
        [(ux - b[0]) / k, (uy - b[1]) / k]
    }

    /// The turn node `i` draws inside (`Inh::turn` is 1-based, 0 for none).
    pub(in crate::runtime) fn turn_of(&self, i: usize) -> Option<Turn> {
        self.paint.inh_scratch.get(i).and_then(|h| h.turn.checked_sub(1)).and_then(|k| self.paint.turn_scratch.get(k as usize)).copied()
    }

    /// Node `i`'s unturned border box (points, x0 y0 x1 y1) and window point (x, y) unturned into
    /// that layer's points.
    pub(in crate::runtime) fn unturned_box_and_point(&self, i: usize, x: f32, y: f32) -> ([f32; 4], f32, f32) {
        if let Some(t) = self.turn_of(i)
            && let Some(&(b, _)) = self.paint.unturned_drawn.get(i)
        {
            let s = self.env.scale;
            let [ux, uy] = t.unturn([x * s, y * s]).map(|v| v / s);
            return (b, ux, uy);
        }
        (self.drawn_box(i), x, y)
    }

    #[inline]
    fn slant_contains_node(&self, i: usize, x: f32, y: f32) -> bool {
        let Some(cold) = self.tree.nodes[i].vis.cold.get() else { return true };
        cold.slant == 0.0 || slant_contains(self.drawn_edges(i), cold.slant, x, y)
    }

    #[inline]
    pub(in crate::runtime) fn hit_contains(&self, id: NodeId, r: [f32; 4], x: f32, y: f32) -> bool {
        if self.paint.turn_scratch.is_empty() {
            return contains(r, x, y)
                && self.tree.node_index.get(&id).is_none_or(|&i| self.slant_contains_node(i, x, y));
        }
        self.hit_contains_turned(id, r, x, y)
    }

    #[cold]
    #[inline(never)]
    fn hit_contains_turned(&self, id: NodeId, r: [f32; 4], x: f32, y: f32) -> bool {
        let Some(&i) = self.tree.node_index.get(&id) else { return contains(r, x, y) };
        let Some(t) = self.turn_of(i) else {
            return contains(r, x, y) && self.slant_contains_node(i, x, y);
        };
        let s = self.env.scale;
        if !contains(t.outer_clip.map(|v| v / s), x, y) {
            return false;
        }
        let [ux, uy] = t.unturn([x * s, y * s]).map(|v| v / s);
        if !contains(r, ux, uy) {
            return false;
        }
        let slant = self.tree.nodes[i].vis.slant;
        if slant == 0.0 { return true; }
        let b = self.paint.unturned_drawn.get(i).map_or_else(|| self.drawn_edges(i), |&(b, _)| b);
        slant_contains(b, slant, ux, uy)
    }

    pub(in crate::runtime) fn hit_screen_rect(&self, id: NodeId, r: [f32; 4]) -> [f32; 4] {
        if self.paint.turn_scratch.is_empty() {
            return r;
        }
        let Some(&i) = self.tree.node_index.get(&id) else { return r };
        let Some(t) = self.turn_of(i) else {
            return r;
        };
        let s = self.env.scale;
        let b = t.bbox(r.map(|v| v * s)).map(|v| v / s);
        let c = t.outer_clip.map(|v| v / s);
        intersect(b, c)
    }

    pub(in crate::runtime) fn node_contains(&self, i: usize, x: f32, y: f32) -> bool {
        if !self.paint.turn_scratch.is_empty()
            && let Some(turn_k) = self.paint.inh_scratch.get(i).map(|h| h.turn).filter(|&k| k != 0)
            && let Some(&t) = self.paint.turn_scratch.get(turn_k as usize - 1)
            && let Some(&(b, _)) = self.paint.unturned_drawn.get(i)
        {
            let s = self.env.scale;
            if !contains(t.outer_clip.map(|v| v / s), x, y) {
                return false;
            }
            let lc = self.tree.nodes[i].parent
                .filter(|&p| self.paint.inh_scratch.get(p).is_some_and(|h| h.turn == turn_k))
                .and_then(|p| self.paint.unturned_drawn.get(p))
                .map_or(NO_CLIP, |u| u.1)
                .map(|v| v / s);
            let shown = intersect(b, lc);
            let [ux, uy] = t.unturn([x * s, y * s]).map(|v| v / s);
            return contains(shown, ux, uy) && slant_contains(b, self.tree.nodes[i].vis.slant, ux, uy);
        }
        let k = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
        let s = self.env.scale;
        let r = crate::runtime::paint::content::clip::expand_text_line_layout_x(&self.tree.nodes[i], self.drawn_edges(i).map(|v| v * s), k, s).map(|v| v / s);
        let c = self.tree.nodes[i].parent.and_then(|p| self.paint.inh_scratch.get(p)).map_or(NO_CLIP, |h| h.clip).map(|v| v / s);
        let shown = intersect(r, c);
        contains(shown, x, y) && slant_contains(r, self.tree.nodes[i].vis.slant, x, y)
    }

    pub(in crate::runtime) fn screen_clip_of_parent(&self, parent: Option<usize>) -> [f32; 4] {
        screen_clip_of(parent, &self.paint.inh_scratch, &self.paint.turn_scratch)
    }

    /// Unmounted in this commit (an instant removal), though still listed until the next.
    pub(in crate::runtime) fn subtree_unmounted(&self, mut i: usize) -> bool {
        loop {
            if !self.scene.contains(self.tree.nodes[i].id) { return true; }
            let Some(parent) = self.tree.nodes[i].parent else { return false };
            i = parent;
        }
    }

    #[inline]
    pub(crate) fn is_exiting(&self, id: NodeId) -> bool {
        !self.scene.exiting().is_empty() && matches!(self.scene.phase(id), Some(PresencePhase::Exiting { .. }))
    }

    /// The single reachable editor in a textbox. Only resolve descendants on presses;
    /// hover hit testing and cursor updates use the container's role directly.
    pub(in crate::runtime) fn textbox_input(&self, i: usize) -> Option<usize> {
        if self.tree.nodes[i].input.is_some() { return self.can_focus(i).then_some(i); }
        if self.tree.nodes[i].role != "textbox" { return None; }
        let mut inputs = (0..self.tree.nodes.len()).filter(|&j| {
            self.tree.nodes[j].input.is_some()
                && self.can_focus(j)
                && std::iter::successors(self.tree.nodes[j].parent, |&p| self.tree.nodes[p].parent).any(|p| p == i)
        });
        let first = inputs.next()?;
        inputs.next().is_none().then_some(first)
    }

    /// The topmost live, allowed element in `hits` under (x, y), in paint order, excluding points
    /// occluded by an active modal's isolation backdrop.
    #[inline]
    pub(in crate::runtime) fn top_hit(&self, x: f32, y: f32) -> Option<usize> {
        if self.modal_blocking_point(x, y).is_some() { return None; }
        self.top_hit_where(x, y, |_| true)
    }

    /// Whether a `Ctrl` + primary press at view point `(x, y)` stays a primary press on macOS
    /// ([`crate::El::control_click_presses`]): true when the topmost live, allowed hit target at
    /// `(x, y)` or an ancestor up to an enclosing modal opted in.
    pub(crate) fn control_click_presses_at(&self, x: f32, y: f32) -> bool {
        let (x, y) = self.locked_point(x, y);
        let Some(mut index) = self.top_hit(x, y) else { return false };
        loop {
            let n = &self.tree.nodes[index];
            if self.subtree_exiting(index) || !self.allowed(index) { return false; }
            if n.handlers.control_click_presses { return true; }
            if n.handlers.modal.is_some() { return false; }
            let Some(p) = n.parent else { return false };
            index = p;
        }
    }

    /// [`Self::top_hit`] for hover: a layer that hover passes through (`El::hover_passes_below`)
    /// doesn't count, so what lies under it hovers as with no layer there.
    #[inline]
    pub(in crate::runtime) fn top_hover_hit(&self, x: f32, y: f32) -> Option<usize> {
        if self.modal_blocking_point(x, y).is_some() { return None; }
        self.top_hit_where(x, y, |i| !self.tree.nodes[i].focus.hover_below)
    }

    /// [`Self::top_hit`] taking only elements `accept` allows (without checking modal backdrop
    /// occlusion; used internally by modal point queries).
    #[inline]
    fn top_hit_where(&self, x: f32, y: f32, accept: impl Fn(usize) -> bool) -> Option<usize> {
        self.hit.find_hit(|id, r| {
            if !self.hit_contains(id, r, x, y) { return None; }
            let i = *self.tree.node_index.get(&id)?;
            (!self.subtree_exiting(i) && self.allowed(i) && accept(i)).then_some(i)
        })
    }

    /// Whether `(x, y)` lies inside modal layer `layer`'s own live surface (either a live hit
    /// target in `layer.own`, or the geometry of a live, authored-opaque member covering frame 0
    /// of a default opacity entrance fade).
    fn point_in_modal_layer(&self, layer: &crate::runtime::focus::ActiveModal, x: f32, y: f32) -> bool {
        let in_own = |j: usize| layer.own.get(j).copied().unwrap_or(false) && self.allowed(j);
        if self.top_hit_where(x, y, in_own).is_some() {
            return true;
        }
        (0..self.tree.nodes.len()).any(|j| {
            in_own(j)
                && !self.subtree_exiting(j)
                && (j == layer.index || self.tree.nodes[j].above.is_some()
                    || self.tree.nodes[j].handlers.get().is_some_and(crate::el::Handlers::takes_hit)
                    || self.tree.nodes[j].focus.get().is_some_and(|f| f.enabled))
                && self.authored_opaque(j)
                && self.node_contains(j, x, y)
        })
    }

    /// Whether `(x, y)` falls inside `layer`'s isolated host container (or an overflowing child or
    /// popover belonging to that host outside the modal).
    fn point_in_host(&self, layer: &crate::runtime::focus::ActiveModal, x: f32, y: f32) -> bool {
        let Some(host_nodes) = &layer.host_nodes else { return true; };
        let Some(h) = layer.host else { return true; };
        if self.authored_opaque(h) && self.node_contains(h, x, y) {
            return true;
        }
        (0..self.tree.nodes.len()).any(|j| {
            host_nodes.get(j).copied().unwrap_or(false)
                && !self.subtree_exiting(j) && !self.tree.nodes[j].above.as_ref().is_some_and(|a| a.backdrop)
                && self.authored_opaque(j)
                && self.node_contains(j, x, y)
        })
    }

    /// The innermost active modal whose isolation blocks `(x, y)`, if any: outside a whole-window
    /// modal, or inside a host-scoped modal's host container outside that modal's own surface.
    pub(in crate::runtime) fn modal_blocking_point(&self, x: f32, y: f32) -> Option<usize> {
        let scope = self.kbd.modal_scope.as_ref()?;
        let top_allowed = self.top_hit_where(x, y, |_| true);
        for layer in scope.layers.iter().rev() {
            if self.point_in_modal_layer(layer, x, y) {
                return None;
            }
            let Some(host) = layer.host else {
                return Some(layer.index);
            };
            // A live element painted above `host` (neither inside `host` nor an ancestor behind
            // `host`, e.g. a global overlay overlapping the pane) is not blocked by `host`'s modal.
            if let Some(t) = top_allowed
                && !layer.host_nodes.as_ref().is_some_and(|hn| hn.get(t).copied().unwrap_or(false))
                && !self.node_holds(t, host)
            {
                continue;
            }
            if self.point_in_host(layer, x, y) {
                return Some(layer.index);
            }
        }
        None
    }

    /// Innermost active modal layer whose own surface contains `(x, y)`, if any.
    pub(in crate::runtime) fn modal_at_point(&self, x: f32, y: f32) -> Option<usize> {
        let scope = self.kbd.modal_scope.as_ref()?;
        scope.layers.iter().rev().find(|l| self.point_in_modal_layer(l, x, y)).map(|l| l.index)
    }

    /// Whether `(x, y)` lies inside any active modal's own live surface.
    pub(in crate::runtime) fn point_in_any_modal(&self, x: f32, y: f32) -> bool {
        self.modal_at_point(x, y).is_some()
    }

    /// Whether `(x, y)` falls inside a live, allowed, authored-opaque anchored overlay painted
    /// after `i` (covering frame 0 of an opacity entrance fade before wheel hits register).
    pub(super) fn covered_by_overlay_above(&self, i: usize, x: f32, y: f32) -> bool {
        (i + 1..self.tree.nodes.len()).any(|j| {
            self.allowed(j)
                && !self.subtree_exiting(j)
                && !self.subtree_unmounted(j)
                && self.tree.nodes[j].above.as_ref().is_some_and(|a| !a.backdrop)
                && self.authored_opaque(j)
                && self.node_contains(j, x, y)
        })
    }

    /// Whether node `j` and every ancestor have authored `El::opacity` above the hit threshold
    /// (independent of presence entrance fades).
    fn authored_opaque(&self, mut j: usize) -> bool {
        loop {
            if self.tree.nodes[j].vis.opacity <= 0.001 { return false; }
            let Some(p) = self.tree.nodes[j].parent else { return true };
            j = p;
        }
    }

    /// Whether node `i` is `target` or an ancestor of it.
    pub(in crate::runtime) fn node_holds(&self, i: usize, target: usize) -> bool {
        std::iter::successors(Some(target), |&p| self.tree.nodes[p].parent).any(|p| p == i)
    }

    /// Whether node `i` is a direct [`El::line_widget`] child of a text field: presses in the
    /// widget gap belong to the widget (or its interactive descendants), never falling through to
    /// the enclosing text field's caret.
    #[inline]
    fn is_line_widget_child(&self, i: usize) -> bool {
        self.tree.nodes[i].parent.is_some_and(|p| {
            self.tree.nodes[p].text.as_ref().is_some_and(|t| !t.cold.line_widgets.is_empty())
        })
    }

    /// Whether node `i` is a live, allowed primary input target (selectable text included).
    fn is_primary_target(&self, i: usize) -> bool {
        let n = &self.tree.nodes[i];
        // A secondary-only child must not obscure primary input or background blur.
        !self.subtree_exiting(i) && self.allowed(i) && (n.has_primary_handler() || n.input.is_some() || n.role == "textbox"
            || (n.role == "button" && n.vis_flags.hit()) || n.window_drag != crate::el::WindowDrag::None || n.focus.enabled || n.handlers.modal.is_some()
            || self.is_selectable(i)
            || self.is_line_widget_child(i)
            || (n.text.as_ref().is_some_and(|t| !t.cold.links.is_empty()) && !self.node_disabled(i)))
    }

    /// The topmost element under (x, y) that takes primary input, selectable text included.
    pub(in crate::runtime) fn top_target(&self, x: f32, y: f32) -> Option<usize> {
        if self.modal_blocking_point(x, y).is_some() { return None; }
        self.hit.find_hit(|id, r| {
            if !self.hit_contains(id, r, x, y) { return None; }
            let i = *self.tree.node_index.get(&id)?;
            self.is_primary_target(i).then_some(i)
        })
    }

    /// The element under (x, y) that chooses the pointer's cursor: the topmost live, allowed hit
    /// target painted above any primary target that sets a cursor (itself or on an ancestor not
    /// also enclosing the primary target), else the topmost primary target—overridden in paint
    /// order by a live, visible disabled control (when [`Cx::disabled_cursor`] applies or the
    /// control sets an explicit [`El::cursor`]) or, when a hit target lies beneath `(x, y)`, by an
    /// enabled handler-less element with an explicit [`El::cursor`] painted above it.
    pub(in crate::runtime) fn cursor_target(&self, x: f32, y: f32) -> Option<usize> {
        if self.modal_blocking_point(x, y).is_some() { return None; }
        let primary = self.top_target(x, y);
        let shared_ancestor = |a: usize| primary.is_some_and(|p| self.node_holds(a, p));
        let mut hit_target = primary;
        let mut base_hit: Option<usize> = None;
        for &(id, r) in self.hit.hits().iter().rev() {
            if !self.hit_contains(id, r, x, y) { continue; }
            let Some(&i) = self.tree.node_index.get(&id) else { continue };
            if self.subtree_exiting(i) || !self.allowed(i) { continue; }
            if Some(i) == primary {
                hit_target = primary;
                break;
            }
            if std::iter::successors(Some(i), |&k| self.tree.nodes[k].parent)
                .take_while(|&k| !shared_ancestor(k))
                .any(|k| self.explicit_cursor(k).is_some())
            {
                hit_target = Some(i);
                break;
            }
            base_hit = Some(i);
        }
        let min_hit = hit_target.or(base_hit);
        if (!self.tree.has_disabled && (!self.tree.has_explicit_cursor || min_hit.is_none()))
            || !self.tree.built
            || self.paint.drawn.len() != self.tree.nodes.len()
            || self.paint.inh_scratch.len() != self.tree.nodes.len()
        {
            return hit_target;
        }
        let order = self.paint.layer_paint_order();
        let has_default = self.commit.defaults.disabled_cursor.is_some();
        let stamp = (self.tree.nodes_gen(), self.commit.commit_gen(), has_default, order.len());
        let needs_rebuild = {
            let cache = self.hit.disabled_cursor_cache.borrow();
            cache.stamp != Some(stamp)
                || (!order.is_empty()
                    && !cache.entries.iter().all(|&(k, i, _)| order.get(k as usize).copied() == Some(i as usize)))
        };
        if needs_rebuild {
            let mut cache = self.hit.disabled_cursor_cache.borrow_mut();
            cache.entries.clear();
            let count = if order.is_empty() { self.tree.nodes.len() } else { order.len() };
            for k in 0..count {
                let i = if order.is_empty() { k } else { order[k] };
                if self.tree.has_disabled && self.is_disabled_control(i) {
                    let wants_default = has_default && !self.disabled_cursor_suppressed(i);
                    let has_cursor = !wants_default
                        && std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent)
                            .filter(|&p| p == i || self.is_disabled_control(p))
                            .any(|p| self.tree.nodes[p].handlers.cursor.is_some());
                    if wants_default || has_cursor {
                        cache.entries.push((k as u32, i as u32, true));
                    }
                } else if self.tree.has_explicit_cursor
                    && Self::is_handlerless_explicit_cursor(&self.tree.nodes[i])
                    && (!self.tree.has_disabled || !self.node_disabled(i))
                {
                    cache.entries.push((k as u32, i as u32, false));
                }
            }
            cache.stamp = Some(stamp);
            #[cfg(test)]
            { cache.rebuilds += 1; }
        }
        let cache = self.hit.disabled_cursor_cache.borrow();
        let mut ht_rank: Option<Option<usize>> = None;
        let mut base_rank: Option<Option<usize>> = None;
        for &(k, i, is_disabled) in cache.entries.iter().rev() {
            let (k, i) = (k as usize, i as usize);
            if Some(i) == hit_target { break; }
            if order.is_empty() && hit_target.is_some_and(|ht| i <= ht) { break; }
            if !is_disabled {
                let Some(base) = min_hit else { continue };
                if i == base || (order.is_empty() && i <= base) { continue; }
            }
            if self.subtree_exiting(i) || !self.allowed(i) {
                continue;
            }
            if is_disabled {
                let wants_default = has_default && !self.disabled_cursor_suppressed(i);
                if !wants_default && self.disabled_control_explicit_cursor(i).is_none() {
                    continue;
                }
            } else if self.explicit_cursor(i).is_none() {
                continue;
            }
            if self.cursor_node_visible_at(i, x, y) {
                if let Some(ht) = hit_target && !order.is_empty() {
                    let rank = *ht_rank.get_or_insert_with(|| order.iter().rposition(|&idx| idx == ht));
                    if rank.is_some_and(|r| k <= r) {
                        break;
                    }
                }
                if !is_disabled
                    && hit_target.is_none()
                    && let Some(base) = base_hit
                    && !order.is_empty()
                {
                    let rank = *base_rank.get_or_insert_with(|| order.iter().rposition(|&idx| idx == base));
                    if rank.is_some_and(|r| k <= r) {
                        continue;
                    }
                }
                return Some(i);
            }
        }
        hit_target
    }

    /// Whether node `i` is drawn, visible (or hover-group-revealed at `(x, y)`), and contains
    /// window point `(x, y)` after ancestor clips and turned layers.
    fn cursor_node_visible_at(&self, i: usize, x: f32, y: f32) -> bool {
        let Some(h) = self.paint.inh_scratch.get(i) else { return false };
        if h.anchor_hidden() {
            return false;
        }
        if h.opacity <= 0.001 {
            if h.hit_opacity <= 0.001 {
                return false;
            }
            let c = self.paint.inh_cold_of(h);
            if c.group_hidden && !contains(c.group_rect, x, y) {
                return false;
            }
        }
        self.node_contains(i, x, y)
    }

    /// The element a press, hover or drag at (x, y) goes to. Selectable text passes them to the
    /// nearest ancestor that handles them (a clickable or draggable row), unless the text has
    /// its own handlers or the point is on one of its links; selecting goes on beside that
    /// (`selectable_at`).
    fn resolve_selectable_target(&self, i: usize, x: f32, y: f32) -> usize {
        let n = &self.tree.nodes[i];
        if !self.is_selectable(i) || n.has_primary_handler() || self.link_at(i, x, y).is_some() { return i; }
        let handles = |n: &Node| n.has_primary_handler() || n.focus.enabled;
        let mut p = n.parent;
        while let Some(a) = p {
            if self.subtree_exiting(a) || !self.allowed(a) || self.tree.nodes[a].handlers.modal.is_some() { break; }
            if handles(&self.tree.nodes[a]) {
                // A `claims_drag_axis` container leaves selectable text to select under a mouse
                // and only claims a finger past touch slop.
                if self.tree.nodes[a].handlers.claims_drag_axis.is_some()
                    && self.drags_with(a, crate::PointerButton::Primary)
                {
                    break;
                }
                return a;
            }
            p = self.tree.nodes[a].parent;
        }
        i
    }

    pub(in crate::runtime) fn primary_target(&self, x: f32, y: f32) -> Option<usize> {
        let i = self.top_target(x, y)?;
        Some(self.resolve_selectable_target(i, x, y))
    }

    /// The hovered primary target at `(x, y)` (for `on_hover` and `focus_highlight`), gated
    /// against `top_hover_hit` to match CSS `:hover` occlusion: any overlying `.hit()` cover
    /// blocks targets beneath it, while layers marked `El::hover_passes_below` let hover pass.
    /// `top` is the `top_hover_hit` at `(x, y)`.
    pub(in crate::runtime) fn hover_target(&self, top: Option<usize>, x: f32, y: f32) -> Option<usize> {
        let top = top?;
        let i = self.hit.find_hit(|id, r| {
            if !self.hit_contains(id, r, x, y) { return None; }
            let i = *self.tree.node_index.get(&id)?;
            (!self.tree.nodes[i].focus.hover_below && self.is_primary_target(i)).then_some(i)
        })?;
        let h = self.resolve_selectable_target(i, x, y);
        (self.node_holds(h, top) || self.node_holds(top, h)).then_some(h)
    }

    /// A focusable scroll region, which a press on plain content inside it focuses, as a web
    /// page focuses a `tabIndex` scroller.
    pub(in crate::runtime) fn focuses_on_click(&self, i: usize) -> bool {
        self.tree.nodes[i].scroll.is_some()
            && self.tree.nodes[i].focus.enabled
            && self.allows_press_focus(&self.tree.nodes[i])
    }

    /// The focusable scroll region a press at (x, y) lands in beneath `layer`
    /// (`El::press_focuses_below`): the topmost element there outside the layer, or the nearest
    /// region holding it.
    pub(in crate::runtime) fn scroll_region_below(&self, layer: usize, x: f32, y: f32) -> Option<usize> {
        let in_layer = |i: usize| std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent).any(|p| p == layer);
        let under = self.hit.find_hit(|id, r| {
            if !self.hit_contains(id, r, x, y) { return None; }
            let i = *self.tree.node_index.get(&id)?;
            (!in_layer(i) && !self.subtree_exiting(i) && self.allowed(i)).then_some(i)
        })?;
        std::iter::successors(Some(under), |&p| self.tree.nodes[p].parent).find(|&p| self.focuses_on_click(p) && self.can_focus(p))
    }

    /// The selectable text under (x, y), if it's the topmost thing there that takes input.
    pub(in crate::runtime) fn selectable_at(&self, x: f32, y: f32) -> Option<usize> {
        self.top_target(x, y).filter(|&i| self.is_selectable(i))
    }

    /// The node at `path`, unless it is on its way out.
    pub(crate) fn live_index(&self, path: &str) -> Option<usize> {
        self.tree.find_path(path, |i| !self.subtree_exiting(i))
    }

    pub(in crate::runtime) fn in_viewport(&self, x: f32, y: f32) -> bool {
        contains([0.0, 0.0, self.viewport.0, self.viewport.1], x, y)
    }

    pub(in crate::runtime) fn register_node_hits(
        &mut self,
        i: usize,
        pinh_clip: [f32; 4],
        (effective_opacity, visible): (f32, bool),
        rect_pt: [f32; 4],
        (press_k, press_anchor, press_off): (f32, [f32; 2], [f32; 2]),
    ) {
        let s = self.env.scale;
        let n = &self.tree.nodes[i];
        let hits_before = self.hit.hits_len();
        if (n.vis_flags.hit() || n.handlers.get().is_some_and(crate::el::Handlers::takes_hit) || n.input.is_some() || n.role == "textbox" || n.window_drag != crate::el::WindowDrag::None || n.focus.get().is_some_and(|f| f.enabled)
            || n.vis.cold.get().is_some_and(|c| c.image_menu.is_some())
            || self.is_selectable(i)
            || self.is_line_widget_child(i)
            || (n.text.as_ref().is_some_and(|t| !t.cold.links.is_empty()) && !self.is_text_hidden(i)))
            && !self.subtree_exiting(i)
            && self.allowed(i) && effective_opacity > 0.001 && visible
        {
            let c = if n.parent.is_some() { pinh_clip } else { self.paint.inh_scratch[0].clip };
            let rect_pt = if (press_k - 1.0).abs() > 1e-5 {
                let [ax, ay] = press_anchor;
                [ax + (rect_pt[0] - ax) / press_k, ay + (rect_pt[1] - ay) / press_k,
                    ax + (rect_pt[2] - ax) / press_k, ay + (rect_pt[3] - ay) / press_k]
            } else { rect_pt };
            let rect_pt = if press_off != [0.0; 2] {
                [rect_pt[0] - press_off[0], rect_pt[1] - press_off[1],
                    rect_pt[2] - press_off[0], rect_pt[3] - press_off[1]]
            } else { rect_pt };
            let sc = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
            let rect_pt = crate::runtime::paint::content::clip::expand_text_line_layout_x(n, rect_pt.map(|v| v * s), sc, s).map(|v| v / s);
            let cr = [
                rect_pt[0].max(c[0] / s),
                rect_pt[1].max(c[1] / s),
                rect_pt[2].min(c[2] / s),
                rect_pt[3].min(c[3] / s),
            ];
            let rect = if n.parent.is_some() { cr } else { rect_pt };
            if !self.push_link_hits(i, rect_pt, rect) { self.hit.push_hit(self.tree.nodes[i].id, rect); }
            let n = &self.tree.nodes[i];
            if n.vis_flags.hit() && effective_opacity > 0.0 && rect[2] > rect[0] && rect[3] > rect[1] {
                let screen_rect = self.hit_screen_rect(n.id, rect);
                self.hit.push_overlay_hit(screen_rect);
            }
        }
        // What a wheel chains up from, in the same paint order: what takes input, every scroll
        // view, and the roots of what is drawn over others (an anchored overlay, a `raise()`d
        // panel, a sticky element), whatever their fill, so a wheel over any of them starts there,
        // not on what lies beneath. Other boxes without a handler let the wheel through, as an
        // element with `pointer-events: none` does.
        let n = &self.tree.nodes[i];
        if (self.hit.hits_len() > hits_before
            || n.scroll.is_some()
            || n.above.is_some()
            || n.vis_flags.raise()
            || n.sticky.is_some()
            || n.handlers.get().is_some_and(|h| h.edge_drags.is_some()))
            && !self.subtree_exiting(i) && self.allowed(i) && effective_opacity > 0.001 && visible
        {
            let c = if n.parent.is_some() { pinh_clip } else { self.paint.inh_scratch[0].clip };
            let r = if n.parent.is_some() {
                [rect_pt[0].max(c[0] / s), rect_pt[1].max(c[1] / s), rect_pt[2].min(c[2] / s), rect_pt[3].min(c[3] / s)]
            } else { rect_pt };
            self.hit.push_wheel_hit(n.id, r);
        }
        if self.tree.nodes[i].cold.get().is_some_and(|c| c.help.is_some() && (!c.help_cut || c.help_cut_target.is_some() || c.help_cut_rest > 0 || self.tree.nodes[i].text_cut(s))) && !self.subtree_exiting(i) && self.allowed(i) && effective_opacity > 0.001 && visible {
            let c = if self.tree.nodes[i].parent.is_some() { pinh_clip } else { NO_CLIP };
            let r = [rect_pt[0].max(c[0] / s), rect_pt[1].max(c[1] / s), rect_pt[2].min(c[2] / s), rect_pt[3].min(c[3] / s)];
            self.hit.push_help_hit(self.tree.nodes[i].id, r, hits_before, None);
            // The cold block the test above read: a held-open tooltip costs nothing to find later.
            if self.hit.help_held.is_none() && r[2] > r[0] && r[3] > r[1] && self.tree.nodes[i].cold.get().is_some_and(|c| c.help_open) { self.hit.help_held = Some(self.tree.nodes[i].id); }
        }
        if self.tree.has_link_help && self.tree.nodes[i].text.as_ref().and_then(|t| t.cold.get()).is_some_and(|c| c.links.iter().any(|l| l.help.is_some())) && !self.subtree_exiting(i) && self.allowed(i) && effective_opacity > 0.001 && visible {
            let c = if self.tree.nodes[i].parent.is_some() { pinh_clip } else { NO_CLIP };
            self.push_link_help_hits(i, rect_pt, [c[0] / s, c[1] / s, c[2] / s, c[3] / s], hits_before);
        }
        if self.tree.has_text_help && self.tree.nodes[i].text.as_ref().and_then(|t| t.cold.get()).is_some_and(|c| !c.helps.is_empty()) && !self.tree.nodes[i].is_secure() && !self.is_text_hidden(i) && !self.subtree_exiting(i) && self.allowed(i) && effective_opacity > 0.001 && visible {
            let c = if self.tree.nodes[i].parent.is_some() { pinh_clip } else { NO_CLIP };
            self.push_text_help_hits(i, rect_pt, [c[0] / s, c[1] / s, c[2] / s, c[3] / s], hits_before);
        }
        if self.tree.has_icon_help && self.tree.nodes[i].text.as_ref().and_then(|t| t.cold.get()).is_some_and(|c| c.pills.iter().any(|p| p.bare.as_deref().is_some_and(|b| b.help.is_some()))) && !self.subtree_exiting(i) && self.allowed(i) && effective_opacity > 0.001 && visible {
            let c = if self.tree.nodes[i].parent.is_some() { pinh_clip } else { NO_CLIP };
            self.push_icon_help_hits(i, rect_pt, [c[0] / s, c[1] / s, c[2] / s, c[3] / s], hits_before);
        }
        if self.tree.nodes[i].handlers.get().is_some_and(|h| h.drop.is_some() || h.app_drop.is_some()) && !self.subtree_exiting(i) && self.allowed(i) && effective_opacity > 0.001 && visible {
            let c = if self.tree.nodes[i].parent.is_some() { pinh_clip } else { NO_CLIP };
            let r = [rect_pt[0].max(c[0] / s), rect_pt[1].max(c[1] / s), rect_pt[2].min(c[2] / s), rect_pt[3].min(c[3] / s)];
            self.hit.push_drop_hit(self.tree.nodes[i].id, r, hits_before);
        }
    }
}

/// Whether `(x, y)` lies inside the horizontal parallelogram inscribed in `box_edges`
/// (`[x0, y0, x1, y1]`) for `slant = tan(radians)` (positive leans top right; narrow boxes clamp
/// the lean to the box's width, matching `clip.wgsl` `sd_slanted`).
#[inline]
fn slant_contains(box_edges: [f32; 4], slant: f32, x: f32, y: f32) -> bool {
    if slant == 0.0 { return true; }
    let (hx, hy) = ((box_edges[2] - box_edges[0]) * 0.5, (box_edges[3] - box_edges[1]) * 0.5);
    if hx <= 0.0 || hy <= 0.0 { return false; }
    let t = slant.clamp(-(hx / hy), hx / hy);
    let inner_hx = (hx - t.abs() * hy).max(0.0);
    ((x - (box_edges[0] + hx)) + t * (y - (box_edges[1] + hy))).abs() <= inner_hx
}

#[cfg(test)]
#[path = "hit_tests.rs"]
mod tests;
