//! Snapshot of pointer/focus interaction inputs used to skip redundant `update_interaction` passes.

/// Snapshot of inputs read by `RuntimeCore::update_interaction` and `refresh_hover_for_build`,
/// keyed on `hit_geom_gen` rather than `build_gen` so non-geometry paint frames skip redundant
/// interaction passes in both `frame_step` and `finish_paint_frame`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) struct InteractionStamp {
    pub(in crate::runtime) hit_geom_gen: u64,
    pub(in crate::runtime) commits: u64,
    pub(in crate::runtime) nodes_gen: u64,
    pub(in crate::runtime) pos: Option<(u32, u32)>,
    pub(in crate::runtime) left: bool,
    pub(in crate::runtime) touch_input: bool,
    pub(in crate::runtime) any_button_down: bool,
    pub(in crate::runtime) pressing: bool,
    pub(in crate::runtime) press_inside: bool,
    pub(in crate::runtime) secondary_held: bool,
    pub(in crate::runtime) captured_hash: Option<u64>,
    pub(in crate::runtime) hover_captured_hash: Option<u64>,
    pub(in crate::runtime) tint_hash: Option<u64>,
    pub(in crate::runtime) hover_hash: u64,
    pub(in crate::runtime) hover_paused: bool,
    pub(in crate::runtime) hold_held: bool,
    pub(in crate::runtime) hold_released: bool,
    pub(in crate::runtime) focus_keyboard: bool,
    pub(in crate::runtime) focus_hash: Option<u64>,
    pub(in crate::runtime) modal: Option<usize>,
    pub(in crate::runtime) reduced_motion: bool,
}

impl crate::runtime::RuntimeCore {
    pub(in crate::runtime) fn interaction_stamp(&self) -> InteractionStamp {
        use std::hash::{Hash, Hasher};
        let hash_opt = |s: Option<&str>| {
            s.map(|v| {
                let mut h = rune_motion::Fx::default();
                v.hash(&mut h);
                h.finish()
            })
        };
        let mut hh = rune_motion::Fx::default();
        self.pointer.hovered.hash(&mut hh);
        self.pointer.hover_within.hash(&mut hh);
        self.pointer.hover_hit.hash(&mut hh);
        if let Some(l) = self.pointer.link_hover.as_deref() {
            true.hash(&mut hh);
            l.path.hash(&mut hh);
            l.node_id.0.hash(&mut hh);
            l.link_index.hash(&mut hh);
        } else {
            false.hash(&mut hh);
        }
        let focus_keyboard = self.kbd.focus.keyboard();
        InteractionStamp {
            hit_geom_gen: self.tree.hit_geom_gen,
            commits: self.commit.commits,
            nodes_gen: self.tree.nodes_gen(),
            pos: self.pointer.pos.map(|(x, y)| (x.to_bits(), y.to_bits())),
            left: self.pointer.left(),
            touch_input: self.pointer.is_touch_input(),
            any_button_down: self.pointer.any_button_down(),
            pressing: self.pointer.pressing(),
            press_inside: self.pointer.press_inside(),
            secondary_held: self.pointer.secondary_held(),
            captured_hash: hash_opt(self.pointer.captured_path()),
            hover_captured_hash: hash_opt(self.hover_captured_path()),
            tint_hash: hash_opt(self.pointer.tint_path()),
            hover_hash: hh.finish(),
            hover_paused: self.pointer.hover_paused,
            hold_held: self.pointer.hover_hold.held(),
            hold_released: self.pointer.hover_hold.released(),
            focus_keyboard,
            focus_hash: focus_keyboard.then(|| hash_opt(self.kbd.focus.path())).flatten(),
            modal: self.active_modal(),
            reduced_motion: self.reduced_motion,
        }
    }

    /// True when `frame_step`'s pre-build `update_interaction` could observe any changed input.
    pub(in crate::runtime) fn needs_frame_interaction(&self) -> bool {
        if !self.tree.built_matches() { return false; }
        if self.pointer.hover_dirty { return true; }
        let Some(prev) = self.pointer.last_interaction else { return true };
        let now = self.interaction_stamp();
        if prev == now {
            return now.hold_held && !self.layout_moving();
        }
        if now.pos.is_none() && !now.focus_keyboard && !self.pointer.captured() && self.pointer.active_tracks_empty() {
            let prev_ignoring_geom = InteractionStamp { hit_geom_gen: now.hit_geom_gen, ..prev };
            if prev_ignoring_geom == now { return false; }
        }
        true
    }

    /// True when `finish_paint_frame` must run `refresh_hover_for_build` / `update_interaction`
    /// even though `update_hit_geom_gens` saw unchanged hit/hover geometry on the same built tree.
    pub(in crate::runtime) fn needs_build_interaction(&self) -> bool {
        if self.pointer.hover_dirty || self.pointer.hover_delays.waiting() {
            return true;
        }
        let Some(prev) = self.pointer.last_interaction else { return true };
        let now = self.interaction_stamp();
        if prev != now {
            return true;
        }
        (now.hold_held || now.hold_released) && !self.layout_moving()
    }
}
