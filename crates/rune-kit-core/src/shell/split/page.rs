//! A full-window screen sharing [`SplitView`]'s title bar geometry and content card.

use rune::El;

use super::{SidebarToggle, SplitView};
use crate::Kit;
use crate::shell::toolbar::Toolbar;

/// A full-window screen without side panes — a settings page, lock screen or onboarding view
/// in the same window as a [`SplitView`]. Shares [`SplitView`]'s title bar height, traffic-light
/// clearance, window-drag band and framed content card so switching screens matches pixel for
/// pixel: `Page::new(content).title("Settings").leading(back).trailing(done).titlebar_inset(cx.titlebar_inset()).build(&kit)`.
pub struct Page {
    split: SplitView,
    toolbar: Toolbar,
    toggle: SidebarToggle,
}

impl Page {
    pub fn new(main: El) -> Page {
        Page {
            split: SplitView::new(main).hide_sidebar_toggle(),
            toolbar: Toolbar::new(),
            toggle: SidebarToggle::new(),
        }
    }
    /// A centred title in the toolbar band.
    pub fn title(self, t: impl Into<String>) -> Self {
        Self { toolbar: self.toolbar.title(t), ..self }
    }
    /// The toolbar's centre slot (replaces [`Self::title`]).
    pub fn center(self, e: El) -> Self {
        Self { toolbar: self.toolbar.center(e), ..self }
    }
    /// Adds a leading control to the toolbar (a Back button, say), placed past the traffic lights.
    pub fn leading(self, e: El) -> Self {
        Self { toolbar: self.toolbar.leading(e), ..self }
    }
    /// Adds a trailing control to the toolbar.
    pub fn trailing(self, e: El) -> Self {
        Self { toolbar: self.toolbar.trailing(e), ..self }
    }
    /// Replaces the toolbar with a pre-built [`Toolbar`].
    pub fn toolbar(self, t: Toolbar) -> Self {
        Self { toolbar: t, ..self }
    }
    /// Points the traffic lights take at the window's leading edge: `Cx::titlebar_inset`.
    pub fn titlebar_inset(self, points: f32) -> Self {
        Self { split: self.split.titlebar_inset(points), ..self }
    }
    /// Points past the traffic lights (or the window's edge in full screen) where the toolbar's
    /// leading slot starts, matching [`SplitView::sidebar_toggle`].
    pub fn past_lights(self, past_lights: f32, edge: f32) -> Self {
        Self { toggle: self.toggle.past_lights(past_lights).edge(edge), ..self }
    }
    /// The window background showing around the content pane (default 8 points, or 0 points
    /// when [`Self::flat_main`] is enabled, matching [`SplitView::frame_inset`]).
    pub fn frame_inset(self, points: f32) -> Self {
        Self { split: self.split.frame_inset(points), ..self }
    }
    /// Draws the content pane flat instead of as a rounded card, matching
    /// [`SplitView::flat_main`].
    ///
    /// ```
    /// # use rune::el;
    /// # use rune_kit_core::{Kit, shell::Page};
    /// # let body = el();
    /// # let kit = Kit::neutral(true);
    /// # let _ =
    /// Page::new(body).title("Settings").flat_main(true).build(&kit)
    /// # ;
    /// ```
    pub fn flat_main(self, on: bool) -> Self {
        Self { split: self.split.flat_main(on), ..self }
    }
    /// Puts the toolbar inside the framed content pane at its top, matching
    /// [`SplitView::toolbar_in_panel`].
    pub fn toolbar_in_panel(self) -> Self {
        Self { split: self.split.toolbar_in_panel(), ..self }
    }

    pub fn build(self, k: &Kit) -> El {
        self.split.toolbar(self.toolbar).sidebar_toggle(self.toggle).build(k)
    }
}
