//! Element flags (`ElFlags`), one-byte role tag (`RoleTag`), and virtual-flat reuse marker.

use super::ElCold;
use crate::el::WindowDrag;

/// Per-list flattened-slice reuse state for a `virtual_rows` list inside a kept `region`.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum VirtualFlat {
    #[default]
    None,
    /// Record this list's flattened node slice under its `RowSource::id`.
    Record(std::num::NonZeroU64),
    /// Reuse the flattened node slice recorded under its `RowSource::id`.
    Reuse(std::num::NonZeroU64),
}

/// An element's booleans and small enums, one bit (or two) each.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ElFlags(u16);

impl ElFlags {
    /// This element or anything under it uses `virtualize` or `virtual_rows`.
    pub(crate) const HAS_VIRTUAL: u16 = 1;
    /// This element or a descendant carries an inline [`El::portal`](crate::El::portal) attachment.
    pub(crate) const HAS_PORTAL: u16 = 1 << 1;
    pub(crate) const ANIMATE_LAYOUT: u16 = 1 << 2;
    pub(crate) const INSTANT_CHANGES: u16 = 1 << 3;
    pub(crate) const VIRTUAL_MOUNT: u16 = 1 << 4;
    pub(crate) const STREAMING: u16 = 1 << 5;
    pub(crate) const WHOLE: u16 = 1 << 6;
    /// `El::ime_cursor`.
    pub(crate) const IME_CURSOR: u16 = 1 << 7;
    pub(crate) const SELECTION_GROUP: u16 = 1 << 8;
    pub(crate) const INERT: u16 = 1 << 9;
    /// The memo placeholder was expanded or given extra children: it shares its cached
    /// children still, but is no longer the cached subtree itself.
    pub(crate) const MEMO_EXTENDED: u16 = 1 << 10;
    const DRAG_SHIFT: u16 = 11;
    const DRAG_MASK: u16 = 0b11 << Self::DRAG_SHIFT;
    /// `El::dir`: none (its parent's), `Ltr`, `Rtl` or `Auto`.
    const DIR_SHIFT: u16 = 13;
    const DIR_MASK: u16 = 0b11 << Self::DIR_SHIFT;
    /// This element or an unexpanded descendant mounts a [`RetainedRegion`](crate::RetainedRegion)
    /// (excluding inline [`El::portal`](crate::El::portal) attachments, which expand when portals relocate).
    pub(crate) const HAS_RETAINED: u16 = 1 << 15;
    const PROPAGATED: u16 = Self::HAS_VIRTUAL | Self::HAS_PORTAL | Self::HAS_RETAINED;

    #[inline(always)]
    pub(crate) fn dir(self) -> Option<crate::Direction> {
        match (self.0 & Self::DIR_MASK) >> Self::DIR_SHIFT {
            1 => Some(crate::Direction::Ltr),
            2 => Some(crate::Direction::Rtl),
            3 => Some(crate::Direction::Auto),
            _ => None,
        }
    }

    #[inline(always)]
    pub(crate) fn set_dir(&mut self, dir: crate::Direction) {
        let bits = match dir {
            crate::Direction::Ltr => 1,
            crate::Direction::Rtl => 2,
            crate::Direction::Auto => 3,
        };
        self.0 = (self.0 & !Self::DIR_MASK) | (bits << Self::DIR_SHIFT);
    }

    #[inline(always)]
    pub(crate) fn has(self, bit: u16) -> bool {
        self.0 & bit != 0
    }

    #[inline(always)]
    pub(crate) fn set(&mut self, bit: u16, on: bool) {
        if on { self.0 |= bit } else { self.0 &= !bit }
    }

    /// Copies bottom-up subtree markers (`HAS_VIRTUAL`, `HAS_PORTAL`, `HAS_RETAINED`) from a child.
    #[inline(always)]
    pub(crate) fn propagate_from(&mut self, child: ElFlags) {
        self.0 |= child.0 & Self::PROPAGATED;
    }

    #[inline(always)]
    pub(crate) fn window_drag_raw(self) -> u16 {
        (self.0 & Self::DRAG_MASK) >> Self::DRAG_SHIFT
    }

    #[inline(always)]
    pub(crate) fn set_window_drag(&mut self, drag: WindowDrag) {
        let bits = match drag {
            WindowDrag::None => 0,
            WindowDrag::Drag => 1,
            WindowDrag::NoDrag => 2,
            WindowDrag::DragOnly | WindowDrag::Resize(_) => 3,
        };
        self.0 = (self.0 & !Self::DRAG_MASK) | (bits << Self::DRAG_SHIFT);
    }
}

/// An element's accessible role as an index into [`crate::a11y::roles::ROLES`];
/// `CUSTOM` reads `ElCold::role`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct RoleTag(u8);

impl RoleTag {
    const fn known(role: &str) -> RoleTag {
        match crate::a11y::roles::index(role) {
            Some(i) => RoleTag(i),
            None => panic!("unknown RoleTag constant"),
        }
    }

    pub(crate) const GROUP: RoleTag = RoleTag::known("group");
    pub(crate) const TEXT: RoleTag = RoleTag::known("text");
    pub(crate) const BUTTON: RoleTag = RoleTag::known("button");
    pub(crate) const ICON: RoleTag = RoleTag::known("icon");
    pub(crate) const IMAGE: RoleTag = RoleTag::known("image");
    pub(crate) const TEXTBOX: RoleTag = RoleTag::known("textbox");
    pub(crate) const SLIDER: RoleTag = RoleTag::known("slider");
    /// Explicit `.role("group")` packed in `RoleTag` so calling `.role("group")` allocates
    /// neither `ElCold` nor `NodeCold` while remaining distinct from a default layout container.
    pub(crate) const EXPLICIT_GROUP: RoleTag = RoleTag(u8::MAX - 1);
    pub(crate) const CUSTOM: RoleTag = RoleTag(u8::MAX);

    /// Whether this tag represents an explicit `.role("group")`.
    #[inline(always)]
    pub(crate) const fn is_explicit_group(self) -> bool {
        self.0 == Self::EXPLICIT_GROUP.0
    }

    /// Whether this tag is either the default layout `"group"` or an explicit `.role("group")`.
    #[inline(always)]
    pub(crate) const fn is_group(self) -> bool {
        self.0 == Self::GROUP.0 || self.0 == Self::EXPLICIT_GROUP.0
    }

    /// The tag for `role`, or `None` when it isn't in the canonical role table.
    #[inline]
    pub(crate) const fn of(role: &str) -> Option<RoleTag> {
        match crate::a11y::roles::index(role) {
            Some(i) => Some(RoleTag(i)),
            None => None,
        }
    }

    /// The role's name; `CUSTOM` has none of its own.
    #[inline(always)]
    pub(crate) fn name(self) -> Option<&'static str> {
        if self.0 == Self::EXPLICIT_GROUP.0 {
            return Some("group");
        }
        crate::a11y::roles::ROLES.get(self.0 as usize).map(|r| r.name)
    }
}

const _: () = assert!(crate::a11y::roles::ROLES.len() < RoleTag::EXPLICIT_GROUP.0 as usize);

impl crate::El {
    /// Whether `.role("group")` was called explicitly on this element.
    #[inline(always)]
    pub(crate) fn explicit_group(&self) -> bool {
        self.role.is_explicit_group()
    }

    /// The accessible role, as [`role`](crate::El::role) set it.
    #[inline]
    pub(crate) fn role_name(&self) -> &'static str {
        self.role.name().unwrap_or(self.cold.role)
    }

    #[inline]
    pub(crate) fn set_role_name(&mut self, role: &'static str) {
        match RoleTag::of(role) {
            Some(tag) => self.role = tag,
            None => {
                self.role = RoleTag::CUSTOM;
                self.cold_mut().role = role;
            }
        }
    }

    /// What a press on this element does to its window (`window_drag`, `window_drag_only`,
    /// `no_window_drag`, `window_resize`), reading `cold` only when the cold drag tag is set.
    #[inline(always)]
    pub(crate) fn window_drag_mode(&self) -> WindowDrag {
        match self.flags.window_drag_raw() {
            1 => WindowDrag::Drag,
            2 => WindowDrag::NoDrag,
            3 => self.cold.window_drag_cold,
            _ => WindowDrag::None,
        }
    }

    /// The rarely set fields, for writing: the first write allocates them.
    #[inline]
    pub(crate) fn cold_mut(&mut self) -> &mut ElCold {
        &mut self.cold
    }
}
