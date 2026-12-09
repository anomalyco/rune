//! Value types, descriptors, and builder objects for [`PopupHost`](super::PopupHost).

use std::fmt;
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign};

use super::placement::PopupPlacement;

/// Maximum nesting depth for parent-to-child popup chains (root popup is depth `0`).
pub const MAX_POPUP_DEPTH: usize = 16;

/// Maximum number of live popups tracked simultaneously by a single [`PopupHost`](super::PopupHost).
pub const MAX_POPUPS_PER_HOST: usize = 32;

/// Maximum buffered [`PopupNotification`] entries held by a single [`PopupHost`](super::PopupHost).
pub const MAX_NOTIFICATIONS_PER_HOST: usize = 256;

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
        Self { x, y, width, height }
    }

    /// Creates a zero-sized point anchor at `(x, y)` in logical points.
    pub const fn from_point(x: f32, y: f32) -> Self {
        Self { x, y, width: 0.0, height: 0.0 }
    }

    /// Creates a rectangle from `[x, y, width, height]`.
    pub const fn from_array([x, y, width, height]: [f32; 4]) -> Self {
        Self { x, y, width, height }
    }

    /// Returns `[x, y, width, height]` in logical points.
    pub const fn to_array(self) -> [f32; 4] {
        [self.x, self.y, self.width, self.height]
    }

    pub const fn x(self) -> f32 { self.x }

    pub const fn y(self) -> f32 { self.y }

    pub const fn width(self) -> f32 { self.width }

    pub const fn height(self) -> f32 { self.height }

    pub fn right(self) -> f32 { self.x + self.width }

    pub fn bottom(self) -> f32 { self.y + self.height }

    pub fn center_x(self) -> f32 { self.x + self.width * 0.5 }

    pub fn center_y(self) -> f32 { self.y + self.height * 0.5 }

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
pub(crate) enum AxisSide {
    Start,
    Center,
    End,
}

impl AxisSide {
    pub(crate) const fn flip(self) -> Self {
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
    pub(crate) const fn axis_x(self) -> AxisSide {
        match self {
            Self::Left | Self::TopLeft | Self::BottomLeft => AxisSide::Start,
            Self::Right | Self::TopRight | Self::BottomRight => AxisSide::End,
            Self::None | Self::Top | Self::Bottom => AxisSide::Center,
        }
    }

    pub(crate) const fn axis_y(self) -> AxisSide {
        match self {
            Self::Top | Self::TopLeft | Self::TopRight => AxisSide::Start,
            Self::Bottom | Self::BottomLeft | Self::BottomRight => AxisSide::End,
            Self::None | Self::Left | Self::Right => AxisSide::Center,
        }
    }

    pub(crate) const fn from_axes(x: AxisSide, y: AxisSide) -> Self {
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
    pub(crate) const fn axis_x(self) -> AxisSide {
        match self {
            Self::Left | Self::TopLeft | Self::BottomLeft => AxisSide::Start,
            Self::Right | Self::TopRight | Self::BottomRight => AxisSide::End,
            Self::None | Self::Top | Self::Bottom => AxisSide::Center,
        }
    }

    pub(crate) const fn axis_y(self) -> AxisSide {
        match self {
            Self::Top | Self::TopLeft | Self::TopRight => AxisSide::Start,
            Self::Bottom | Self::BottomLeft | Self::BottomRight => AxisSide::End,
            Self::None | Self::Left | Self::Right => AxisSide::Center,
        }
    }

    pub(crate) const fn from_axes(x: AxisSide, y: AxisSide) -> Self {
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
        Self { seat, serial, generation, kind }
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

    pub const fn get_usable_area(&self) -> Option<PopupAnchorRect> {
        self.usable_area
    }
}

/// Typed reason a popup could not open natively (or reposition natively) and must degrade to
/// in-window rendering.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PopupFallbackReason {
    /// This OS target does not yet have a native `PopupHost` backend (macOS, Windows, iOS,
    /// Android, or web in Phase 1).
    UnsupportedPlatform,
    /// The current windowing backend on this OS does not implement `PopupHost` (for example X11).
    UnsupportedBackend,
    /// The Wayland compositor did not advertise required globals (`wl_compositor` or `xdg_wm_base`).
    MissingCompositorProtocol,
    /// The parent window is unbound, closed, hidden, or has no native `xdg_surface`.
    ParentNotAvailable,
    /// The requested parent popup is unknown, dismissing, or already dismissed.
    ParentPopupNotMapped,
    /// `xdg_popup.grab` requires a parent that is either an `xdg_toplevel` or another grabbed
    /// `xdg_popup`, and [`PopupGrabPolicy::RequireGrab`] was requested under an ungrabbed parent.
    ParentNotGrabbed,
    /// [`PopupGrabPolicy::RequireGrab`] was requested without any captured input serial.
    MissingSerial,
    /// [`PopupGrabPolicy::RequireGrab`] was requested with a stale, invalidated, or rejected serial.
    StaleSerial,
    /// The requested placement contains non-finite coordinates, negative anchor extents, or
    /// non-positive popup dimensions.
    InvalidPlacement,
    /// Opening this nested popup would exceed [`MAX_POPUP_DEPTH`].
    NestingLimitExceeded,
    /// Opening this popup would exceed [`MAX_POPUPS_PER_HOST`].
    PopupLimitExceeded,
    /// The compositor's `xdg_wm_base` is older than version 3 and lacks `xdg_popup.reposition`.
    RepositionUnsupported,
    /// A live Wayland backend exists, but Phase 1 has not yet attached a GPU popup surface
    /// renderer; Rune refuses to map an invisible unbuffered popup or hold an invisible seat grab.
    NoSurfaceRenderer,
    /// Opening a grabbing popup would violate Wayland's single display-wide topmost grab stack
    /// (`xdg_wm_base::error::not_the_topmost_popup`); dismiss down to the target parent first.
    GrabNotTopmost,
    /// Called from a thread other than the UI thread owning the native display connection.
    OffUiThread,
    /// The native display connection failed or rejected creating the popup surface.
    BackendError,
}

impl fmt::Display for PopupFallbackReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::UnsupportedPlatform => "native anchored popups are not implemented on this platform",
            Self::UnsupportedBackend => "native anchored popups are unsupported on this windowing backend",
            Self::MissingCompositorProtocol => "compositor does not advertise wl_compositor and xdg_wm_base",
            Self::ParentNotAvailable => "parent window surface is not currently available",
            Self::ParentPopupNotMapped => "parent popup is missing or no longer open",
            Self::ParentNotGrabbed => "grabbing nested popup requires a grabbed parent popup",
            Self::MissingSerial => "grabbing popup requires a captured user-input serial",
            Self::StaleSerial => "trigger input serial is stale or was rejected by the compositor",
            Self::InvalidPlacement => "popup placement contains invalid coordinates or dimensions",
            Self::NestingLimitExceeded => "popup nesting depth limit exceeded",
            Self::PopupLimitExceeded => "maximum live popup count for this host exceeded",
            Self::RepositionUnsupported => "compositor does not support xdg_popup.reposition (xdg_shell v3+)",
            Self::NoSurfaceRenderer => "native popup GPU surface renderer is not yet attached",
            Self::GrabNotTopmost => "another grabbing popup is topmost on this display",
            Self::OffUiThread => "native popup operation called off the UI display thread",
            Self::BackendError => "native popup backend failed or lost its display connection",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for PopupFallbackReason {}

/// Result of calling [`PopupHost::open`](super::PopupHost::open).
#[derive(Clone, Debug, PartialEq)]
pub enum PopupOutcome {
    /// Accepted by the native host; initially in [`PopupState::PendingConfigure`](super::PopupState::PendingConfigure).
    Native(PopupHandle),
    /// Native popup hosting could not be used; render the popup inside the parent window instead.
    FallbackInWindow(PopupFallbackReason),
}

impl PopupOutcome {
    /// True when a native popup was created.
    pub const fn is_native(&self) -> bool {
        matches!(self, Self::Native(_))
    }

    /// Borrows the [`PopupHandle`] when [`Self::Native`].
    pub const fn handle(&self) -> Option<&PopupHandle> {
        match self {
            Self::Native(handle) => Some(handle),
            Self::FallbackInWindow(_) => None,
        }
    }

    /// Extracts the [`PopupHandle`] when [`Self::Native`].
    pub fn into_handle(self) -> Option<PopupHandle> {
        match self {
            Self::Native(handle) => Some(handle),
            Self::FallbackInWindow(_) => None,
        }
    }

    /// Returns the fallback reason when [`Self::FallbackInWindow`].
    pub const fn fallback_reason(&self) -> Option<PopupFallbackReason> {
        match self {
            Self::Native(_) => None,
            Self::FallbackInWindow(reason) => Some(*reason),
        }
    }
}

/// Reason a popup closed or began dismissing.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PopupDismissReason {
    /// Closed explicitly by the application.
    Programmatic,
    /// Pointer button pressed outside the popup surface.
    OutsideClick,
    /// Escape key pressed while the popup was active.
    Escape,
    /// An ancestor popup in the nested chain was dismissed first.
    ParentPopupDismissed,
    /// The parent window lost focus/activation to another window.
    ParentDeactivated,
    /// The parent window moved and the popup did not stay attached.
    ParentMoved,
    /// The parent window resized and dismissed the popup.
    ParentResized,
    /// The parent window closed or was hidden.
    ParentClosed,
    /// Compositor sent `xdg_popup.popup_done` after mapping.
    CompositorDone,
    /// Compositor sent `xdg_popup.popup_done` before first configure on a grabbed popup.
    GrabRejected,
    /// Display connection failed or the event loop began exiting.
    HostShutdown,
}

impl PopupDismissReason {
    /// True when dismissing for this reason should return keyboard focus to the parent window
    /// (provided the popup opted into focus restoration and no ancestor popup remains active).
    pub const fn should_restore_parent_focus(self) -> bool {
        !matches!(
            self,
            Self::ParentDeactivated | Self::ParentClosed | Self::HostShutdown
        )
    }
}

/// Lightweight handle referring to a popup owned by a [`PopupHost`](super::PopupHost).
///
/// Raw OS display and surface handles never escape `PopupHost`; pass `handle.id()` back to the
/// owning host to reposition, inspect, borrow a scoped raw surface handle, or dismiss.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PopupHandle {
    id: PopupId,
    parent: PopupParent,
    grab_attached: bool,
    scale_factor: f32,
}

impl PopupHandle {
    pub(crate) const fn new(
        id: PopupId,
        parent: PopupParent,
        grab_attached: bool,
        scale_factor: f32,
    ) -> Self {
        Self { id, parent, grab_attached, scale_factor }
    }

    pub const fn id(&self) -> PopupId { self.id }

    pub const fn parent(&self) -> PopupParent { self.parent }

    /// True when an explicit seat grab (`xdg_popup.grab`) was attached before initial commit.
    pub const fn grab_attached(&self) -> bool {
        self.grab_attached
    }

    /// Parent logical-to-physical scale factor recorded when the popup was opened.
    pub const fn scale_factor(&self) -> f32 {
        self.scale_factor
    }
}

/// Lifecycle notification emitted by [`PopupHost::poll_events`](super::PopupHost::poll_events)
/// (and dismissal/reposition helpers) for the owning window host or view layer to consume.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub enum PopupNotification {
    /// Popup received a configure event and entered [`PopupState::Mapped`](super::PopupState::Mapped).
    Placed {
        id: PopupId,
        rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
    },
    /// Popup completed a token-matched reposition configure cycle.
    Repositioned {
        id: PopupId,
        token: u32,
        rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
    },
    /// Compositor does not support live `xdg_popup.reposition` (`xdg_shell` < v3).
    RepositionUnsupported {
        id: PopupId,
    },
    /// Popup surface was destroyed and reached [`PopupState::Dismissed`](super::PopupState::Dismissed).
    Dismissed {
        id: PopupId,
        reason: PopupDismissReason,
    },
    /// Popup's own surface gained or lost `wl_keyboard` focus.
    KeyboardFocusChanged {
        id: PopupId,
        focused: bool,
    },
    /// The last focus-holding popup dismissed and keyboard focus should return to the parent window.
    RestoreParentFocus,
    /// A trigger serial was rejected by the compositor (for example immediate `popup_done` on a
    /// grabbing popup) and marked stale.
    SerialInvalidated {
        serial: PopupSerial,
    },
    /// A pointer button press or release landed on `id`'s native popup surface.
    PointerButtonOnPopup {
        id: PopupId,
        seat: u32,
        serial: u32,
        pressed: bool,
        x: f32,
        y: f32,
    },
}