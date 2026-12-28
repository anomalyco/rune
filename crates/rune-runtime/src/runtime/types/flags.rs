//! Bit-packed boolean and small-enum flags on [`super::Node`].
//!
//! Packs single-byte booleans and tiny enums into one `u32` so `Node` stays packed at
//! 160 bytes without extra heap indirection.

use rune_motion::{Anim, Transition};

use super::RowLayout;
use crate::OptionAsAlt;
use crate::el::{Flow, Pin};

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
#[doc(hidden)] pub struct NodeFlags(#[doc(hidden)] pub u32);

impl NodeFlags {
    const IN_ROW_SHIFT: u32 = 0;
    const IN_ROW_MASK: u32 = 0b11 << Self::IN_ROW_SHIFT;

    #[doc(hidden)] pub const WIDTH_LEADS: u32 = 1 << 2;
    #[doc(hidden)] pub const INSTANT_CHANGES: u32 = 1 << 3;
    #[doc(hidden)] pub const ANIMATED_CHANGES: u32 = 1 << 4;
    #[doc(hidden)] pub const INSTANT_ENTRANCES: u32 = 1 << 5;
    #[doc(hidden)] pub const STREAMING: u32 = 1 << 6;
    #[doc(hidden)] pub const WHOLE: u32 = 1 << 7;
    #[doc(hidden)] pub const DIRECTED: u32 = 1 << 8;
    const PIN_PHYSICAL: u32 = 1 << 9;
    #[doc(hidden)] pub const SCALE_TRACK: u32 = 1 << 10;
    #[doc(hidden)] pub const GROUP_FADE: u32 = 1 << 11;
    #[doc(hidden)] pub const VIRTUAL_MOUNT: u32 = 1 << 12;
    #[doc(hidden)] pub const VIRTUAL_LIST: u32 = 1 << 13;
    #[doc(hidden)] pub const VIRTUAL_ITEMS: u32 = 1 << 14;
    #[doc(hidden)] pub const SELECTION_GROUP: u32 = 1 << 15;
    /// Inside an `El::hidden(true)` subtree (this element or an ancestor).
    #[doc(hidden)] pub const HIDDEN: u32 = 1 << 16;
    /// Inside an `El::inert` subtree (this element or an ancestor, including hidden subtrees).
    #[doc(hidden)] pub const INERT: u32 = 1 << 17;
    /// Resolved layout direction is `Flow::Rtl` when set (`Flow::Ltr` when clear).
    const FLOW_RTL: u32 = 1 << 18;
    /// Interior descendant of an offscreen definite-height scroll row whose inner layout and text
    /// shaping are deferred until the row enters its scroll viewport's active window.
    #[doc(hidden)] pub const DEFERRED_OFFSCREEN: u32 = 1 << 19;

    #[doc(hidden)] pub const IME_CURSOR: u32 = 1 << 20;

    const OPT_ALT_SHIFT: u32 = 21;
    const OPT_ALT_MASK: u32 = 0b11 << Self::OPT_ALT_SHIFT;

    /// Inside an `El::selection_enabled(false)` subtree (unless a descendant
    /// `El::selection_enabled(true)` reopens selection): its texts don't select.
    #[doc(hidden)] pub const SELECTION_OFF: u32 = 1 << 23;
    /// Inside an enclosing `.whole_rows()` column without crossing an overlay, portal, or scrollport.
    #[doc(hidden)] pub const IN_WHOLE_ROWS: u32 = 1 << 24;

    #[doc(hidden)] pub const IN_FLOW: u32 = 1 << 25;
    #[doc(hidden)] pub const COLLAPSING: u32 = 1 << 26;
    /// Plain static `Mount::Initial` node represented implicitly without a `Scene` slot (`EG2-PR10b-2`).
    #[doc(hidden)] pub const IMPLICIT_STATIC: u32 = 1 << 27;
    /// Flattened by the last commit rather than reused from a memo/virtual-list cache.
    #[doc(hidden)] pub const REBUILT: u32 = 1 << 28;
    /// Subset of `REBUILT` whose paint epoch changed after `preserve_unchanged_epochs`.
    #[doc(hidden)] pub const REPAINTED: u32 = 1 << 29;
    /// Inside an `El::freeze_while_selected(true)` subtree no `false` opts out of.
    #[doc(hidden)] pub const FREEZE_WHILE_SELECTED: u32 = 1 << 30;
    /// Inside an `El::secure()` element or ancestor subtree.
    #[doc(hidden)] pub const IN_SECURE: u32 = 1 << 31;

    const COMMIT_MARKS: u32 = Self::REBUILT | Self::REPAINTED;
    #[doc(hidden)] pub const EPOCH_IGNORE: u32 = Self::COMMIT_MARKS | Self::VIRTUAL_MOUNT | Self::IMPLICIT_STATIC;

    #[inline(always)]
    #[doc(hidden)] pub const fn has(self, bit: u32) -> bool {
        self.0 & bit != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set(&mut self, bit: u32, on: bool) {
        if on {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn epoch_bits(self) -> u32 {
        self.0 & !Self::EPOCH_IGNORE
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn same_for_epoch(self, other: Self) -> bool {
        self.epoch_bits() == other.epoch_bits()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn clear_commit_marks(&mut self) {
        self.0 &= !Self::COMMIT_MARKS;
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn in_row(self) -> RowLayout {
        match (self.0 & Self::IN_ROW_MASK) >> Self::IN_ROW_SHIFT {
            1 => RowLayout::Snaps,
            2 => RowLayout::Horizontal,
            _ => RowLayout::Free,
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_in_row(&mut self, row: RowLayout) {
        let bits = match row {
            RowLayout::Free => 0,
            RowLayout::Snaps => 1,
            RowLayout::Horizontal => 2,
        };
        self.0 = (self.0 & !Self::IN_ROW_MASK) | (bits << Self::IN_ROW_SHIFT);
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn pin(self) -> Pin {
        if self.has(Self::PIN_PHYSICAL) { Pin::Physical } else { Pin::Flowing }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_pin(&mut self, pin: Pin) {
        self.set(Self::PIN_PHYSICAL, matches!(pin, Pin::Physical));
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn flow(self) -> Flow {
        if self.has(Self::FLOW_RTL) { Flow::Rtl } else { Flow::Ltr }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_flow(&mut self, flow: Flow) {
        self.set(Self::FLOW_RTL, matches!(flow, Flow::Rtl));
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn ime_option_as_alt(self) -> OptionAsAlt {
        match (self.0 & Self::OPT_ALT_MASK) >> Self::OPT_ALT_SHIFT {
            1 => OptionAsAlt::Left,
            2 => OptionAsAlt::Right,
            3 => OptionAsAlt::Both,
            _ => OptionAsAlt::None,
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_ime_option_as_alt(&mut self, mode: OptionAsAlt) {
        let bits = match mode {
            OptionAsAlt::None => 0,
            OptionAsAlt::Left => 1,
            OptionAsAlt::Right => 2,
            OptionAsAlt::Both => 3,
        };
        self.0 = (self.0 & !Self::OPT_ALT_MASK) | (bits << Self::OPT_ALT_SHIFT);
    }
}

/// Bit-packed layout-axis metadata (bits `0..=1`), inline zero-argument [`Transition`] preset tag
/// (bits `2..=3`), and inline [`Anim::INSTANT`] `frame_motion` / `opacity_motion` flags (bits
/// `4..=5`) captured at flatten time so retired nodes never dereference unmounted Taffy slots and
/// common presets allocate `0 B` of `NodeExtra` / `NodeCold` / `NodeRare`.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
#[doc(hidden)] pub struct NodeLayoutFlags(u8);

impl NodeLayoutFlags {
    #[doc(hidden)] pub const STACKS_VERTICALLY: u8 = 1 << 0;
    #[doc(hidden)] pub const STACKS_FORWARD_VERTICALLY: u8 = 1 << 1;
    const TRANSITION_SHIFT: u8 = 2;
    const TRANSITION_MASK: u8 = 0b11 << Self::TRANSITION_SHIFT;
    #[doc(hidden)] pub const TRANSITION_COLD: u8 = 0;
    #[doc(hidden)] pub const TRANSITION_NONE: u8 = 1;
    #[doc(hidden)] pub const TRANSITION_IDENTITY: u8 = 2;
    #[doc(hidden)] pub const TRANSITION_OPACITY: u8 = 3;
    #[doc(hidden)] pub const INSTANT_FRAME_MOTION: u8 = 1 << 4;
    #[doc(hidden)] pub const INSTANT_OPACITY_MOTION: u8 = 1 << 5;
    /// Off-screen text node whose `TextLayout` was released at idle rest while keeping its
    /// committed `BoxLayout` geometry intact; cleared whenever `set_text_layout` or
    /// `set_deferred_offscreen(true)` runs.
    #[doc(hidden)] pub const LAYOUT_RELEASED: u8 = 1 << 6;
    /// Cached proof that this committed plain node's `TextSpec::content` contains no hard line
    /// break bytes. Cleared on any mutable `Node` text access or deferred patch replacement.
    #[doc(hidden)] pub const TEXT_NO_HARD_BREAK: u8 = 1 << 7;
    const INLINE_MOTION_MASK: u8 = Self::INSTANT_FRAME_MOTION | Self::INSTANT_OPACITY_MOTION;
    const INLINE_COLD_MASK: u8 = Self::TRANSITION_MASK | Self::INLINE_MOTION_MASK;
    const EPOCH_IGNORE: u8 = Self::LAYOUT_RELEASED | Self::TEXT_NO_HARD_BREAK;

    #[inline(always)]
    #[doc(hidden)] pub fn from_style(style: &rune_layout::CompactStyle) -> Self {
        let bits = match style.display() {
            rune_layout::prelude::Display::Flex => match style.flex_direction() {
                rune_layout::prelude::FlexDirection::Column => {
                    Self::STACKS_VERTICALLY | Self::STACKS_FORWARD_VERTICALLY
                }
                rune_layout::prelude::FlexDirection::ColumnReverse => Self::STACKS_VERTICALLY,
                _ => 0,
            },
            rune_layout::prelude::Display::Block => {
                Self::STACKS_VERTICALLY | Self::STACKS_FORWARD_VERTICALLY
            }
            _ => 0,
        };
        Self(bits)
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn stacks_vertically(self) -> bool {
        self.0 & Self::STACKS_VERTICALLY != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn stacks_forward_vertically(self) -> bool {
        self.0 & Self::STACKS_FORWARD_VERTICALLY != 0
    }

    /// Encodes a zero-argument [`Transition`] preset into its 2-bit inline tag using bit-exact
    /// equality (so signed zero and `NaN` stay custom), or [`Self::TRANSITION_COLD`] otherwise.
    #[inline]
    #[doc(hidden)] pub fn encode_transition(t: &Transition) -> u8 {
        match crate::el::ElColdSlot::transition_preset_tag(t) {
            1 => Self::TRANSITION_NONE,
            2 => Self::TRANSITION_IDENTITY,
            3 => Self::TRANSITION_OPACITY,
            _ => Self::TRANSITION_COLD,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn is_inline_transition(t: &Transition) -> bool {
        Self::encode_transition(t) != Self::TRANSITION_COLD
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn with_transition_tag(self, tag: u8) -> Self {
        Self((self.0 & !Self::TRANSITION_MASK) | ((tag & 0b11) << Self::TRANSITION_SHIFT))
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn without_transition(self) -> Self {
        Self(self.0 & !Self::TRANSITION_MASK)
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn has_inline_transition(self) -> bool {
        (self.0 & Self::TRANSITION_MASK) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub fn inline_transition(self) -> Option<Transition> {
        match (self.0 & Self::TRANSITION_MASK) >> Self::TRANSITION_SHIFT {
            Self::TRANSITION_NONE => Some(Transition::none()),
            Self::TRANSITION_IDENTITY => Some(Transition::identity()),
            Self::TRANSITION_OPACITY => Some(Transition::opacity()),
            _ => None,
        }
    }

    /// Returns `true` when `a` is bit-identical to [`Anim::INSTANT`] and can be stored inline.
    #[inline]
    #[doc(hidden)] pub const fn is_inline_instant_anim(a: &Anim) -> bool {
        crate::el::ElColdSlot::anim_eq_instant_bits(a)
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn with_inline_motion(self, instant_frame: bool, instant_opacity: bool) -> Self {
        let bits = if instant_frame { Self::INSTANT_FRAME_MOTION } else { 0 }
            | if instant_opacity { Self::INSTANT_OPACITY_MOTION } else { 0 };
        Self((self.0 & !Self::INLINE_MOTION_MASK) | bits)
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn with_inline_cold_bits(self, bits: u8) -> Self {
        Self((self.0 & !Self::INLINE_COLD_MASK) | (bits & Self::INLINE_COLD_MASK))
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn without_inline_cold(self) -> Self {
        Self(self.0 & !Self::INLINE_COLD_MASK)
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn inline_cold_bits(self) -> u8 {
        self.0 & Self::INLINE_COLD_MASK
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn has_inline_cold(self) -> bool {
        (self.0 & Self::INLINE_COLD_MASK) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn has_inline_frame_motion(self) -> bool {
        (self.0 & Self::INSTANT_FRAME_MOTION) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn has_inline_opacity_motion(self) -> bool {
        (self.0 & Self::INSTANT_OPACITY_MOTION) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn inline_frame_motion(self) -> Option<Anim> {
        if self.has_inline_frame_motion() { Some(Anim::INSTANT) } else { None }
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn inline_opacity_motion(self) -> Option<Anim> {
        if self.has_inline_opacity_motion() { Some(Anim::INSTANT) } else { None }
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn same_for_epoch(self, other: Self) -> bool {
        (self.0 & !Self::EPOCH_IGNORE) == (other.0 & !Self::EPOCH_IGNORE)
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn layout_released(self) -> bool {
        (self.0 & Self::LAYOUT_RELEASED) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_layout_released(&mut self, on: bool) {
        if on {
            self.0 |= Self::LAYOUT_RELEASED;
        } else {
            self.0 &= !Self::LAYOUT_RELEASED;
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn has(self, bit: u8) -> bool {
        (self.0 & bit) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn text_no_hard_break(self) -> bool {
        (self.0 & Self::TEXT_NO_HARD_BREAK) != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_text_no_hard_break(&mut self, on: bool) {
        if on { self.0 |= Self::TEXT_NO_HARD_BREAK; } else { self.0 &= !Self::TEXT_NO_HARD_BREAK; }
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn with_text_no_hard_break(self, on: bool) -> Self {
        if on { Self(self.0 | Self::TEXT_NO_HARD_BREAK) } else { Self(self.0 & !Self::TEXT_NO_HARD_BREAK) }
    }

    /// Packs instant `frame_motion` / `opacity_motion` booleans into the `INLINE_COLD_MASK` layout
    /// (with `TRANSITION_COLD == 0`) for single-mask comparison against [`Self::inline_cold_bits`].
    #[inline(always)]
    #[doc(hidden)] pub const fn encode_instant_motion(frame: bool, opacity: bool) -> u8 {
        (if frame { Self::INSTANT_FRAME_MOTION } else { 0 })
            | (if opacity { Self::INSTANT_OPACITY_MOTION } else { 0 })
    }

    /// Whether `self` carries no inline transition and its inline instant motion bits exactly
    /// match a plain or cached instant-motion-only [`crate::el::ElColdSlot`].
    #[inline(always)]
    #[doc(hidden)] pub fn plain_motion_matches(self, cold: &crate::el::ElColdSlot) -> bool {
        cold.plain_instant_motion()
            .is_some_and(|(frame, opacity)| self.inline_cold_bits() == Self::encode_instant_motion(frame, opacity))
    }
}

/// Bit-packed per-node geometry-source flags replacing `Node::inset_idx` (0 extra bytes).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
#[doc(hidden)] pub struct NodeGeomFlags(#[doc(hidden)] pub u8);

impl NodeGeomFlags {
    #[doc(hidden)] pub const EMPTY: Self = Self(0);
    #[doc(hidden)] pub const HAS_LOCAL_OVERRIDE: u8 = 1 << 0;
    #[doc(hidden)] pub const RTL_MIRRORED_PARENT: u8 = 1 << 1;
    #[doc(hidden)] pub const EXITING: u8 = 1 << 2;
    #[doc(hidden)] pub const ZERO_BOX: u8 = 1 << 3;
    #[doc(hidden)] pub const HIDDEN_BOX: u8 = 1 << 4;
    #[doc(hidden)] pub const ZERO_TARGET: u8 = 1 << 5;
    /// Forces resolved padding+border `inset` to `[0.0; 4]` (used by active `El::contents()` nodes
    /// whose union bounds live in `local_overrides` while their `LayoutStore` slot is detached).
    #[doc(hidden)] pub const ZERO_INSET: u8 = 1 << 6;
    #[doc(hidden)] pub const ZERO: Self = Self(Self::ZERO_BOX);

    const NON_RAW_SIZE_MASK: u8 =
        Self::HAS_LOCAL_OVERRIDE | Self::EXITING | Self::ZERO_BOX | Self::HIDDEN_BOX;

    #[inline(always)] #[doc(hidden)] pub const fn is_empty(self) -> bool { self.0 == 0 }
    #[inline(always)] #[doc(hidden)] pub const fn has(self, bit: u8) -> bool { self.0 & bit != 0 }
    #[inline(always)] #[doc(hidden)] pub const fn has_local_override(self) -> bool { self.0 & Self::HAS_LOCAL_OVERRIDE != 0 }
    #[inline(always)] #[doc(hidden)] pub const fn is_rtl_mirrored_parent(self) -> bool { self.0 & Self::RTL_MIRRORED_PARENT != 0 }
    #[inline(always)] #[doc(hidden)] pub const fn is_exiting(self) -> bool { self.0 & Self::EXITING != 0 }
    #[inline(always)] #[doc(hidden)] pub const fn is_zero_box(self) -> bool { self.0 & Self::ZERO_BOX != 0 }
    #[inline(always)] #[doc(hidden)] pub const fn is_hidden_box(self) -> bool { self.0 & Self::HIDDEN_BOX != 0 }
    #[inline(always)] #[doc(hidden)] pub const fn is_zero_target(self) -> bool { self.0 & Self::ZERO_TARGET != 0 }
    #[inline(always)] #[doc(hidden)] pub const fn has_non_raw_size(self) -> bool { self.0 & Self::NON_RAW_SIZE_MASK != 0 }
    #[inline(always)] #[doc(hidden)] pub fn set(&mut self, bit: u8, on: bool) {
        if on { self.0 |= bit; } else { self.0 &= !bit; }
    }
}

#[cfg(test)]
mod tests {
    use super::NodeLayoutFlags;
    use crate::cold::{Cold, SharedBox};
    use crate::el::{RoleTag, TextSpec, TextStr, Visual, VisualFlags};
    use crate::runtime::types::{Node, NodeColdSlot, NodeFlags, NodeGeomFlags, NodeId, NodeKey, NodePath, NodeTables, NodeText, ParentIdx};

    #[test]
    fn text_no_hard_break_is_epoch_ignored_and_cleared_on_text_mut() {
        assert_eq!(std::mem::size_of::<Node>(), 104);
        let base = NodeLayoutFlags::default().with_inline_motion(true, false);
        let marked = base.with_text_no_hard_break(true);
        assert!(marked.has(NodeLayoutFlags::TEXT_NO_HARD_BREAK) && marked.text_no_hard_break());
        assert!(base.same_for_epoch(marked));
        assert_eq!(marked.inline_cold_bits(), NodeLayoutFlags::encode_instant_motion(true, false));

        let mut spec = TextSpec::new(TextStr::from_static("plain"));
        spec.truncate = true;
        let mut node = Node {
            id: NodeId(1),
            path: NodePath::empty(),
            key: NodeKey::NONE,
            handlers: Cold::NONE,
            cold: NodeColdSlot::from_parts(Some(NodeText::new(SharedBox::new(spec))), Cold::NONE),
            vis: Visual::default(),
            taffy: rune_layout::SlotId(0),
            epoch: 1,
            flags: NodeFlags::default(),
            parent_idx: ParentIdx::NONE,
            role_tag: RoleTag::GROUP,
            vis_flags: VisualFlags::default(),
            hover_within_idx: NodeTables::NO_HOVER_WITHIN,
            motion_idx: NodeTables::DEFAULT_MOTION,
            geom_flags: NodeGeomFlags::ZERO,
            layout_flags: marked,
            lang_idx: NodeTables::NO_LANG,
        };
        node.text_mut().unwrap().content = TextStr::from_static("line1\nline2");
        assert!(!node.layout_flags.text_no_hard_break(), "text_mut must clear TEXT_NO_HARD_BREAK");
        assert!(base.same_for_epoch(node.layout_flags), "clearing TEXT_NO_HARD_BREAK keeps paint epoch");
    }
}
