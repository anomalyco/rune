//! Value types, descriptors, and builder objects for [`PopupHost`](super::PopupHost).

use std::fmt;
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign};

#[doc(hidden)] pub mod outcomes;

pub use outcomes::{
    PopupDismissReason, PopupFallbackReason, PopupHandle, PopupNotification, PopupOutcome,
};

use super::placement::PopupPlacement;

/// Maximum nesting depth for parent-to-child popup chains (root popup is depth `0`).
pub const MAX_POPUP_DEPTH: usize = 16;

/// Maximum number of live popups tracked simultaneously by a single [`PopupHost`](super::PopupHost).
pub const MAX_POPUPS_PER_HOST: usize = 32;

/// Maximum buffered [`PopupNotification`] entries held by a single [`PopupHost`](super::PopupHost).
pub const MAX_NOTIFICATIONS_PER_HOST: usize = 256;

/// Maximum symmetric logical shadow-inset margin (in points) permitted on a [`PopupSpec`].
pub const MAX_POPUP_SHADOW_INSETS: f32 = 128.0;

/// Sanitizes a logical shadow-inset margin: non-finite or non-positive values clamp to `0.0`,
/// and positive values clamp to [`MAX_POPUP_SHADOW_INSETS`].
#[doc(hidden)] pub fn sanitize_shadow_insets(pts: f32) -> f32 {
    if pts.is_finite() && pts > 0.0 {
        pts.min(MAX_POPUP_SHADOW_INSETS)
    } else {
        0.0
    }
}

/// Unique opaque identifier for a popup opened through a [`PopupHost`](super::PopupHost).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PopupId(u64);

impl PopupId {
    /// Creates a [`PopupId`] from a non-zero raw integer identifier.
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the underlying integer identifier.
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for PopupId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "popup-{}", self.0)
    }
}

/// Rectangle in parent-surface logical points used for popup anchors, configured geometry, and
/// usable work-area bounds.
///
/// For a root window, these are window points measured from the top-left of the window surface,
/// including any Rune-drawn client-side title bar (matching `Tx::read_layout` and
/// `Tx::read_presented`, not root-view `.absolute(x, y)`). See [`PopupPlacement`] for details.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PopupAnchorRect {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl PopupAnchorRect {
    /// Creates a rectangle at `(x, y)` with `(width, height)` in logical points.
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Creates a zero-sized point anchor at `(x, y)` in logical points.
    pub const fn from_point(x: f32, y: f32) -> Self {
        Self {
            x,
            y,
            width: 0.0,
            height: 0.0,
        }
    }

    /// Creates a rectangle from `[x, y, width, height]`.
    pub const fn from_array([x, y, width, height]: [f32; 4]) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Returns `[x, y, width, height]` in logical points.
    pub const fn to_array(self) -> [f32; 4] {
        [self.x, self.y, self.width, self.height]
    }

    pub const fn x(self) -> f32 {
        self.x
    }

    pub const fn y(self) -> f32 {
        self.y
    }

    pub const fn width(self) -> f32 {
        self.width
    }

    pub const fn height(self) -> f32 {
        self.height
    }

    pub fn right(self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub fn center_x(self) -> f32 {
        self.x + self.width * 0.5
    }

    pub fn center_y(self) -> f32 {
        self.y + self.height * 0.5
    }

    /// True when all coordinates are finite and neither `width` nor `height` is negative.
    pub fn is_valid(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width >= 0.0
            && self.height >= 0.0
    }

    /// True when [`Self::is_valid`] and both dimensions are strictly positive.
    pub fn is_non_empty(self) -> bool {
        self.is_valid() && self.width > 0.0 && self.height > 0.0
    }

    /// True when logical point `(px, py)` lies within `[x, x + width] x [y, y + height]`.
    pub fn contains(self, px: f32, py: f32) -> bool {
        if !self.is_valid() || !px.is_finite() || !py.is_finite() {
            return false;
        }
        px >= self.x && px <= self.right() && py >= self.y && py <= self.bottom()
    }
}

/// One-dimensional alignment along either the horizontal (`Start = Left`, `End = Right`) or
/// vertical (`Start = Top`, `End = Bottom`) axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub enum AxisSide {
    Start,
    Center,
    End,
}

impl AxisSide {
    #[doc(hidden)] pub const fn flip(self) -> Self {
        match self {
            Self::Start => Self::End,
            Self::Center => Self::Center,
            Self::End => Self::Start,
        }
    }
}

/// Anchor point or edge on the parent's [`PopupAnchorRect`], mirroring `xdg_positioner::anchor`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PopupAnchorEdge {
    /// Center of the anchor rectangle (`xdg_positioner.anchor.none`).
    None,
    /// Center of the top edge.
    Top,
    /// Center of the bottom edge.
    Bottom,
    /// Center of the left edge.
    Left,
    /// Center of the right edge.
    Right,
    /// Top-left corner.
    TopLeft,
    /// Bottom-left corner (default for menus dropping below a button).
    #[default]
    BottomLeft,
    /// Top-right corner.
    TopRight,
    /// Bottom-right corner.
    BottomRight,
}

impl PopupAnchorEdge {
    #[doc(hidden)] pub const fn axis_x(self) -> AxisSide {
        match self {
            Self::Left | Self::TopLeft | Self::BottomLeft => AxisSide::Start,
            Self::Right | Self::TopRight | Self::BottomRight => AxisSide::End,
            Self::None | Self::Top | Self::Bottom => AxisSide::Center,
        }
    }

    #[doc(hidden)] pub const fn axis_y(self) -> AxisSide {
        match self {
            Self::Top | Self::TopLeft | Self::TopRight => AxisSide::Start,
            Self::Bottom | Self::BottomLeft | Self::BottomRight => AxisSide::End,
            Self::None | Self::Left | Self::Right => AxisSide::Center,
        }
    }

    #[doc(hidden)] pub const fn from_axes(x: AxisSide, y: AxisSide) -> Self {
        match (x, y) {
            (AxisSide::Center, AxisSide::Center) => Self::None,
            (AxisSide::Center, AxisSide::Start) => Self::Top,
            (AxisSide::Center, AxisSide::End) => Self::Bottom,
            (AxisSide::Start, AxisSide::Center) => Self::Left,
            (AxisSide::End, AxisSide::Center) => Self::Right,
            (AxisSide::Start, AxisSide::Start) => Self::TopLeft,
            (AxisSide::Start, AxisSide::End) => Self::BottomLeft,
            (AxisSide::End, AxisSide::Start) => Self::TopRight,
            (AxisSide::End, AxisSide::End) => Self::BottomRight,
        }
    }

    /// Returns this anchor edge flipped horizontally (`Left <-> Right`).
    pub const fn flip_x(self) -> Self {
        Self::from_axes(self.axis_x().flip(), self.axis_y())
    }

    /// Returns this anchor edge flipped vertically (`Top <-> Bottom`).
    pub const fn flip_y(self) -> Self {
        Self::from_axes(self.axis_x(), self.axis_y().flip())
    }
}

/// Direction a popup expands from its anchor point, mirroring `xdg_positioner::gravity`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PopupGravity {
    /// Centered over the anchor point (`xdg_positioner.gravity.none`).
    None,
    /// Expands upward from the anchor point (centered horizontally).
    Top,
    /// Expands downward from the anchor point (centered horizontally).
    Bottom,
    /// Expands leftward from the anchor point (centered vertically).
    Left,
    /// Expands rightward from the anchor point (centered vertically).
    Right,
    /// Expands upward and leftward from the anchor point.
    TopLeft,
    /// Expands downward and leftward from the anchor point.
    BottomLeft,
    /// Expands upward and rightward from the anchor point.
    TopRight,
    /// Expands downward and rightward from the anchor point (default for drop-down menus).
    #[default]
    BottomRight,
}

impl PopupGravity {
    #[doc(hidden)] pub const fn axis_x(self) -> AxisSide {
        match self {
            Self::Left | Self::TopLeft | Self::BottomLeft => AxisSide::Start,
            Self::Right | Self::TopRight | Self::BottomRight => AxisSide::End,
            Self::None | Self::Top | Self::Bottom => AxisSide::Center,
        }
    }

    #[doc(hidden)] pub const fn axis_y(self) -> AxisSide {
        match self {
            Self::Top | Self::TopLeft | Self::TopRight => AxisSide::Start,
            Self::Bottom | Self::BottomLeft | Self::BottomRight => AxisSide::End,
            Self::None | Self::Left | Self::Right => AxisSide::Center,
        }
    }

    #[doc(hidden)] pub const fn from_axes(x: AxisSide, y: AxisSide) -> Self {
        match (x, y) {
            (AxisSide::Center, AxisSide::Center) => Self::None,
            (AxisSide::Center, AxisSide::Start) => Self::Top,
            (AxisSide::Center, AxisSide::End) => Self::Bottom,
            (AxisSide::Start, AxisSide::Center) => Self::Left,
            (AxisSide::End, AxisSide::Center) => Self::Right,
            (AxisSide::Start, AxisSide::Start) => Self::TopLeft,
            (AxisSide::Start, AxisSide::End) => Self::BottomLeft,
            (AxisSide::End, AxisSide::Start) => Self::TopRight,
            (AxisSide::End, AxisSide::End) => Self::BottomRight,
        }
    }

    /// Returns this gravity flipped horizontally (`Left <-> Right`).
    pub const fn flip_x(self) -> Self {
        Self::from_axes(self.axis_x().flip(), self.axis_y())
    }

    /// Returns this gravity flipped vertically (`Top <-> Bottom`).
    pub const fn flip_y(self) -> Self {
        Self::from_axes(self.axis_x(), self.axis_y().flip())
    }
}

/// Bitmask of adjustments allowed when an anchored popup would extend past the usable area,
/// matching `xdg_positioner::constraint_adjustment` precedence (`Flip`, then `Slide`, then
/// `Resize`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PopupConstraintAdjustment(u32);

impl PopupConstraintAdjustment {
    /// Leave the popup at its requested position even if constrained.
    pub const NONE: Self = Self(0);
    /// Slide along the X axis until unconstrained.
    pub const SLIDE_X: Self = Self(1);
    /// Slide along the Y axis until unconstrained.
    pub const SLIDE_Y: Self = Self(2);
    /// Invert horizontal anchor and gravity if constrained on X (reverts if still constrained).
    pub const FLIP_X: Self = Self(4);
    /// Invert vertical anchor and gravity if constrained on Y (reverts if still constrained).
    pub const FLIP_Y: Self = Self(8);
    /// Shrink width along the X axis to fit usable bounds.
    pub const RESIZE_X: Self = Self(16);
    /// Shrink height along the Y axis to fit usable bounds.
    pub const RESIZE_Y: Self = Self(32);
    /// Flip and slide on both axes (`FLIP_X | FLIP_Y | SLIDE_X | SLIDE_Y`).
    pub const DEFAULT: Self = Self(1 | 2 | 4 | 8);
    /// All six adjustments enabled.
    pub const ALL: Self = Self(1 | 2 | 4 | 8 | 16 | 32);

    /// Returns the raw `xdg_positioner::constraint_adjustment` bitmask.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Builds a mask from raw `xdg_positioner` bits, masking off unknown flags.
    pub const fn from_bits_truncate(bits: u32) -> Self {
        Self(bits & Self::ALL.0)
    }

    /// True when every flag set in `other` is set in `self`.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// True when no constraint adjustments are enabled.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `self` with `flag` enabled when `enabled` is true, or cleared when false.
    pub const fn set(self, flag: Self, enabled: bool) -> Self {
        if enabled {
            Self(self.0 | flag.0)
        } else {
            Self(self.0 & !flag.0)
        }
    }

    /// Returns the bitwise union of `self` and `other`.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl Default for PopupConstraintAdjustment {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl BitOr for PopupConstraintAdjustment {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for PopupConstraintAdjustment {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for PopupConstraintAdjustment {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for PopupConstraintAdjustment {
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

/// Input device kind that produced a Wayland-style trigger serial for `xdg_popup.grab`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PopupInputKind {
    Pointer,
    Touch,
    Keyboard,
}

/// Captured user-input serial bound to a seat global name and parent host focus generation.
///
/// Storing the host's monotonic `generation` prevents stale serials (from before a focus loss,
/// pointer/keyboard leave, or surface recreate) from being passed to `xdg_popup.grab`. Note that
/// Wayland serial `0` is valid after 32-bit wraparound and is never treated as a sentinel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PopupSerial {
    seat: u32,
    serial: u32,
    generation: u64,
    kind: PopupInputKind,
}

impl PopupSerial {
    /// Creates a trigger serial record.
    pub const fn new(seat: u32, serial: u32, generation: u64, kind: PopupInputKind) -> Self {
        Self {
            seat,
            serial,
            generation,
            kind,
        }
    }

    /// Registry global name of the `wl_seat` (or logical seat id) that emitted the event.
    pub const fn seat(self) -> u32 {
        self.seat
    }

    /// Protocol input serial emitted by the compositor.
    pub const fn serial(self) -> u32 {
        self.serial
    }

    /// Host focus/input epoch when this serial was captured.
    pub const fn generation(self) -> u64 {
        self.generation
    }

    /// Input device kind that produced this serial.
    pub const fn kind(self) -> PopupInputKind {
        self.kind
    }
}

/// Explicit seat-grab policy when opening a popup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PopupGrabPolicy {
    /// Non-grabbing popup (for example a tooltip or non-modal popover). Never calls `grab`.
    #[default]
    None,
    /// Attach an explicit `xdg_popup.grab` when a valid, fresh serial (and grabbing parent, if
    /// nested) is available; otherwise open as a non-grabbing popup (`grab_attached == false`).
    PreferGrab,
    /// Require an explicit `xdg_popup.grab` (for menus). When no valid, fresh serial exists or a
    /// nested parent popup is not itself grabbed, decline native creation and return
    /// [`PopupOutcome::FallbackInWindow`].
    RequireGrab,
}

/// Parent surface that anchors a popup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PopupParent {
    /// Anchored directly to the host's root parent window (`xdg_surface` on Wayland).
    #[default]
    RootWindow,
    /// Anchored to another live popup managed by the same [`PopupHost`](super::PopupHost).
    Popup(PopupId),
}

/// Complete builder descriptor for opening an anchored popup via [`PopupHost::open`](super::PopupHost::open).
#[derive(Clone, Debug, PartialEq)]
pub struct PopupSpec {
    parent: PopupParent,
    placement: PopupPlacement,
    grab: PopupGrabPolicy,
    trigger_serial: Option<PopupSerial>,
    return_focus_on_dismiss: bool,
    dismiss_on_outside_click: bool,
    dismiss_on_escape: bool,
    dismiss_on_parent_deactivate: bool,
    passive: bool,
    native_shadow: bool,
    shadow_insets: f32,
    usable_area: Option<PopupAnchorRect>,
}

impl PopupSpec {
    /// Creates a popup specification anchored directly to the parent window.
    pub fn new(placement: PopupPlacement) -> Self {
        Self {
            parent: PopupParent::RootWindow,
            placement,
            grab: PopupGrabPolicy::None,
            trigger_serial: None,
            return_focus_on_dismiss: true,
            dismiss_on_outside_click: true,
            dismiss_on_escape: true,
            dismiss_on_parent_deactivate: true,
            passive: false,
            native_shadow: true,
            shadow_insets: 0.0,
            usable_area: None,
        }
    }

    /// Creates a nested popup specification anchored to `parent_popup`.
    pub fn nested(parent_popup: PopupId, placement: PopupPlacement) -> Self {
        Self::new(placement).parent(PopupParent::Popup(parent_popup))
    }

    /// Overrides the popup's parent ([`PopupParent::RootWindow`] or [`PopupParent::Popup`]).
    pub const fn parent(mut self, parent: PopupParent) -> Self {
        self.parent = parent;
        self
    }

    /// Sets the seat-grab policy (`None`, `PreferGrab`, or `RequireGrab`).
    pub const fn grab(mut self, policy: PopupGrabPolicy) -> Self {
        self.grab = policy;
        self
    }

    /// Supplies an explicit trigger input serial instead of auto-reading the host's latest serial.
    pub const fn trigger_serial(mut self, serial: PopupSerial) -> Self {
        self.trigger_serial = Some(serial);
        self
    }

    /// Controls whether keyboard focus should be requested back on the parent window when this
    /// popup dismisses while active (default `true`).
    pub const fn return_focus_on_dismiss(mut self, restore: bool) -> Self {
        self.return_focus_on_dismiss = restore;
        self
    }

    /// Controls whether an outside pointer press dismisses this popup (default `true`).
    ///
    /// When a grabbing popup is dismissed by an outside press, the press is passed through to the
    /// window underneath rather than consumed.
    pub const fn dismiss_on_outside_click(mut self, dismiss: bool) -> Self {
        self.dismiss_on_outside_click = dismiss;
        self
    }

    /// Controls whether pressing Escape dismisses this popup (default `true`).
    pub const fn dismiss_on_escape(mut self, dismiss: bool) -> Self {
        self.dismiss_on_escape = dismiss;
        self
    }

    /// Controls whether parent window deactivation dismisses this popup (default `true`).
    pub const fn dismiss_on_parent_deactivate(mut self, dismiss: bool) -> Self {
        self.dismiss_on_parent_deactivate = dismiss;
        self
    }

    /// Marks this popup as a passive tooltip or hover card whose native surface ignores pointer
    /// events (click-through) instead of capturing clicks or hover (default `false`).
    ///
    /// Supported across all three native desktop backends: Wayland (empty `wl_region` input
    /// region), macOS (`NSPanel::setIgnoresMouseEvents(true)`), and Windows (`WS_EX_TRANSPARENT`
    /// + `WM_NCHITTEST => HTTRANSPARENT`).
    pub const fn passive(mut self, passive: bool) -> Self {
        self.passive = passive;
        self
    }

    /// Controls whether the platform window manager draws a native OS drop shadow around the
    /// popup surface (default `true`).
    ///
    /// Set to `false` when the popup draws its own client-side `.elevate(...)` shadow inside a
    /// transparent surface expanded by [`Self::shadow_insets`], preventing double shadows or dark
    /// WindowServer rims on macOS.
    pub const fn native_shadow(mut self, enabled: bool) -> Self {
        self.native_shadow = enabled;
        self
    }

    /// Expands the popup's transparent backing surface outward by `pts` logical points on all
    /// four sides so client-drawn shadows can bleed cleanly beyond the logical card bounds
    /// without affecting anchor alignment or screen-edge flip/slide thresholds (default `0.0`).
    ///
    /// Non-finite or non-positive values clamp to `0.0`, and values above
    /// [`MAX_POPUP_SHADOW_INSETS`] clamp to [`MAX_POPUP_SHADOW_INSETS`]. Backends on opaque WSI
    /// fallbacks clamp effective insets to `0.0` at open time; query
    /// [`PopupHost::popup_supports_transparency`](super::PopupHost::popup_supports_transparency)
    /// or [`PopupHost::effective_shadow_insets`](super::PopupHost::effective_shadow_insets).
    pub fn shadow_insets(mut self, pts: f32) -> Self {
        self.shadow_insets = sanitize_shadow_insets(pts);
        self
    }

    /// Supplies an optional usable work-area hint (in parent-surface logical points) for in-window
    /// fallback positioning or host clamping.
    pub const fn usable_area(mut self, area: PopupAnchorRect) -> Self {
        self.usable_area = Some(area);
        self
    }

    pub const fn get_parent(&self) -> PopupParent {
        self.parent
    }
    pub const fn placement(&self) -> &PopupPlacement {
        &self.placement
    }
    pub const fn grab_policy(&self) -> PopupGrabPolicy {
        self.grab
    }
    pub const fn get_trigger_serial(&self) -> Option<PopupSerial> {
        self.trigger_serial
    }
    pub const fn restores_parent_focus(&self) -> bool {
        self.return_focus_on_dismiss
    }
    pub const fn dismisses_on_outside_click(&self) -> bool {
        self.dismiss_on_outside_click
    }
    pub const fn dismisses_on_escape(&self) -> bool {
        self.dismiss_on_escape
    }
    pub const fn dismisses_on_parent_deactivate(&self) -> bool {
        self.dismiss_on_parent_deactivate
    }
    pub const fn is_passive(&self) -> bool {
        self.passive
    }
    pub const fn has_native_shadow(&self) -> bool {
        self.native_shadow
    }
    pub const fn get_shadow_insets(&self) -> f32 {
        self.shadow_insets
    }
    pub const fn get_usable_area(&self) -> Option<PopupAnchorRect> {
        self.usable_area
    }
}
