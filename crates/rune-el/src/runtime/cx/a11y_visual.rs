//! Accessibility visual trait queries on [`Cx`] (Bold Text, Button Shapes, Differentiate
//! Without Color, and Invert Colors / Smart Invert).

use super::{Cx, CxCore};

impl CxCore {
    #[inline(always)]
    #[doc(hidden)] pub fn bold_text(&self) -> bool { self.system_bold_text }
    #[inline(always)]
    #[doc(hidden)] pub fn button_shapes(&self) -> bool { self.system_button_shapes }
    #[inline(always)]
    #[doc(hidden)] pub fn differentiate_without_color(&self) -> bool { self.system_differentiate_without_color }
    #[inline(always)]
    #[doc(hidden)] pub fn invert_colors(&self) -> bool { self.system_invert_colors }
}

impl<S> Cx<S> {
    /// Whether the system requests Bold Text (iOS `UIAccessibilityIsBoldTextEnabled`; `false` on
    /// platforms without this setting and in headless runs until set via
    /// [`Runtime::set_bold_text`](crate::Runtime::set_bold_text)). A change re-runs the view and
    /// its memos.
    #[inline(always)]
    pub fn bold_text(&self) -> bool { self.core.bold_text() }

    /// Whether the system requests Button Shapes (iOS `UIAccessibilityButtonShapesEnabled`, macOS
    /// when exposed by `NSWorkspace`; `false` elsewhere and in headless runs until set via
    /// [`Runtime::set_button_shapes`](crate::Runtime::set_button_shapes)). A change re-runs the
    /// view and its memos.
    #[inline(always)]
    pub fn button_shapes(&self) -> bool { self.core.button_shapes() }

    /// Whether the system asks apps to Differentiate Without Color (iOS
    /// `UIAccessibilityShouldDifferentiateWithoutColor`, macOS
    /// `NSWorkspace.accessibilityDisplayShouldDifferentiateWithoutColor`; `false` elsewhere and
    /// in headless runs until set via
    /// [`Runtime::set_differentiate_without_color`](crate::Runtime::set_differentiate_without_color)).
    /// A change re-runs the view and its memos.
    #[inline(always)]
    pub fn differentiate_without_color(&self) -> bool { self.core.differentiate_without_color() }

    /// Whether system Invert Colors / Smart Invert is active (iOS
    /// `UIAccessibilityIsInvertColorsEnabled`, macOS
    /// `NSWorkspace.accessibilityDisplayShouldInvertColors`; `false` elsewhere and in headless
    /// runs until set via [`Runtime::set_invert_colors`](crate::Runtime::set_invert_colors)).
    /// While `true`, untinted raster images and elements opted in via
    /// [`El::ignores_invert_colors`](crate::El::ignores_invert_colors) pre-invert so system
    /// Smart Invert cancels out cleanly. A change re-runs the view and its memos.
    #[inline(always)]
    pub fn invert_colors(&self) -> bool { self.core.invert_colors() }
}
