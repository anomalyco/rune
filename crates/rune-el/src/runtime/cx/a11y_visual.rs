//! Accessibility trait and screen-reader queries on [`Cx`] (screen reader, Bold Text, Button
//! Shapes, Differentiate Without Color, and Invert Colors / Smart Invert).

use super::{Cx, CxCore};

impl CxCore {
    #[inline]
    #[doc(hidden)] pub fn system_screen_reader(&self) -> bool {
        let active = self.system_screen_reader.get();
        self.system_screen_reader_read.set(true);
        crate::memo::read_system_screen_reader(&self.system_screen_reader, active);
        active
    }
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
    /// Whether the OS currently reports an active screen reader (cached, non-blocking; never
    /// probes the OS on the frame thread).
    ///
    /// Reports macOS VoiceOver / Switch Control / `AXEnhancedUserInterface` (returning `false`
    /// when only `AXManualAccessibility` is set), Windows `SPI_GETSCREENREADER`, and Linux
    /// AT-SPI `org.a11y.Status.ScreenReaderEnabled` (watched off-thread when `dbus` is enabled).
    /// Returns `false` on `wasm32`, iOS, Android, when `accessibility` is disabled, when
    /// `RUNE_NO_A11Y` is set, and in headless runs until set via
    /// [`Runtime::set_system_screen_reader`](crate::Runtime::set_system_screen_reader). Matches
    /// [`Tx::system_screen_reader`](crate::Tx::system_screen_reader).
    ///
    /// Lazy read-tracked: views, `memo`, and `region` scopes that read this rebuild automatically
    /// when the flag flips, while unrelated memos and non-reading views incur zero extra commits.
    ///
    /// # `a11y_active()` / `assistive_technology()` vs `system_screen_reader()`
    ///
    /// [`Self::a11y_active`] and [`Tx::assistive_technology`](crate::Tx::assistive_technology)
    /// fire for *any* assistive, inspection, or automation client reading the tree, and are always
    /// `true` on `wasm32`. Use them to gate accessibility-only proxy nodes or announcement text
    /// formatting. Use `system_screen_reader()` when adapting presentation for a screen reader;
    /// on the web, pair an explicit app-level setting with
    /// [`Self::system_reduced_motion`] and [`Self::system_increased_contrast`].
    ///
    /// # Reader-mode / transcript pattern
    ///
    /// Keep reader mode app-level (for example an `Auto` / `On` / `Off` preference whose `Auto`
    /// arm reads `cx.system_screen_reader()`):
    ///
    /// - Reduce decorative motion with `cx.reduced_motion(reader || cx.system_reduced_motion())`
    ///   (WCAG 2.2 SC 2.2.2, 2.3.3).
    /// - Structure long-form transcripts with [`El::role`](crate::El::role) (`"document"`,
    ///   `"feed"`, or `"log"` containing `"article"` turns) and contiguous `"heading"`
    ///   [`El::level`](crate::El::level) values without skipped levels (WCAG 2.2 SC 1.3.1, 2.4.6).
    /// - Keep controls keyboard-reachable with visible focus (WCAG 2.2 SC 2.4.7), and send dynamic
    ///   status updates through [`Tx::announce`](crate::Tx::announce) or
    ///   [`El::live_region`](crate::El::live_region) (mapped to UIA, AT-SPI, `NSAccessibility`,
    ///   and Web `aria-live`; WCAG 2.2 SC 4.1.3).
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, col, el, text};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     let reader = cx.system_screen_reader();
    ///     cx.reduced_motion(reader || cx.system_reduced_motion());
    ///     col()
    ///         .role("log")
    ///         .child(text("Session").role("heading").level(1))
    ///         .child(el().role("article").child(text(if reader { "Plain" } else { "Rich" })))
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// rt.frame(0.0);
    /// assert!(!rt.system_screen_reader());
    /// rt.set_system_screen_reader(true);
    /// assert!(rt.system_screen_reader());
    /// ```
    #[inline(always)]
    pub fn system_screen_reader(&self) -> bool { self.core.system_screen_reader() }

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
