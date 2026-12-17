//! Snapshot of pointer/focus interaction inputs used to skip redundant `update_interaction` passes.

use std::num::NonZeroU32;

const FLAG_LEFT: u32 = 1 << 0;
const FLAG_TOUCH_INPUT: u32 = 1 << 1;
const FLAG_ANY_BUTTON_DOWN: u32 = 1 << 2;
const FLAG_PRESSING: u32 = 1 << 3;
const FLAG_PRESS_INSIDE: u32 = 1 << 4;
const FLAG_SECONDARY_HELD: u32 = 1 << 5;
const FLAG_HOVER_PAUSED: u32 = 1 << 6;
const FLAG_HOLD_HELD: u32 = 1 << 7;
const FLAG_HOLD_RELEASED: u32 = 1 << 8;
const FLAG_FOCUS_KEYBOARD: u32 = 1 << 9;
const FLAG_REDUCED_MOTION: u32 = 1 << 10;
const FLAG_HAS_POS: u32 = 1 << 11;
const FLAG_HAS_CAPTURED: u32 = 1 << 12;
const FLAG_HAS_HOVER_CAPTURED: u32 = 1 << 13;
const FLAG_HAS_TINT: u32 = 1 << 14;
const FLAG_HAS_FOCUS: u32 = 1 << 15;
const FLAG_PRESS_VISUAL: u32 = 1 << 16;
const FLAG_ARMED_SPACE: u32 = 1 << 17;
/// Always set so `flags: NonZeroU32` provides a zero niche for `Option<InteractionStamp>`.
const FLAG_PRESENT: u32 = 1 << 31;

#[inline]
#[track_caller]
fn encode_modal(idx: usize) -> NonZeroU32 {
    u32::try_from(idx)
        .ok()
        .and_then(|v| v.checked_add(1))
        .and_then(NonZeroU32::new)
        .expect("active modal node index fits in NonZeroU32")
}

/// Snapshot of inputs read by `RuntimeCore::update_interaction` and `refresh_hover_for_build`,
/// keyed on `hit_geom_gen` rather than `build_gen` so non-geometry paint frames skip redundant
/// interaction passes in both `frame_step` and `finish_paint_frame`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct InteractionStamp {
    hit_geom_gen: u64,
    commits: u64,
    nodes_gen: u64,
    captured_hash: u64,
    hover_captured_hash: u64,
    tint_hash: u64,
    hover_hash: u64,
    focus_hash: u64,
    pos: (u32, u32),
    modal: Option<NonZeroU32>,
    flags: NonZeroU32,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<InteractionStamp>() == 80);
    assert!(std::mem::size_of::<Option<InteractionStamp>>() == 80);
};

impl InteractionStamp {
    #[inline]
    const fn flag(self, bit: u32) -> bool {
        (self.flags.get() & bit) != 0
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn captured_hash(&self) -> Option<u64> {
        self.flag(FLAG_HAS_CAPTURED).then_some(self.captured_hash)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn hover_captured_hash(&self) -> Option<u64> {
        self.flag(FLAG_HAS_HOVER_CAPTURED)
            .then_some(self.hover_captured_hash)
    }
}

impl crate::runtime::RuntimeCore {
    #[doc(hidden)] pub fn interaction_stamp(&self) -> InteractionStamp {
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
        if let Some(t) = self.pointer.text_hover.active.as_deref() {
            true.hash(&mut hh);
            t.path.hash(&mut hh);
            t.node_id.0.hash(&mut hh);
            t.offset.hash(&mut hh);
        } else {
            false.hash(&mut hh);
        }
        self.kbd.armed_space.node().map(|id| id.0).hash(&mut hh);
        let focus_keyboard = self.kbd.focus.keyboard();
        let pos_opt = self.pointer.pos.map(|(x, y)| (x.to_bits(), y.to_bits()));
        let captured_opt = hash_opt(self.pointer.captured_path());
        let hover_captured_opt = hash_opt(self.hover_captured_path());
        let tint_opt = hash_opt(self.pointer.tint_path());
        let focus_opt = focus_keyboard
            .then(|| hash_opt(self.kbd.focus.path()))
            .flatten();

        let mut bits = FLAG_PRESENT;
        if self.pointer.left() {
            bits |= FLAG_LEFT;
        }
        if self.pointer.is_touch_input() || self.pointer.is_touch_coasting() {
            bits |= FLAG_TOUCH_INPUT;
        }
        if self.pointer.any_button_down() {
            bits |= FLAG_ANY_BUTTON_DOWN;
        }
        if self.pointer.pressing() {
            bits |= FLAG_PRESSING;
        }
        if self.pointer.press_inside() {
            bits |= FLAG_PRESS_INSIDE;
        }
        if self.pointer.press_visual_active() {
            bits |= FLAG_PRESS_VISUAL;
        }
        if self.pointer.secondary_held() {
            bits |= FLAG_SECONDARY_HELD;
        }
        if self.pointer.hover_paused {
            bits |= FLAG_HOVER_PAUSED;
        }
        if self.pointer.hover_hold.held() {
            bits |= FLAG_HOLD_HELD;
        }
        if self.pointer.hover_hold.released() {
            bits |= FLAG_HOLD_RELEASED;
        }
        if focus_keyboard {
            bits |= FLAG_FOCUS_KEYBOARD;
        }
        if self.reduced_motion {
            bits |= FLAG_REDUCED_MOTION;
        }
        if pos_opt.is_some() {
            bits |= FLAG_HAS_POS;
        }
        if captured_opt.is_some() {
            bits |= FLAG_HAS_CAPTURED;
        }
        if hover_captured_opt.is_some() {
            bits |= FLAG_HAS_HOVER_CAPTURED;
        }
        if tint_opt.is_some() {
            bits |= FLAG_HAS_TINT;
        }
        if focus_opt.is_some() {
            bits |= FLAG_HAS_FOCUS;
        }
        if self.kbd.armed_space.is_held() {
            bits |= FLAG_ARMED_SPACE;
        }

        InteractionStamp {
            hit_geom_gen: self.tree.hit_geom_gen,
            commits: self.commit.commits,
            nodes_gen: self.tree.nodes_gen(),
            captured_hash: captured_opt.unwrap_or(0),
            hover_captured_hash: hover_captured_opt.unwrap_or(0),
            tint_hash: tint_opt.unwrap_or(0),
            hover_hash: hh.finish(),
            focus_hash: focus_opt.unwrap_or(0),
            pos: pos_opt.unwrap_or((0, 0)),
            modal: self.active_modal().map(encode_modal),
            flags: NonZeroU32::new(bits).expect("FLAG_PRESENT keeps flags non-zero"),
        }
    }

    /// True when `frame_step`'s pre-build `update_interaction` could observe any changed input.
    #[doc(hidden)] pub fn needs_frame_interaction(&self) -> bool {
        if !self.tree.built_matches() {
            return false;
        }
        if self.pointer.hover_dirty {
            return true;
        }
        let Some(prev) = self.pointer.last_interaction else {
            return true;
        };
        let now = self.interaction_stamp();
        if prev == now {
            return now.flag(FLAG_HOLD_HELD) && !self.layout_moving();
        }
        if !now.flag(FLAG_HAS_POS)
            && !now.flag(FLAG_FOCUS_KEYBOARD)
            && !now.flag(FLAG_ARMED_SPACE)
            && !self.pointer.captured()
            && self.pointer.active_tracks_empty()
        {
            let prev_ignoring_geom = InteractionStamp {
                hit_geom_gen: now.hit_geom_gen,
                ..prev
            };
            if prev_ignoring_geom == now {
                return false;
            }
        }
        true
    }

    /// True when `finish_paint_frame` must run `refresh_hover_for_build` / `update_interaction`
    /// even though `update_hit_geom_gens` saw unchanged hit/hover geometry on the same built tree.
    #[doc(hidden)] pub fn needs_build_interaction(&self) -> bool {
        if self.pointer.hover_dirty || self.pointer.hover_delays.waiting() {
            return true;
        }
        let Some(prev) = self.pointer.last_interaction else {
            return true;
        };
        let now = self.interaction_stamp();
        if prev != now {
            return true;
        }
        (now.flag(FLAG_HOLD_HELD) || now.flag(FLAG_HOLD_RELEASED)) && !self.layout_moving()
    }
}
