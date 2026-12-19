//! Per-paint hit and hover geometry change detection (`hit_geom_gen` and `drag_hit_gen`).
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use std::hash::{Hash, Hasher};

use super::*;

impl PaintBuildHitGeomCoreExt for RuntimeCore {
    #[inline]
    fn node_hit_geom_same(&self, prev: &paint_keep::PrevHitGeom<'_>, i: usize, any_turned: bool) -> bool {
        let (cur, was) = (&self.paint.inh_scratch[i], &prev.inh[i]);
        if any_turned && (self.paint.inh_mod_of(cur).turn != 0 || prev.inh_turn_at(i) != 0) {
            return false;
        }
        if (cur.opacity > 0.001) != (was.opacity > 0.001) {
            return false;
        }
        if !same_f32_4(self.paint.drawn[i], prev.drawn[i])
            || self.paint.drawn_scale_at(i).to_bits() != prev.drawn_scale_at(i).to_bits()
        {
            return false;
        }
        if let Some(p) = self.tree.nodes[i].parent()
            && !same_f32_4(self.paint.inh_clip_of(&self.paint.inh_scratch[p]), prev.inh_clip_at(p))
        {
            return false;
        }
        true
    }

    fn hover_nodes_geom_changed(&self, prev: &paint_keep::PrevHitGeom<'_>, any_turned: bool) -> bool {
        let n = self.tree.nodes.len();
        let check_interaction = self.tree.has_hover_or_press_visuals || self.tree.has_hover_alone;
        for i in 0..n {
            let node = &self.tree.nodes[i];
            if (node.key.is_some() && !node.focus.hover_below)
                || (check_interaction && node_tracks_interaction(node))
                || node.vis.cold.get().is_some_and(|c| c.slant != 0.0)
            {
                if !self.node_hit_geom_same(prev, i, any_turned) {
                    return true;
                }
            } else if node.text_spec().is_some_and(|t| !t.cold.links.is_empty() || t.cold.on_hover_offset.is_some())
                && (!same_f32_4(self.paint.drawn[i], prev.drawn[i])
                    || self.paint.drawn_scale_at(i).to_bits() != prev.drawn_scale_at(i).to_bits())
            {
                return true;
            }
        }
        if let Some(cap) = self.pointer.captured_path()
            && let Some(cap_i) = self.tree.find_path(cap, |i| !self.subtree_exiting(i) && !self.subtree_unmounted(i))
        {
            let mut cur = Some(cap_i);
            while let Some(i) = cur {
                if !self.node_hit_geom_same(prev, i, any_turned) {
                    return true;
                }
                cur = self.tree.nodes[i].parent();
            }
        }
        if let Some(scope) = self.kbd.modal_scope.as_ref() {
            for layer in &scope.layers {
                if layer.index >= n || !self.node_hit_geom_same(prev, layer.index, any_turned) {
                    return true;
                }
                if let Some(h) = layer.host
                    && (h >= n || !self.node_hit_geom_same(prev, h, any_turned))
                {
                    return true;
                }
                for j in 0..n {
                    let node = &self.tree.nodes[j];
                    let check_own = layer.own.get(j).copied().unwrap_or(false)
                        && (node.above.is_some()
                            || node.is_portal_surface()
                            || node.handlers.get().is_some_and(crate::el::Handlers::takes_hit)
                            || node.focus.get().is_some_and(|f| f.enabled));
                    let check_host = layer.host_nodes.as_ref().is_some_and(|hn| hn.get(j).copied().unwrap_or(false));
                    if (check_own || check_host) && !self.node_hit_geom_same(prev, j, any_turned) {
                        return true;
                    }
                }
            }
        }
        false
    }

    #[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
    fn drag_hits_changed(
        &self,
        prev: &paint_keep::PrevHitGeom<'_>,
        hits_same: bool,
        any_turned: bool,
        hit_has_turn: bool,
    ) -> bool {
        if self.has_window_modal() && !self.has_modal_exempt() {
            return false;
        }
        let help_same = help_hits_equal(&self.hit.help_hits, prev.help);
        let help_has_turn = |list: &[(NodeId, [f32; 4], usize, Option<usize>)]| {
            list.iter().any(|&(id, _, _, _)| {
                let Some(&i) = self.tree.node_index.get(&id) else { return true };
                self.paint.inh_mod_of(&self.paint.inh_scratch[i]).turn != 0 || prev.inh_turn_at(i) != 0
            })
        };
        if hits_same && help_same {
            let slant_moved = self.hit.hits.iter().any(|&(id, _)| {
                let Some(&i) = self.tree.node_index.get(&id) else { return true };
                self.tree.nodes[i].vis.cold.get().is_some_and(|c| c.slant != 0.0)
                    && !same_f32_4(self.paint.drawn[i], prev.drawn[i])
            });
            return hit_has_turn || slant_moved || (any_turned && help_has_turn(&self.hit.help_hits));
        }
        let mut bounds = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
        let mut has_drag = false;
        for &(id, r) in self.hit.hits.iter().chain(prev.hits.iter()) {
            let Some(&i) = self.tree.node_index.get(&id) else { return true };
            if any_turned && (self.paint.inh_mod_of(&self.paint.inh_scratch[i]).turn != 0 || prev.inh_turn_at(i) != 0) {
                return true;
            }
            if self.tree.nodes[i].window_drag().is_drag() && r[2] > r[0] && r[3] > r[1] {
                has_drag = true;
                bounds[0] = bounds[0].min(r[0]);
                bounds[1] = bounds[1].min(r[1]);
                bounds[2] = bounds[2].max(r[2]);
                bounds[3] = bounds[3].max(r[3]);
            }
        }
        if !has_drag {
            return false;
        }
        if any_turned && (help_has_turn(&self.hit.help_hits) || help_has_turn(prev.help)) {
            return true;
        }
        let overlaps = |r: [f32; 4]| {
            r[2] > r[0] && r[3] > r[1]
                && r[0] < bounds[2] && r[2] > bounds[0]
                && r[1] < bounds[3] && r[3] > bounds[1]
        };
        let mut cur_help = self.hit.help_hits.iter().filter(|h| overlaps(h.1));
        let mut prev_help = prev.help.iter().filter(|h| overlaps(h.1));
        let mut any_help = false;
        loop {
            match (cur_help.next(), prev_help.next()) {
                (Some(&(ida, ra, sa, _)), Some(&(idb, rb, sb, _))) => {
                    any_help = true;
                    if ida != idb || sa != sb || !same_f32_4(ra, rb) {
                        return true;
                    }
                }
                (None, None) => break,
                _ => return true,
            }
        }
        let mut cur_hits = self.hit.hits.iter().enumerate().filter(|&(_, &(_, r))| overlaps(r));
        let mut prev_hits = prev.hits.iter().enumerate().filter(|&(_, &(_, r))| overlaps(r));
        loop {
            match (cur_hits.next(), prev_hits.next()) {
                (Some((ia, &(ida, ra))), Some((ib, &(idb, rb)))) => {
                    if ida != idb || !same_f32_4(ra, rb) || (any_help && ia != ib) {
                        return true;
                    }
                }
                (None, None) => return false,
                _ => return true,
            }
        }
    }

    #[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
    fn spatial_build_drag_hits_changed(&self, prev: &paint_keep::PrevHitGeom<'_>, any_turned: bool) -> bool {
        if self.has_window_modal() && !self.has_modal_exempt() {
            return false;
        }
        let s = self.env.scale;
        if !(s > 0.0 && s.is_finite()) {
            return true;
        }
        let sp = &self.paint.spatial;
        let mut bounds = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
        let mut has_drag = false;
        for &(id, r) in &self.hit.hits {
            let Some(&i) = self.tree.node_index.get(&id) else { return true };
            if any_turned && self.paint.inh_mod_of(&self.paint.inh_scratch[i]).turn != 0 {
                return true;
            }
            if self.tree.nodes[i].window_drag().is_drag() {
                if sp.cur_sid_of(i) != 0 {
                    return true;
                }
                if r[2] > r[0] && r[3] > r[1] {
                    has_drag = true;
                    bounds = [bounds[0].min(r[0]), bounds[1].min(r[1]), bounds[2].max(r[2]), bounds[3].max(r[3])];
                }
            }
        }
        for &(id, r) in prev.hits {
            let Some(&i) = self.tree.node_index.get(&id) else { return true };
            if any_turned && prev.inh_turn_at(i) != 0 {
                return true;
            }
            if self.tree.nodes[i].window_drag().is_drag() {
                if sp.prev_sid_of(i) != 0 {
                    return true;
                }
                if r[2] > r[0] && r[3] > r[1] {
                    has_drag = true;
                    bounds = [bounds[0].min(r[0]), bounds[1].min(r[1]), bounds[2].max(r[2]), bounds[3].max(r[3])];
                }
            }
        }
        if !has_drag {
            return false;
        }
        if !sp.is_active_entries() || !sp.prev_had_spatial || sp.entries.len() != sp.prev_scopes.len() {
            return true;
        }
        let bounds_px = bounds.map(|v| v * s);
        let nodes = sp.nodes();
        for sid in 1..sp.entries.len() {
            let (e, ps) = (sp.entries[sid], sp.prev_scopes[sid]);
            let Some(sn) = nodes.get(sid) else { return true };
            if e.node_id != ps.node_id
                || e.is_sticky != ps.is_sticky
                || rects_overlap(sn.clip, bounds_px)
                || rects_overlap(ps.clip, bounds_px)
            {
                return true;
            }
        }
        if any_turned
            || self.hit.help_hits.iter().chain(prev.help.iter()).any(|h| !self.tree.node_index.contains_key(&h.0))
        {
            return true;
        }
        let cur_is_base = |id: NodeId| self.tree.node_index.get(&id).is_some_and(|&i| sp.cur_sid_of(i) == 0);
        let prev_is_base = |id: NodeId| self.tree.node_index.get(&id).is_some_and(|&i| sp.prev_sid_of(i) == 0);
        let mut cur_help = self.hit.help_hits.iter().filter(|h| cur_is_base(h.0) && rects_overlap(h.1, bounds));
        let mut prev_help = prev.help.iter().filter(|h| prev_is_base(h.0) && rects_overlap(h.1, bounds));
        let mut any_help = false;
        loop {
            match (cur_help.next(), prev_help.next()) {
                (Some(&(ida, ra, sa, _)), Some(&(idb, rb, sb, _))) => {
                    any_help = true;
                    if ida != idb || sa != sb || !same_f32_4(ra, rb) {
                        return true;
                    }
                }
                (None, None) => break,
                _ => return true,
            }
        }
        let mut cur_hits = self.hit.hits.iter().enumerate().filter(|&(_, &(id, r))| cur_is_base(id) && rects_overlap(r, bounds));
        let mut prev_hits = prev.hits.iter().enumerate().filter(|&(_, &(id, r))| prev_is_base(id) && rects_overlap(r, bounds));
        loop {
            match (cur_hits.next(), prev_hits.next()) {
                (Some((ia, &(ida, ra))), Some((ib, &(idb, rb)))) => {
                    if ida != idb || !same_f32_4(ra, rb) || (any_help && ia != ib) {
                        return true;
                    }
                    if let Some(&i) = self.tree.node_index.get(&ida)
                        && self.tree.nodes[i].vis.cold.get().is_some_and(|c| c.slant != 0.0)
                        && !same_f32_4(self.paint.drawn[i], prev.drawn[i])
                    {
                        return true;
                    }
                }
                (None, None) => return false,
                _ => return true,
            }
        }
    }

    #[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
    fn spatial_pure_scroll_drag_changed(&self, prev_nodes: &[([f32; 2], [f32; 4])]) -> bool {
        if self.has_window_modal() && !self.has_modal_exempt() {
            return false;
        }
        let s = self.env.scale;
        if !(s > 0.0 && s.is_finite()) {
            return true;
        }
        let nodes = self.paint.spatial.nodes();
        let len = nodes.len().min(prev_nodes.len());
        let moved = |sid: u16| -> bool {
            let k = usize::from(sid);
            k != 0
                && k < len
                && (!same_f32_4(nodes[k].clip, prev_nodes[k].1)
                    || nodes[k].offset[0].to_bits() != prev_nodes[k].0[0].to_bits()
                    || nodes[k].offset[1].to_bits() != prev_nodes[k].0[1].to_bits())
        };
        let mut bounds = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
        let mut has_drag = false;
        for &(id, r) in &self.hit.hits {
            let Some(&i) = self.tree.node_index.get(&id) else { return true };
            if !self.tree.nodes[i].window_drag().is_drag() {
                continue;
            }
            if moved(self.paint.spatial.cur_sid_of(i)) {
                return true;
            }
            let wr = self.hit_screen_rect(id, r);
            if wr[2] > wr[0] && wr[3] > wr[1] {
                has_drag = true;
                bounds = [bounds[0].min(wr[0]), bounds[1].min(wr[1]), bounds[2].max(wr[2]), bounds[3].max(wr[3])];
            }
        }
        if !has_drag {
            return false;
        }
        let bounds_px = bounds.map(|v| v * s);
        (1..len).any(|sid| {
            moved(sid as u16)
                && (rects_overlap(nodes[sid].clip, bounds_px) || rects_overlap(prev_nodes[sid].1, bounds_px))
        })
    }

    /// Advances `hit_geom_gen` (and on Windows/tests `drag_hit_gen`) only when the current paint
    /// changed geometry, hit lists, clips, turns, scale, order metadata, lazy text-row ranges /
    /// fills, or `0.001` hit visibility relative to the previous frame swapped into `PaintKeep`.
    /// Returns whether `hit_geom_gen` advanced.
    fn update_hit_geom_gens(&mut self, was_built: bool) -> bool {
        const META_FLYING: u8 = 1 << 0;
        const META_MODAL_SCOPE: u8 = 1 << 2;
        const META_WINDOW_MODAL: u8 = 1 << 3;
        const META_TURNED: u8 = 1 << 4;
        const META_MODAL_EXEMPT: u8 = 1 << 5;
        const META_COMPARE_MASK: u8 = !META_TURNED;

        let cur_flags = (u8::from(!self.motion.flying.is_empty()) * META_FLYING)
            | (u8::from(self.kbd.modal_scope.is_some()) * META_MODAL_SCOPE)
            | (u8::from(self.has_window_modal()) * META_WINDOW_MODAL)
            | (u8::from(self.has_modal_exempt()) * META_MODAL_EXEMPT)
            | (u8::from(!self.paint.turn_scratch.is_empty()) * META_TURNED);
        let cur_meta = types::HitGeomMeta {
            scale_bits: self.env.scale.to_bits(),
            flags: cur_flags,
            text_rows_stamp: text_rows_stamp(&self.paint.text_rows),
            text_fill_gen: self.tree.text_fill_gen,
        };
        let prev_meta = self.tree.hit_geom_meta;
        self.tree.hit_geom_meta = cur_meta;
        let both_flags = prev_meta.flags | cur_meta.flags;
        let meta_volatile = (both_flags & META_FLYING) != 0;
        let text_rows_changed = prev_meta.text_rows_stamp != cur_meta.text_rows_stamp
            || prev_meta.text_fill_gen != cur_meta.text_fill_gen;
        let any_turned = (both_flags & META_TURNED) != 0;
        let n = self.tree.nodes.len();
        let hover_cached = self.pointer.pos.is_some()
            && self.pointer.hover_cache.borrow().basis.is_some();

        #[cfg_attr(not(any(target_os = "windows", any(test, feature = "test-helpers"))), allow(unused_variables))]
        let (hit_changed, drag_changed, carry_hits_ptr) = {
            let prev = self.paint.keep.or_init().prev_hit_geom();
            let spatial_active = self.paint.spatial.is_active_entries() || self.paint.spatial.prev_had_spatial;
            let spatial_geom = spatial_active && self.paint.spatial.geom_changed();
            let base_changed = !was_built
                || prev_meta.scale_bits != cur_meta.scale_bits
                || (prev_meta.flags & META_COMPARE_MASK) != (cur_meta.flags & META_COMPARE_MASK)
                || meta_volatile
                || self.paint.drawn.len() != n
                || prev.drawn.len() != n
                || (!self.paint.drawn_scale.is_empty() && self.paint.drawn_scale.len() != n)
                || (!prev.drawn_scale.is_empty() && prev.drawn_scale.len() != n)
                || self.paint.inh_scratch.len() != n
                || prev.inh.len() != n;
            if base_changed {
                (true, true, None)
            } else if spatial_geom {
                #[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
                let drag_changed = self.spatial_build_drag_hits_changed(&prev, any_turned);
                #[cfg(not(any(target_os = "windows", any(test, feature = "test-helpers"))))]
                let drag_changed = false;
                (true, drag_changed, None)
            } else if (!hover_cached || text_rows_changed) && !cfg!(any(target_os = "windows", any(test, feature = "test-helpers"))) {
                (true, false, None)
            } else {
                let hits_same = hits_equal(&self.hit.hits, prev.hits);
                let carry_ptr = (hits_same && !any_turned && !spatial_active).then(|| prev.hits.as_ptr().cast());
                let hit_has_turn = any_turned && hits_same && self.hit.hits.iter().any(|&(id, _)| {
                    let Some(&i) = self.tree.node_index.get(&id) else { return true };
                    self.paint.inh_mod_of(&self.paint.inh_scratch[i]).turn != 0 || prev.inh_turn_at(i) != 0
                });
                let hit_changed = !hover_cached
                    || text_rows_changed
                    || !hits_same
                    || hit_has_turn
                    || self.hover_nodes_geom_changed(&prev, any_turned);
                #[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
                let drag_changed = if spatial_active {
                    self.spatial_build_drag_hits_changed(&prev, any_turned)
                } else {
                    self.drag_hits_changed(&prev, hits_same, any_turned, hit_has_turn)
                };
                #[cfg(not(any(target_os = "windows", any(test, feature = "test-helpers"))))]
                let drag_changed = false;
                (hit_changed, drag_changed, carry_ptr)
            }
        };
        if let Some(prev_ptr) = carry_hits_ptr {
            self.hit.carry_unchanged_hits_grid(prev_ptr, self.viewport, cur_meta.scale_bits, self.tree.nodes_gen());
        } else if self.hit.has_present_hits_stamp() {
            let prev_ptr = {
                let prev = self.paint.keep.or_init().prev_hit_geom();
                hits_ids_equal(&self.hit.hits, prev.hits).then(|| prev.hits.as_ptr().cast())
            };
            if let Some(prev_ptr) = prev_ptr {
                self.hit.carry_unchanged_present_hits(prev_ptr);
            }
        }
        // Matches `semantic::forward::a11y_active` (`a11y::tree::active`)
        // without coupling `paint` to `semantic/`.
        if !cfg!(any(feature = "a11y-tree", test)) || self.host.a11y.is_none() {
            self.paint.bump_drawn_gen();
        } else {
            let drawn_changed = {
                let prev = self.paint.keep.or_init().prev_hit_geom();
                !was_built
                    || self.paint.spatial.is_active_entries()
                    || self.paint.spatial.prev_had_spatial
                    || self.paint.drawn.len() != prev.drawn.len()
                    || !self
                        .paint
                        .drawn
                        .iter()
                        .zip(prev.drawn.iter())
                        .all(|(&a, &b)| same_f32_4(a, b))
                    || !drawn_scale_bits_equal(&self.paint.drawn_scale, prev.drawn_scale)
            };
            if drawn_changed {
                self.paint.bump_drawn_gen();
            }
        }
        if hit_changed {
            self.tree.hit_geom_gen = self.tree.hit_geom_gen.wrapping_add(1);
        }
        #[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
        if drag_changed {
            self.tree.drag_hit_gen = self.tree.drag_hit_gen.wrapping_add(1);
        }
        hit_changed
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildHitGeomCoreExt {
    fn node_hit_geom_same(&self, prev: &paint_keep::PrevHitGeom<'_>, i: usize, any_turned: bool) -> bool;
    fn hover_nodes_geom_changed(&self, prev: &paint_keep::PrevHitGeom<'_>, any_turned: bool) -> bool;
    #[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
    fn drag_hits_changed(&self, prev: &paint_keep::PrevHitGeom<'_>, hits_same: bool, any_turned: bool, hit_has_turn: bool) -> bool;
    #[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
    fn spatial_build_drag_hits_changed(&self, prev: &paint_keep::PrevHitGeom<'_>, any_turned: bool) -> bool;
    #[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
    fn spatial_pure_scroll_drag_changed(&self, prev_nodes: &[([f32; 2], [f32; 4])]) -> bool;
    fn update_hit_geom_gens(&mut self, was_built: bool) -> bool;
}

#[inline]
fn node_tracks_interaction(node: &Node) -> bool {
    node.vis.tracks_hover_paint()
        || node.vis_flags.hover_group()
        || node.vis.tracks_press()
        || node.vis.cold.get().is_some_and(|c| {
            c.hover_alone
                || c.hover_share.is_some()
                || c.hover_scale.is_some()
                || c.group_scale.is_some()
                || c.group_motion.is_some()
        })
        || node.has_press_scale() || node.handlers.get().is_some_and(|h| h.press_offset.is_some())
}

/// Order-independent content/geometry fingerprint of `PaintState::text_rows` (0 when empty).
#[inline]
fn text_rows_stamp(text_rows: &HashMap<NodeId, (f32, f32)>) -> u64 {
    if text_rows.is_empty() {
        return 0;
    }
    let mut sum = 0u64;
    let mut xor = 0u64;
    for (&id, &(r0, r1)) in text_rows {
        let mut h = rune_motion::Fx::default();
        id.0.hash(&mut h);
        r0.to_bits().hash(&mut h);
        r1.to_bits().hash(&mut h);
        let v = h.finish();
        sum = sum.wrapping_add(v);
        xor ^= v.rotate_left(17);
    }
    let mut out = rune_motion::Fx::default();
    text_rows.len().hash(&mut out);
    sum.hash(&mut out);
    xor.hash(&mut out);
    out.finish().max(1)
}

#[inline]
fn drawn_scale_bits_equal(cur: &[f32], prev: &[f32]) -> bool {
    const ONE_BITS: u32 = 1.0f32.to_bits();
    match (cur.is_empty(), prev.is_empty()) {
        (true, true) => true,
        (true, false) => prev.iter().all(|v| v.to_bits() == ONE_BITS),
        (false, true) => cur.iter().all(|v| v.to_bits() == ONE_BITS),
        (false, false) => {
            cur.len() == prev.len() && cur.iter().zip(prev.iter()).all(|(a, b)| a.to_bits() == b.to_bits())
        }
    }
}

#[inline]
fn same_f32_4(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0].to_bits() == b[0].to_bits()
        && a[1].to_bits() == b[1].to_bits()
        && a[2].to_bits() == b[2].to_bits()
        && a[3].to_bits() == b[3].to_bits()
}

#[inline]
fn hits_equal(a: &[(NodeId, [f32; 4])], b: &[(NodeId, [f32; 4])]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(&(ida, ra), &(idb, rb))| ida == idb && same_f32_4(ra, rb))
}

#[inline]
fn hits_ids_equal(a: &[(NodeId, [f32; 4])], b: &[(NodeId, [f32; 4])]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(&(ida, _), &(idb, _))| ida == idb)
}

#[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
#[inline]
fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[2] > a[0] && a[3] > a[1] && b[2] > b[0] && b[3] > b[1]
        && a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}

#[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
#[inline]
fn help_hits_equal(
    a: &[(NodeId, [f32; 4], usize, Option<usize>)],
    b: &[(NodeId, [f32; 4], usize, Option<usize>)],
) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(&(ida, ra, sa, la), &(idb, rb, sb, lb))| {
            ida == idb && sa == sb && la == lb && same_f32_4(ra, rb)
        })
}
