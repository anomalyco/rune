//! A desktop app's shell: [`SplitView`] (sidebar, main pane, inspector, title bar band) with
//! its [`SidebarToggle`], [`PaneMotion`] and [`SidebarPeek`] settings, [`Toolbar`], [`Sidebar`]
//! with [`SidebarSection`], [`SidebarHeader`] and [`SidebarRow`], and the app-owned
//! [`PaneState`] behind each resizable pane and [`Reorder`] behind a list's drag to reorder;
//! a [`TabStrip`] with the app-owned [`TabDragState`] behind its gestures, and the
//! [`WindowTitlebar`] band it sits in.
//!
//! The module uses only rune's and rune-kit's public API.

#[cfg(feature = "shell-layout")]
mod dock;
#[cfg(feature = "shell-layout")]
mod master_detail;
#[cfg(feature = "shell-layout")]
mod navigation_stack;
#[cfg(feature = "shell-layout")]
mod pane;
#[cfg(feature = "shell-layout")]
mod reorder;
#[cfg(feature = "shell-layout")]
mod sidebar;
#[cfg(feature = "shell-layout")]
mod split;
#[cfg(feature = "shell-layout")]
mod split_pane;
mod tab_strip;
mod titlebar;
#[cfg(feature = "shell-layout")]
mod toolbar;

#[cfg(feature = "shell-layout")]
pub use dock::{
    DEFAULT_EDGE_FRACTION, DEFAULT_LEAF_SPLIT_RATIO, DEFAULT_MAX_RATIO, DEFAULT_MIN_RATIO,
    DEFAULT_OUTER_EDGE_FRACTION, DEFAULT_SPLIT_RATIO, Dock, DockAxis, DockBranch, DockDropPreview,
    DockDropTarget, DockEdge, DockLayout, DockNode, DockOutcome, DockPath, DockZoneConfig,
    clamp_dock_ratio, hit_test_leaf, hit_test_outer_edge, preview_rect, resolve_drop_target,
};
#[cfg(feature = "shell-layout")]
pub use master_detail::MasterDetail;
#[cfg(feature = "shell-layout")]
pub use navigation_stack::{
    DEFAULT_COMMIT_PROGRESS, DEFAULT_COMMIT_VELOCITY, DEFAULT_EDGE_WIDTH,
    DEFAULT_MAX_SCRIM_OPACITY, DEFAULT_MIN_FLICK_PROGRESS, DEFAULT_TRANSITION_SECS,
    DEFAULT_UNDERLAY_PARALLAX, NAV_BAR_HEIGHT, NavigationDirection, NavigationEffect,
    NavigationEvent, NavigationKeyAction, NavigationOffsets, NavigationPage, NavigationPhase,
    NavigationSizing, NavigationStack, NavigationStackState, NavigationSwipeConfig,
    decode_navigation_key, page_offsets,
};
#[cfg(feature = "shell-layout")]
pub use pane::{PaneMotion, PaneState, SidebarPeek, is_sidebar_toggle};
#[cfg(feature = "shell-layout")]
pub use reorder::{Reorder, ReorderLanding};
#[cfg(feature = "shell-layout")]
pub use sidebar::{INDENT, ROW_HEIGHT, RowStatus, Sidebar, SidebarHeader, SidebarRow, SidebarSection};
#[cfg(feature = "shell-layout")]
pub use split::{Page, SidebarToggle, SplitView};
#[cfg(feature = "shell-layout")]
pub use split_pane::{MinApplies, SplitAxis, SplitPane};
pub use tab_strip::{BAND_PAST, TabBreak, TabDensity, TabDragMode, TabDragPhase, TabDragState, TabDropOnto, TabGroup, TabGroupDragMode, TabGroupDragPhase, TabGroupReorder, TabGroupTearMove, TabGroupTearOut, TabItem, TabItemStatus, TabOrientation, TabOverflow, TabReorder, TabSlot, TabStrip, TabTearMove, TabTearOut, TabWords, TearOutSpec};
pub use titlebar::WindowTitlebar;
#[cfg(feature = "shell-layout")]
pub use toolbar::{TOOLBAR_HEIGHT, Toolbar, toolbar_height};

use rune::Icon;

/// The sidebar toggle's glyph: a window with its leading pane drawn in.
pub static SIDEBAR: Icon = Icon {
    name: "kit-sidebar",
    view: 16.0,
    body: r#"<rect x="2" y="3" width="12" height="10" rx="2" stroke="currentColor" stroke-width="1" fill="none"/><path d="M6 3.5V12.5" stroke="currentColor" stroke-width="1"/>"#,
};
/// The inspector toggle's glyph: the same window with its trailing pane drawn in.
pub static INSPECTOR: Icon = Icon {
    name: "kit-inspector",
    view: 16.0,
    body: r#"<rect x="2" y="3" width="12" height="10" rx="2" stroke="currentColor" stroke-width="1" fill="none"/><path d="M10 3.5V12.5" stroke="currentColor" stroke-width="1"/>"#,
};
