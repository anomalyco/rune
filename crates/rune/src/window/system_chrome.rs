//! Cross-platform per-window system chrome preferences (interface orientations, status bar
//! visibility and style, home indicator auto-hide, and deferred system-gesture edges).
//!
//! Applied natively on iOS (`UIViewController` appearance and orientation overrides); stored and
//! tracked cleanly as a zero-overhead no-op on desktop and web platforms.

use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign};

/// Bitflag set of supported interface orientations for a window or screen.
///
/// Combine values with `|` (for example `Orientations::PORTRAIT | Orientations::LANDSCAPE_LEFT`)
/// and attach to [`SystemChrome::orientations`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Orientations(u8);

impl Orientations {
    /// Empty orientation set. When passed to [`SystemChrome::orientations`], iOS falls back to
    /// the platform / `Info.plist` default rather than passing an empty mask to UIKit.
    pub const NONE: Self = Self(0);
    /// Upright portrait orientation.
    pub const PORTRAIT: Self = Self(1 << 0);
    /// Upside-down portrait orientation.
    pub const PORTRAIT_UPSIDE_DOWN: Self = Self(1 << 1);
    /// Landscape with the top of the device rotated to the left.
    pub const LANDSCAPE_LEFT: Self = Self(1 << 2);
    /// Landscape with the top of the device rotated to the right.
    pub const LANDSCAPE_RIGHT: Self = Self(1 << 3);
    /// Either landscape orientation (`LANDSCAPE_LEFT | LANDSCAPE_RIGHT`).
    pub const LANDSCAPE: Self = Self(Self::LANDSCAPE_LEFT.0 | Self::LANDSCAPE_RIGHT.0);
    /// Portrait and both landscape orientations (standard iPhone default).
    pub const ALL_BUT_UPSIDE_DOWN: Self =
        Self(Self::PORTRAIT.0 | Self::LANDSCAPE_LEFT.0 | Self::LANDSCAPE_RIGHT.0);
    /// All four interface orientations.
    pub const ALL: Self = Self(
        Self::PORTRAIT.0
            | Self::PORTRAIT_UPSIDE_DOWN.0
            | Self::LANDSCAPE_LEFT.0
            | Self::LANDSCAPE_RIGHT.0,
    );

    /// Raw bit representation.
    #[inline]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Constructs an orientation set from raw bits, truncating any unknown bits.
    #[inline]
    pub const fn from_bits_truncate(bits: u8) -> Self {
        Self(bits & Self::ALL.0)
    }

    /// Returns `true` when no orientations are set.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if every bit in `other` is set in `self`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if any bit in `other` is set in `self`.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Returns the union of `self` and `other`.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns the intersection of `self` and `other`.
    #[inline]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Returns `self` with every bit in `other` cleared.
    #[inline]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
}

impl Default for Orientations {
    #[inline]
    fn default() -> Self {
        Self::ALL
    }
}

impl BitOr for Orientations {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}

impl BitOrAssign for Orientations {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for Orientations {
    type Output = Self;

    #[inline]
    fn bitand(self, rhs: Self) -> Self::Output {
        self.intersection(rhs)
    }
}

impl BitAndAssign for Orientations {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

/// Preferred visual style for system status bar foreground content (clock, battery, signal icons).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StatusBarStyle {
    /// Follow the system / view appearance (`UIStatusBarStyleDefault` on iOS).
    #[default]
    Auto,
    /// Light status bar text and icons, suitable over dark backgrounds
    /// (`UIStatusBarStyleLightContent` on iOS).
    Light,
    /// Dark status bar text and icons, suitable over light backgrounds
    /// (`UIStatusBarStyleDarkContent` on iOS).
    Dark,
}

/// Bitflag set of screen edges where system edge-swipe gestures defer to the app on first swipe.
///
/// Maps to `UIRectEdge` on iOS (`preferredScreenEdgesDeferringSystemGestures`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ScreenEdges(u8);

impl ScreenEdges {
    /// No deferred edges (`UIRectEdgeNone`).
    pub const NONE: Self = Self(0);
    /// Top screen edge (`UIRectEdgeTop`).
    pub const TOP: Self = Self(1 << 0);
    /// Left screen edge (`UIRectEdgeLeft`).
    pub const LEFT: Self = Self(1 << 1);
    /// Bottom screen edge (`UIRectEdgeBottom`).
    pub const BOTTOM: Self = Self(1 << 2);
    /// Right screen edge (`UIRectEdgeRight`).
    pub const RIGHT: Self = Self(1 << 3);
    /// All four screen edges (`UIRectEdgeAll`).
    pub const ALL: Self = Self(Self::TOP.0 | Self::LEFT.0 | Self::BOTTOM.0 | Self::RIGHT.0);

    /// Raw bit representation.
    #[inline]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Constructs a screen-edge set from raw bits, truncating any unknown bits.
    #[inline]
    pub const fn from_bits_truncate(bits: u8) -> Self {
        Self(bits & Self::ALL.0)
    }

    /// Returns `true` when no edges are deferred.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if every edge in `other` is set in `self`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if any edge in `other` is set in `self`.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Returns the union of `self` and `other`.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns the intersection of `self` and `other`.
    #[inline]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Returns `self` with every edge in `other` cleared.
    #[inline]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
}

impl BitOr for ScreenEdges {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}

impl BitOrAssign for ScreenEdges {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for ScreenEdges {
    type Output = Self;

    #[inline]
    fn bitand(self, rhs: Self) -> Self::Output {
        self.intersection(rhs)
    }
}

impl BitAndAssign for ScreenEdges {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

/// Per-screen system chrome preferences for mobile platforms (iOS `UIViewController` presentation).
///
/// Configure initial preferences via [`App::system_chrome`](crate::App::system_chrome) or
/// [`WindowSpec::system_chrome`](crate::WindowSpec::system_chrome), update at runtime via
/// [`Tx::set_system_chrome`](crate::Tx::set_system_chrome) or
/// [`WindowHandle::set_system_chrome`](crate::WindowHandle::set_system_chrome), and read the
/// active preferences via [`Cx::system_chrome`](crate::Cx::system_chrome),
/// [`Runtime::system_chrome`](crate::Runtime::system_chrome), or
/// [`WindowHandle::system_chrome`](crate::WindowHandle::system_chrome).
///
/// Default values match standard UIKit defaults (`orientations: None`, `status_bar_hidden: false`,
/// `status_bar_style: StatusBarStyle::Auto`, `home_indicator_auto_hidden: false`,
/// `deferred_system_gesture_edges: ScreenEdges::NONE`).
///
/// ```
/// use rune::{Orientations, ScreenEdges, StatusBarStyle, SystemChrome};
///
/// let viewer = SystemChrome::new()
///     .orientations(Orientations::ALL)
///     .status_bar_hidden(true)
///     .status_bar_style(StatusBarStyle::Light)
///     .home_indicator_auto_hidden(true);
/// assert_eq!(viewer.orientations, Some(Orientations::ALL));
/// assert!(viewer.status_bar_hidden);
/// assert_eq!(viewer.deferred_system_gesture_edges, ScreenEdges::NONE);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SystemChrome {
    /// Allowed interface orientations for this screen, or `None` to inherit the platform /
    /// `Info.plist` default (`[super supportedInterfaceOrientations]` on iOS).
    pub orientations: Option<Orientations>,
    /// Whether the system status bar should be hidden (`prefersStatusBarHidden` on iOS).
    pub status_bar_hidden: bool,
    /// Preferred foreground style for the system status bar (`preferredStatusBarStyle` on iOS).
    pub status_bar_style: StatusBarStyle,
    /// Whether the system home indicator should auto-hide after brief inactivity
    /// (`prefersHomeIndicatorAutoHidden` on iOS).
    pub home_indicator_auto_hidden: bool,
    /// Screen edges where the first edge swipe delivers to the app before triggering system
    /// gestures (`preferredScreenEdgesDeferringSystemGestures` on iOS). On iOS, deferring
    /// [`ScreenEdges::BOTTOM`] takes precedence over `home_indicator_auto_hidden`.
    pub deferred_system_gesture_edges: ScreenEdges,
}

/// Which categories of [`SystemChrome`] changed between two snapshots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) struct SystemChromeDiff {
    pub(crate) orientations: bool,
    pub(crate) status_bar: bool,
    pub(crate) home_indicator: bool,
    pub(crate) deferred_edges: bool,
}

#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
impl SystemChromeDiff {
    /// Returns `true` if any system-chrome category changed.
    #[inline]
    pub(crate) const fn any(self) -> bool {
        self.orientations || self.status_bar || self.home_indicator || self.deferred_edges
    }
}

impl SystemChrome {
    /// Default system chrome matching standard platform defaults.
    #[inline]
    pub const fn new() -> Self {
        Self {
            orientations: None,
            status_bar_hidden: false,
            status_bar_style: StatusBarStyle::Auto,
            home_indicator_auto_hidden: false,
            deferred_system_gesture_edges: ScreenEdges::NONE,
        }
    }

    /// Sets the allowed interface orientations for this screen.
    #[inline]
    pub const fn orientations(mut self, orientations: Orientations) -> Self {
        self.orientations = Some(orientations);
        self
    }

    /// Clears any orientation override so the screen follows the platform / `Info.plist` default.
    #[inline]
    pub const fn default_orientations(mut self) -> Self {
        self.orientations = None;
        self
    }

    /// Sets whether the system status bar should be hidden.
    #[inline]
    pub const fn status_bar_hidden(mut self, hidden: bool) -> Self {
        self.status_bar_hidden = hidden;
        self
    }

    /// Sets the preferred foreground style for the system status bar.
    #[inline]
    pub const fn status_bar_style(mut self, style: StatusBarStyle) -> Self {
        self.status_bar_style = style;
        self
    }

    /// Sets whether the system home indicator should auto-hide after inactivity.
    #[inline]
    pub const fn home_indicator_auto_hidden(mut self, auto_hide: bool) -> Self {
        self.home_indicator_auto_hidden = auto_hide;
        self
    }

    /// Sets the screen edges that defer system gestures to the app on first swipe.
    #[inline]
    pub const fn deferred_system_gesture_edges(mut self, edges: ScreenEdges) -> Self {
        self.deferred_system_gesture_edges = edges;
        self
    }

    /// Computes which chrome categories changed from `self` to `next`.
    #[inline]
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) const fn diff(self, next: Self) -> SystemChromeDiff {
        let orientations = match (self.orientations, next.orientations) {
            (None, None) => false,
            (Some(a), Some(b)) => a.0 != b.0,
            _ => true,
        };
        let status_bar = self.status_bar_hidden != next.status_bar_hidden
            || (self.status_bar_style as u8) != (next.status_bar_style as u8);
        let home_indicator = self.home_indicator_auto_hidden != next.home_indicator_auto_hidden;
        let deferred_edges =
            self.deferred_system_gesture_edges.0 != next.deferred_system_gesture_edges.0;
        SystemChromeDiff {
            orientations,
            status_bar,
            home_indicator,
            deferred_edges,
        }
    }

    /// Bit-packs `self` into 13 low bits of a `u16` (`SystemChrome::default()` encodes to `0`).
    ///
    /// Layout:
    /// - bits `0..=3`: `orientations` bits (`0` when `None`)
    /// - bit `4`: `1` when `orientations` is `Some(_)`
    /// - bit `5`: `status_bar_hidden`
    /// - bits `6..=7`: `status_bar_style` (`0 = Auto`, `1 = Light`, `2 = Dark`)
    /// - bit `8`: `home_indicator_auto_hidden`
    /// - bits `9..=12`: `deferred_system_gesture_edges` bits
    #[inline]
    pub(crate) const fn to_packed_u16(self) -> u16 {
        let (orient_some, orient_bits) = match self.orientations {
            Some(o) => (1u16, (o.0 & Orientations::ALL.0) as u16),
            None => (0u16, 0u16),
        };
        let style_bits = match self.status_bar_style {
            StatusBarStyle::Auto => 0u16,
            StatusBarStyle::Light => 1u16,
            StatusBarStyle::Dark => 2u16,
        };
        let hidden_bit = if self.status_bar_hidden { 1u16 } else { 0u16 };
        let home_bit = if self.home_indicator_auto_hidden { 1u16 } else { 0u16 };
        let edge_bits = (self.deferred_system_gesture_edges.0 & ScreenEdges::ALL.0) as u16;
        orient_bits
            | (orient_some << 4)
            | (hidden_bit << 5)
            | (style_bits << 6)
            | (home_bit << 8)
            | (edge_bits << 9)
    }

    /// Unpacks a value encoded by [`Self::to_packed_u16`], ignoring high flag bits (`13..=15`).
    #[inline]
    pub(crate) const fn from_packed_u16(raw: u16) -> Self {
        let orientations = if ((raw >> 4) & 1) != 0 {
            Some(Orientations::from_bits_truncate((raw & 0x0f) as u8))
        } else {
            None
        };
        let status_bar_hidden = ((raw >> 5) & 1) != 0;
        let status_bar_style = match (raw >> 6) & 0x03 {
            1 => StatusBarStyle::Light,
            2 => StatusBarStyle::Dark,
            _ => StatusBarStyle::Auto,
        };
        let home_indicator_auto_hidden = ((raw >> 8) & 1) != 0;
        let deferred_system_gesture_edges =
            ScreenEdges::from_bits_truncate(((raw >> 9) & 0x0f) as u8);
        Self {
            orientations,
            status_bar_hidden,
            status_bar_style,
            home_indicator_auto_hidden,
            deferred_system_gesture_edges,
        }
    }
}

#[cfg(test)]
#[path = "system_chrome_tests.rs"]
mod tests;