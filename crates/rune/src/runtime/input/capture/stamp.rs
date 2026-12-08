//! Snapshot of pointer/focus interaction inputs used to skip redundant `update_interaction` passes.

/// Snapshot of inputs read by `RuntimeCore::update_interaction`, used to skip redundant pre-build
/// passes in `RuntimeCore::frame_step` when nothing affecting hover or press tracks changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) struct InteractionStamp {
    pub(in crate::runtime) build_gen: u64,
    pub(in crate::runtime) commits: u64,
    pub(in crate::runtime) pos: Option<(u32, u32)>,
    pub(in crate::runtime) left: bool,
    pub(in crate::runtime) pressing: bool,
    pub(in crate::runtime) press_inside: bool,
    pub(in crate::runtime) secondary_held: bool,
    pub(in crate::runtime) captured_hash: Option<u64>,
    pub(in crate::runtime) tint_hash: Option<u64>,
    pub(in crate::runtime) hover_hash: u64,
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
        let focus_keyboard = self.kbd.focus.keyboard();
        InteractionStamp {
            build_gen: self.tree.build_gen,
            commits: self.commit.commits,
            pos: self.pointer.pos.map(|(x, y)| (x.to_bits(), y.to_bits())),
            left: self.pointer.left(),
            pressing: self.pointer.pressing(),
            press_inside: self.pointer.press_inside(),
            secondary_held: self.pointer.secondary_held(),
            captured_hash: hash_opt(self.pointer.captured_path()),
            tint_hash: hash_opt(self.pointer.tint_path()),
            hover_hash: hh.finish(),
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
            let prev_ignoring_build = InteractionStamp { build_gen: now.build_gen, ..prev };
            if prev_ignoring_build == now { return false; }
        }
        true
    }
}
