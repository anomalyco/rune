//! Element flags (`ElFlags`), one-byte role tag (`RoleTag`), and virtual-flat reuse marker.

use super::ElCold;
use crate::el::WindowDrag;

/// Per-list flattened-slice reuse state for a `virtual_rows` list inside a kept `region`.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum VirtualFlat {
    #[default]
    None,
    /// Record this list's flattened node slice under its `RowSource::id`.
    Record(std::num::NonZeroU64),
    /// Reuse the flattened node slice recorded under its `RowSource::id`.
    Reuse(std::num::NonZeroU64),
}

/// An element's booleans and small enums, one bit (or two) each.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ElFlags(u16);

impl ElFlags {
    /// This element or anything under it uses `virtualize` or `virtual_rows`.
    #[doc(hidden)] pub const HAS_VIRTUAL: u16 = 1;
    /// This element or a descendant carries an inline [`El::portal`](crate::El::portal) attachment.
    #[doc(hidden)] pub const HAS_PORTAL: u16 = 1 << 1;
    pub const ANIMATE_LAYOUT: u16 = 1 << 2;
    #[doc(hidden)] pub const INSTANT_CHANGES: u16 = 1 << 3;
    pub const VIRTUAL_MOUNT: u16 = 1 << 4;
    #[doc(hidden)] pub const STREAMING: u16 = 1 << 5;
    pub const WHOLE: u16 = 1 << 6;
    /// `El::ime_cursor`.
    #[doc(hidden)] pub const IME_CURSOR: u16 = 1 << 7;
    pub const SELECTION_GROUP: u16 = 1 << 8;
    #[doc(hidden)] pub const INERT: u16 = 1 << 9;
    /// The memo placeholder was expanded or given extra children: it shares its cached
    /// children still, but is no longer the cached subtree itself.
    #[doc(hidden)] pub const MEMO_EXTENDED: u16 = 1 << 10;
    const DRAG_SHIFT: u16 = 11;
    const DRAG_MASK: u16 = 0b11 << Self::DRAG_SHIFT;
    /// `El::dir`: none (its parent's), `Ltr`, `Rtl` or `Auto`.
    const DIR_SHIFT: u16 = 13;
    const DIR_MASK: u16 = 0b11 << Self::DIR_SHIFT;
    /// This element or an unexpanded descendant mounts a [`RetainedRegion`](crate::RetainedRegion)
    /// (excluding inline [`El::portal`](crate::El::portal) attachments, which expand when portals relocate).
    #[doc(hidden)] pub const HAS_RETAINED: u16 = 1 << 15;
    const PROPAGATED: u16 = Self::HAS_VIRTUAL | Self::HAS_PORTAL | Self::HAS_RETAINED;

    #[inline(always)]
    #[doc(hidden)] pub fn dir(self) -> Option<crate::Direction> {
        match (self.0 & Self::DIR_MASK) >> Self::DIR_SHIFT {
            1 => Some(crate::Direction::Ltr),
            2 => Some(crate::Direction::Rtl),
            3 => Some(crate::Direction::Auto),
            _ => None,
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_dir(&mut self, dir: crate::Direction) {
        let bits = match dir {
            crate::Direction::Ltr => 1,
            crate::Direction::Rtl => 2,
            crate::Direction::Auto => 3,
        };
        self.0 = (self.0 & !Self::DIR_MASK) | (bits << Self::DIR_SHIFT);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has(self, bit: u16) -> bool {
        self.0 & bit != 0
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set(&mut self, bit: u16, on: bool) {
        if on { self.0 |= bit } else { self.0 &= !bit }
    }

    /// Copies bottom-up subtree markers (`HAS_VIRTUAL`, `HAS_PORTAL`, `HAS_RETAINED`) from a child.
    #[inline(always)]
    #[doc(hidden)] pub fn propagate_from(&mut self, child: ElFlags) {
        self.0 |= child.0 & Self::PROPAGATED;
    }

    #[inline(always)]
    #[doc(hidden)] pub fn window_drag_raw(self) -> u16 {
        (self.0 & Self::DRAG_MASK) >> Self::DRAG_SHIFT
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_window_drag(&mut self, drag: WindowDrag) {
        let bits = match drag {
            WindowDrag::None => 0,
            WindowDrag::Drag => 1,
            WindowDrag::NoDrag => 2,
            WindowDrag::DragOnly | WindowDrag::Thresholded | WindowDrag::Resize(_) => 3,
        };
        self.0 = (self.0 & !Self::DRAG_MASK) | (bits << Self::DRAG_SHIFT);
    }
}

/// An element's accessible role as an index into [`crate::a11y::roles::ROLES`];
/// `CUSTOM` reads `ElCold::role`.
#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub struct RoleTag(u8);

impl RoleTag {
    const fn known(role: &str) -> RoleTag {
        match crate::a11y::roles::index(role) {
            Some(i) => RoleTag(i),
            None => panic!("unknown RoleTag constant"),
        }
    }

    #[doc(hidden)] pub const GROUP: RoleTag = RoleTag::known("group");
    pub const TEXT: RoleTag = RoleTag::known("text");
    #[doc(hidden)] pub const BUTTON: RoleTag = RoleTag::known("button");
    pub const ICON: RoleTag = RoleTag::known("icon");
    #[doc(hidden)] pub const IMAGE: RoleTag = RoleTag::known("image");
    pub const TEXTBOX: RoleTag = RoleTag::known("textbox");
    #[doc(hidden)] pub const SLIDER: RoleTag = RoleTag::known("slider");
    /// Explicit `.role("group")` packed in `RoleTag` so calling `.role("group")` allocates
    /// neither `ElCold` nor `NodeCold` while remaining distinct from a default layout container.
    #[doc(hidden)] pub const EXPLICIT_GROUP: RoleTag = RoleTag(u8::MAX - 1);
    pub const CUSTOM: RoleTag = RoleTag(u8::MAX);

    /// Whether this tag represents an explicit `.role("group")`.
    #[inline(always)]
    #[doc(hidden)] pub const fn is_explicit_group(self) -> bool {
        self.0 == Self::EXPLICIT_GROUP.0
    }

    /// Whether this tag is either the default layout `"group"` or an explicit `.role("group")`.
    #[inline(always)]
    #[doc(hidden)] pub const fn is_group(self) -> bool {
        self.0 == Self::GROUP.0 || self.0 == Self::EXPLICIT_GROUP.0
    }

    /// The tag for `role`, or `None` when it isn't in the canonical role table.
    #[inline]
    #[doc(hidden)] pub const fn of(role: &str) -> Option<RoleTag> {
        match crate::a11y::roles::index(role) {
            Some(i) => Some(RoleTag(i)),
            None => None,
        }
    }

    /// The role's name; `CUSTOM` has none of its own.
    #[inline(always)]
    #[doc(hidden)] pub fn name(self) -> Option<&'static str> {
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
    #[doc(hidden)] pub fn explicit_group(&self) -> bool {
        self.role.is_explicit_group()
    }

    /// The accessible role, as [`role`](crate::El::role) set it.
    #[inline]
    #[doc(hidden)] pub fn role_name(&self) -> &'static str {
        self.role.name().unwrap_or(self.cold.role)
    }

    #[inline]
    #[doc(hidden)] pub fn set_role_name(&mut self, role: &'static str) {
        match RoleTag::of(role) {
            Some(tag) => self.role = tag,
            None => {
                self.role = RoleTag::CUSTOM;
                if self.cold.role != role {
                    self.cold_mut().role = role;
                }
            }
        }
    }

    /// What a press on this element does to its window (`window_drag`, `window_drag_only`,
    /// `window_drag_thresholded`, `no_window_drag`, `window_resize`), reading `cold` only when the cold drag tag is set.
    #[inline(always)]
    #[doc(hidden)] pub fn window_drag_mode(&self) -> WindowDrag {
        match self.flags.window_drag_raw() {
            1 => WindowDrag::Drag,
            2 => WindowDrag::NoDrag,
            3 => self.cold.window_drag_cold,
            _ => WindowDrag::None,
        }
    }

    /// The rarely set fields, for writing: the first write allocates them.
    #[inline]
    #[doc(hidden)] pub fn cold_mut(&mut self) -> &mut ElCold {
        &mut self.cold
    }
}
