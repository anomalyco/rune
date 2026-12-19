//! A window's split layout: a resizable, collapsible sidebar, the main pane under a toolbar,
//! and an optional inspector, with the title bar region cleared for the traffic lights.

use std::rc::Rc;
use std::time::Duration;

use rune::{Color, Curve, Direction, Easing, El, LayoutHandler, StateAccess, Transition, Tx, col, el, memo, row};
use rune_headless::split_drag::DragDirection;

use super::pane::{PaneMotion, PaneState, Peek, SidebarPeek};
use super::toolbar::{Toolbar, toolbar_height};
use crate::{ControlSize, IconButton, IconButtonVariant, Kit};

mod narrow;
mod page;
mod slot;
use narrow::{NarrowToggleCtx, PaneInput, available_main_width, resolve_effective_panes, shell_width_cell};
pub use page::Page;
use slot::{
    Contents, Dock, ErasedPaneAccess, ErasedWidthHandler, NarrowResizeCfg, bind_peek_hover,
    bind_shell_clears, bind_sidebar_toggle, dock, erase_access, erase_width_handler,
};

#[derive(Clone, Copy)]
enum PeekHover {
    Open(u8),
    Hold(u8),
}

/// Resolved keyboard and range stepping settings for a pane's resize grip.
#[derive(Clone, Copy)]
struct GripStep {
    tab_stop: bool,
    fine: f32,
    coarse: f32,
}

/// The resize grip's width, straddling nothing: it sits inside the pane's edge.
const GRIP: f32 = 6.0;
const DEFAULT_SIDEBAR_GRIP_LABEL: &str = "Resize sidebar";
const DEFAULT_INSPECTOR_GRIP_LABEL: &str = "Resize inspector";

struct Pane {
    state: PaneState,
    access: ErasedPaneAccess,
    content: El,
}

/// Where the sidebar's toggle button sits and how it looks:
/// `SidebarToggle::new().size(ControlSize::Large).past_lights(16.0).in_header()`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SidebarToggle {
    size: ControlSize,
    past_lights: f32,
    edge: f32,
    gap: f32,
    in_header: bool,
    unread: bool,
    shortcut: Option<&'static str>,
    show_label: Option<&'static str>,
    hide_label: Option<&'static str>,
}

const DEFAULT_TOGGLE_SHORTCUT: &str = if cfg!(target_os = "macos") { "⇧⌘B" } else { "Ctrl+Shift+B" };
const DEFAULT_SHOW_SIDEBAR: &str = "Show sidebar";
const DEFAULT_HIDE_SIDEBAR: &str = "Hide sidebar";
const DEFAULT_FRAME_INSET: f32 = 8.0;

impl SidebarToggle {
    /// A 24 point button 8 points past the traffic lights (12 from the window's edge when there
    /// are none), 8 points before the toolbar's first item while the sidebar is closed.
    pub fn new() -> SidebarToggle {
        SidebarToggle {
            size: ControlSize::Regular,
            past_lights: 8.0,
            edge: 12.0,
            gap: 8.0,
            in_header: false,
            unread: false,
            shortcut: Some(DEFAULT_TOGGLE_SHORTCUT),
            show_label: None,
            hide_label: None,
        }
    }
    /// The button's size: 16, 20, 24, 28 or 36 points by default (or the kit's
    /// [`IconButtonMetrics`](crate::IconButtonMetrics) when themed).
    pub fn size(mut self, s: ControlSize) -> Self {
        self.size = s;
        self
    }
    /// Points between the traffic lights and the button.
    pub fn past_lights(mut self, points: f32) -> Self {
        self.past_lights = points.max(0.0);
        self
    }
    /// Points from the window's leading edge when there are no traffic lights (full screen,
    /// and off macOS).
    pub fn edge(mut self, points: f32) -> Self {
        self.edge = points.max(0.0);
        self
    }
    /// Points between the button and what follows it in the title bar while the sidebar is
    /// closed.
    pub fn gap(mut self, points: f32) -> Self {
        self.gap = points.max(0.0);
        self
    }
    /// While the sidebar is open, the button sits at the end of the sidebar's title bar row
    /// instead of past the traffic lights, and travels between the two on the sidebar's spring.
    pub fn in_header(mut self) -> Self {
        self.in_header = true;
        self
    }
    /// Marks the button with a dot while the sidebar is closed (unread activity in it).
    pub fn unread(mut self, unread: bool) -> Self {
        self.unread = unread;
        self
    }
    /// The shortcut hint shown in the toggle button's tooltip (`"⇧⌘B"` on macOS,
    /// `"Ctrl+Shift+B"` elsewhere by default; pass `""` to omit).
    pub fn shortcut(mut self, shortcut: &'static str) -> Self {
        self.shortcut = (!shortcut.is_empty()).then_some(shortcut);
        self
    }
    /// Accessible name and tooltip text for the toggle button when the sidebar is closed
    /// (`show`) and open (`hide`), replacing `"Show sidebar"` and `"Hide sidebar"`. Empty or
    /// blank strings keep the default for that state.
    ///
    /// ```
    /// # use rune_kit_core::shell::SidebarToggle;
    /// # let _ =
    /// SidebarToggle::new().labels("显示侧边栏", "隐藏侧边栏")
    /// # ;
    /// ```
    pub fn labels(mut self, show: &'static str, hide: &'static str) -> Self {
        self.show_label = (!show.trim().is_empty()).then_some(show);
        self.hide_label = (!hide.trim().is_empty()).then_some(hide);
        self
    }
}

impl Default for SidebarToggle {
    fn default() -> Self {
        Self::new()
    }
}

/// The app shell: `SplitView::new(main).sidebar(..).toolbar(..).inspector(..)
/// .titlebar_inset(cx.titlebar_inset()).build(&kit)`.
///
/// The sidebar and inspector are flush panes on the window's deep background; the main pane is
/// a rounded card beside them, inset by [`Self::frame_inset`] where no pane borders it. A 48
/// point band across the top is the title bar: it drags the window, its leading end clears the
/// traffic lights (pass [`Cx::titlebar_inset`], 0 in full screen), and the sidebar's toggle
/// button sits just past them ([`SidebarToggle`]). Panes resize from their inner edge
/// (double-click resets the width, dragging below half the minimum collapses) and open and
/// close together on one spring ([`PaneMotion`]). Under Reduce Motion they snap. Widths and
/// open states live in the app's [`PaneState`]s. With [`SidebarPeek`], a closed sidebar slides
/// in over the content while the pointer rests at the window's edge.
///
/// The band's middle is 24 points down: place the traffic lights there with
/// `Chrome { traffic_lights: Some((16.0, 17.0)), .. }` (with [`Self::toolbar_in_panel`], the
/// frame inset further down).
///
/// [`Cx::titlebar_inset`]: rune::Cx::titlebar_inset
pub struct SplitView {
    main: El,
    sidebar: Option<Pane>,
    inspector: Option<Pane>,
    toolbar: Option<Toolbar>,
    titlebar: bool,
    window_drag: bool,
    inset: f32,
    show_toggle: bool,
    toggle_configured: bool,
    toggle: SidebarToggle,
    background: Option<Option<Color>>,
    frame: Option<f32>,
    flat: bool,
    in_panel: bool,
    padding: [f32; 2],
    motion: PaneMotion,
    peek: Option<SidebarPeek>,
    reduced: bool,
    grip_tab_stop: bool,
    grip_step: [f32; 2],
    sidebar_grip_label: Option<String>,
    inspector_grip_label: Option<String>,
    sidebar_region_label: Option<String>,
    inspector_region_label: Option<String>,
    sidebar_pane_key: Option<String>,
    main_pane_key: Option<String>,
    inspector_pane_key: Option<String>,
    sidebar_grip_key: Option<String>,
    inspector_grip_key: Option<String>,
    sidebar_toggle_key: Option<String>,
    on_sidebar_width_change: Option<ErasedWidthHandler>,
    on_inspector_width_change: Option<ErasedWidthHandler>,
    main_min_width: Option<f32>,
    key: Option<String>,
}

impl SplitView {
    pub fn new(main: El) -> SplitView {
        SplitView {
            main,
            sidebar: None,
            inspector: None,
            toolbar: None,
            titlebar: true,
            window_drag: true,
            inset: 0.0,
            show_toggle: true,
            toggle_configured: false,
            toggle: SidebarToggle::new(),
            background: None,
            frame: None,
            flat: false,
            in_panel: false,
            padding: [0.0; 2],
            motion: PaneMotion::new(),
            peek: None,
            reduced: false,
            grip_tab_stop: false,
            grip_step: [GRIP_STEP, GRIP_COARSE_STEP],
            sidebar_grip_label: None,
            inspector_grip_label: None,
            sidebar_region_label: None,
            inspector_region_label: None,
            sidebar_pane_key: None,
            main_pane_key: None,
            inspector_pane_key: None,
            sidebar_grip_key: None,
            inspector_grip_key: None,
            sidebar_toggle_key: None,
            on_sidebar_width_change: None,
            on_inspector_width_change: None,
            main_min_width: None,
            key: None,
        }
    }
    /// The leading pane. `access` finds its state in the app's; the grip and the toggle button
    /// write to it. `content` is usually a built `Sidebar`.
    pub fn sidebar<S: 'static>(mut self, state: &PaneState, access: impl for<'a> Fn(&'a mut S) -> &'a mut PaneState + 'static, content: El) -> Self {
        self.sidebar = Some(Pane { state: *state, access: erase_access(access), content });
        self
    }
    /// The trailing pane, resized from its leading edge.
    pub fn inspector<S: 'static>(mut self, state: &PaneState, access: impl for<'a> Fn(&'a mut S) -> &'a mut PaneState + 'static, content: El) -> Self {
        self.inspector = Some(Pane { state: *state, access: erase_access(access), content });
        self
    }
    /// The band above the main pane (and the inspector). Without one the band is empty and
    /// still drags the window.
    pub fn toolbar(mut self, t: Toolbar) -> Self {
        self.toolbar = Some(t);
        self
    }
    /// Points the traffic lights take at the window's leading edge: `Cx::titlebar_inset`.
    pub fn titlebar_inset(mut self, points: f32) -> Self {
        self.inset = points.max(0.0);
        self
    }
    /// Leaves out the sidebar's toggle button (the app shows its own, or none).
    pub fn hide_sidebar_toggle(mut self) -> Self {
        self.show_toggle = false;
        self
    }
    /// Controls whether the shell emits the default 48-point titlebar band (default `true`).
    /// When `false`, omits `sidebar-titlebar`, omits the empty toolbar/strip when no `toolbar`
    /// is supplied, starts `SidebarPeek` edge detection at `top`, and suppresses the default
    /// floating `sidebar-toggle` unless configured explicitly with [`Self::sidebar_toggle`].
    pub fn titlebar(mut self, on: bool) -> Self {
        self.titlebar = on;
        self
    }
    /// Controls whether the shell's built-in titlebar bands (`sidebar-titlebar`,
    /// `titlebar-strip`, and a default or unset [`Toolbar`]) drag the window (default `true`).
    /// A supplied [`Self::toolbar`] that calls [`Toolbar::window_drag`] keeps its own setting.
    pub fn window_drag(mut self, enabled: bool) -> Self {
        self.window_drag = enabled;
        self
    }
    /// Overrides the shell's outer background fill (default `Some(kit.c.bg_deep)`). Pass `None`
    /// to omit the fill so an enclosing surface shows through.
    pub fn background(mut self, color: Option<Color>) -> Self {
        self.background = Some(color);
        self
    }
    /// Omits the shell's outer background fill (shorthand for `.background(None)`).
    pub fn no_background(mut self) -> Self {
        self.background = Some(None);
        self
    }
    /// Where the sidebar's toggle button sits and how it looks.
    pub fn sidebar_toggle(mut self, t: SidebarToggle) -> Self {
        self.toggle = t;
        self.toggle_configured = true;
        self
    }
    /// The window background showing around the main pane where no pane borders it (default
    /// 8 points, or 0 points when [`Self::flat_main`] is enabled).
    pub fn frame_inset(mut self, points: f32) -> Self {
        self.frame = Some(points.max(0.0));
        self
    }
    /// Draws the main pane flat instead of as a rounded, bordered card: omits its corner
    /// radius and rounded clip, defaults [`Self::frame_inset`] to `0.0` unless set explicitly,
    /// and draws 1-point hairlines only on edges meeting an open pane or an outer toolbar band
    /// (`left` for an open sidebar, `right` for an open inspector, `top` when a toolbar sits
    /// above the pane). Default `false`.
    ///
    /// ```
    /// # use rune::el;
    /// # use rune_kit_core::{Kit, shell::{PaneState, SplitView}};
    /// # struct App { sidebar: PaneState }
    /// # let s = App { sidebar: PaneState::new(240.0) };
    /// # let (main, sidebar) = (el(), el());
    /// # let kit = Kit::neutral(true);
    /// # let _ =
    /// SplitView::new(main)
    ///     .sidebar(&s.sidebar, |s: &mut App| &mut s.sidebar, sidebar)
    ///     .flat_main(true)
    ///     .build(&kit)
    /// # ;
    /// ```
    pub fn flat_main(mut self, on: bool) -> Self {
        self.flat = on;
        self
    }
    /// Puts the toolbar inside the main pane, at its top, and insets the pane from the window's
    /// top too. The strip above it drags the window, and the sidebar's title bar row lines up
    /// with the toolbar.
    pub fn toolbar_in_panel(mut self) -> Self {
        self.in_panel = true;
        self
    }
    /// Points between the sidebar's edges and its contents: `start` at the window's edge, `end`
    /// at the main pane.
    pub fn sidebar_padding(mut self, start: f32, end: f32) -> Self {
        self.padding = [start.max(0.0), end.max(0.0)];
        self
    }
    /// How the panes open and close. Both move on the spring for the sidebar's width (the
    /// inspector's without one), so they move as one.
    pub fn pane_motion(mut self, m: PaneMotion) -> Self {
        self.motion = m;
        self
    }
    /// Lets the closed sidebar peek over the content.
    pub fn sidebar_peek(mut self, p: SidebarPeek) -> Self {
        self.peek = Some(p);
        self
    }
    /// Pass [`Cx::is_reduced_motion`]: fades replace the slides of the panes' contents and of
    /// a peek, as [`PaneMotion::reduced_motion_fade`] and [`SidebarPeek::reduced_motion_fade`]
    /// set. Widths snap under Reduce Motion either way.
    ///
    /// [`Cx::is_reduced_motion`]: rune::Cx::is_reduced_motion
    pub fn reduced_motion(mut self, reduced: bool) -> Self {
        self.reduced = reduced;
        self
    }
    /// Makes the sidebar and inspector resize grips keyboard Tab stops with a visible focus
    /// indicator. While focused, plain Left/Right resize by the fine step, Shift+Left/Right by
    /// the coarse step (inverting for the trailing pane and RTL so the separator moves in the
    /// arrow's direction), Home/Enter/Space reset to the default width, and End jumps to the
    /// maximum width. Default `false` (assistive technology still resizes grips via range
    /// actions).
    pub fn grip_tab_stop(mut self, on: bool) -> Self {
        self.grip_tab_stop = on;
        self
    }
    /// Points a focused grip resizes a pane by on plain (`fine`) and Shift-modified (`coarse`)
    /// Left/Right arrows, and the step reported for assistive technology (`fine`). Non-finite or
    /// non-positive `fine` falls back to `8.0`; non-finite or non-positive `coarse` falls back
    /// to `fine`. Default `(8.0, 32.0)`.
    pub fn grip_step(mut self, fine: f32, coarse: f32) -> Self {
        let fine = if fine.is_finite() && fine > 0.0 { fine } else { GRIP_STEP };
        let coarse = if coarse.is_finite() && coarse > 0.0 { coarse } else { fine };
        self.grip_step = [fine, coarse];
        self
    }
    /// Accessible names for the sidebar and inspector resize grips, replacing
    /// `"Resize sidebar"` and `"Resize inspector"`. Empty or blank strings keep the default for
    /// that grip.
    pub fn grip_labels(mut self, sidebar: impl Into<String>, inspector: impl Into<String>) -> Self {
        let sidebar = sidebar.into();
        let inspector = inspector.into();
        self.sidebar_grip_label = (!sidebar.trim().is_empty()).then_some(sidebar);
        self.inspector_grip_label = (!inspector.trim().is_empty()).then_some(inspector);
        self
    }
    /// Minimum width in points to reserve for the main pane before side panes step aside.
    ///
    /// When the shell is narrower than the docked panes plus `points`, `SplitView`
    /// non-destructively suppresses the inspector first and then the sidebar while preserving each
    /// [`PaneState::is_open`], so widening the viewport restores suppressed panes automatically.
    ///
    /// While narrow, pressing the sidebar toggle opens a floating peek overlay if
    /// [`Self::sidebar_peek`] is configured, or docks the sidebar and collapses the inspector
    /// otherwise; dragging a resize grip wider follows the same rule. Non-finite or non-positive
    /// values disable automatic suppression.
    pub fn main_min_width(mut self, points: f32) -> Self {
        self.main_min_width = (points.is_finite() && points > 0.0).then_some(points);
        self
    }
    /// Accessible names for the sidebar and inspector `role="region"` landmarks, replacing
    /// `"Sidebar"` and `"Inspector"`. Blank strings keep the default for that pane.
    pub fn region_labels(mut self, sidebar: impl Into<String>, inspector: impl Into<String>) -> Self {
        self.sidebar_region_label = crate::nonblank(sidebar);
        self.inspector_region_label = crate::nonblank(inspector);
        self
    }
    /// Element keys for the sidebar, main, and inspector pane slots (defaults `"sidebar-pane"`,
    /// `"main-pane"`, `"inspector-pane"`). Updates `focus_return` targets; blank keeps defaults.
    pub fn pane_keys(
        mut self,
        sidebar: impl Into<String>,
        main: impl Into<String>,
        inspector: impl Into<String>,
    ) -> Self {
        self.sidebar_pane_key = crate::nonblank(sidebar);
        self.main_pane_key = crate::nonblank(main);
        self.inspector_pane_key = crate::nonblank(inspector);
        self
    }
    /// Element keys for the sidebar and inspector resize grips (defaults `"sidebar-grip"` and
    /// `"inspector-grip"`). Blank strings keep the default for that grip.
    pub fn grip_keys(mut self, sidebar: impl Into<String>, inspector: impl Into<String>) -> Self {
        self.sidebar_grip_key = crate::nonblank(sidebar);
        self.inspector_grip_key = crate::nonblank(inspector);
        self
    }
    /// Element key for the floating sidebar toggle button (default `"sidebar-toggle"`), updating
    /// pane `focus_return` targets. Blank strings keep the default.
    pub fn sidebar_toggle_key(mut self, key: impl Into<String>) -> Self {
        self.sidebar_toggle_key = crate::nonblank(key);
        self
    }
    /// Called with the sidebar's new width after a user resize (drag, double-press reset,
    /// keyboard step, or assistive range change).
    pub fn on_sidebar_width_change<S: 'static>(self, f: impl Fn(&mut S, f32) + 'static) -> Self {
        self.on_sidebar_width_change_tx(move |s: &mut S, w, _| f(s, w))
    }
    /// [`Self::on_sidebar_width_change`] with access to the commit transaction [`Tx`].
    pub fn on_sidebar_width_change_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, f32, &mut Tx) + 'static,
    ) -> Self {
        self.on_sidebar_width_change = Some(erase_width_handler(f));
        self
    }
    /// Called with the inspector's new width after a user resize (drag, double-press reset,
    /// keyboard step, or assistive range change).
    pub fn on_inspector_width_change<S: 'static>(self, f: impl Fn(&mut S, f32) + 'static) -> Self {
        self.on_inspector_width_change_tx(move |s: &mut S, w, _| f(s, w))
    }
    /// [`Self::on_inspector_width_change`] with access to the commit transaction [`Tx`].
    pub fn on_inspector_width_change_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, f32, &mut Tx) + 'static,
    ) -> Self {
        self.on_inspector_width_change = Some(erase_width_handler(f));
        self
    }
    /// Sets the shell root element's key (default `"shell"`). Give each `SplitView` in the same
    /// window its own key when using [`Self::main_min_width`] so layout measurement and cached
    /// container widths scope independently to each instance. Blank strings keep `"shell"`.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = crate::nonblank(key);
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let t = self.toggle;
        let side = k.icon_button_metrics(t.size).size;
        let frame = self.frame.unwrap_or(if self.flat { 0.0 } else { DEFAULT_FRAME_INSET });
        let top = if self.in_panel { frame } else { 0.0 };
        let shell_key = self.key.unwrap_or_else(|| "shell".to_owned());
        let sb_pair = self.sidebar.as_ref().map(|p| (p.state, Rc::clone(&p.access)));
        let in_pair = self.inspector.as_ref().map(|p| (p.state, Rc::clone(&p.access)));
        let sidebar_state = sb_pair.as_ref().map(|(s, _)| *s);
        let inspector_state = in_pair.as_ref().map(|(s, _)| *s);
        let main_min = self.main_min_width;
        let shell_w_cell = main_min.map(|_| shell_width_cell(&shell_key));
        let sb_input = sidebar_state.map(|s| PaneInput {
            is_open: s.is_open(),
            width: s.width(),
            force_dock: s.is_narrow_docked() || (s.is_resizing() && !s.is_peeking()),
            narrow_docked: s.is_narrow_docked(),
        });
        let in_input = inspector_state.map(|s| PaneInput {
            is_open: s.is_open(),
            width: s.width(),
            force_dock: s.is_resizing(),
            narrow_docked: false,
        });
        let (effective, _) = if let (Some(min_main), Some(w_cell)) = (main_min, shell_w_cell.as_ref()) {
            let w_cell = Rc::clone(w_cell);
            memo::layout_with(&shell_key, move |r| {
                w_cell.set(r[2]);
                resolve_effective_panes(Some(r[2]), Some(min_main), frame, sb_input, in_input)
            })
            .unwrap_or_else(|| resolve_effective_panes(None, Some(min_main), frame, sb_input, in_input))
        } else {
            resolve_effective_panes(None, None, frame, sb_input, in_input)
        };
        let sidebar_open = effective.sidebar_open;
        let inspector_open = effective.inspector_open;
        let spring = self.motion.spring_for(k, sidebar_state.or(inspector_state).map_or(0.0, |s| s.width()));
        let lights = if self.inset > 0.0 { self.inset + t.past_lights } else { t.edge };
        let toggle = self.show_toggle && (self.titlebar || self.toggle_configured) && self.sidebar.is_some();
        let past_toggle = if toggle { lights + side + t.gap } else { lights };
        let peek = self.peek;
        let bg = self.background.unwrap_or(Some(c.bg_deep));
        let sidebar_pane_key = self.sidebar_pane_key.as_deref().unwrap_or("sidebar-pane");
        let main_pane_key = self.main_pane_key.as_deref().unwrap_or("main-pane");
        let inspector_pane_key = self.inspector_pane_key.as_deref().unwrap_or("inspector-pane");
        let sidebar_grip_key = self.sidebar_grip_key.as_deref().unwrap_or("sidebar-grip");
        let inspector_grip_key = self.inspector_grip_key.as_deref().unwrap_or("inspector-grip");
        let toggle_key = self.sidebar_toggle_key.as_deref().unwrap_or("sidebar-toggle");
        let d = Dock {
            k,
            spring,
            motion: self.motion,
            reduced: self.reduced,
            grip: GripStep { tab_stop: self.grip_tab_stop, fine: self.grip_step[0], coarse: self.grip_step[1] },
            sidebar_grip_label: self.sidebar_grip_label.as_deref(),
            inspector_grip_label: self.inspector_grip_label.as_deref(),
            sidebar_region_label: self.sidebar_region_label.as_deref(),
            inspector_region_label: self.inspector_region_label.as_deref(),
            main_pane_key,
            sidebar_grip_key,
            inspector_grip_key,
            sidebar_toggle_key: toggle_key,
            surface_bg: bg.unwrap_or(c.bg_deep),
        };

        let mut overlay = None;
        let mut zones = Vec::new();
        let sidebar = self.sidebar.map(|p| {
            let s = p.state;
            let open = sidebar_open;
            let shown = peek.is_some() && !open && s.is_peeking();
            let floating = peek.is_some() && s.peek_phase_for(open) != Peek::None;
            if toggle {
                let label = if open {
                    t.hide_label.unwrap_or(DEFAULT_HIDE_SIDEBAR)
                } else {
                    t.show_label.unwrap_or(DEFAULT_SHOW_SIDEBAR)
                };
                let mut button = IconButton::new(&super::SIDEBAR)
                    .variant(IconButtonVariant::GhostMuted)
                    .control_size(t.size)
                    .label(label)
                    .help(label);
                if let Some(sc) = t.shortcut {
                    button = button.shortcut(sc);
                }
                let mut button = button.build(k).expanded(open);
                if t.unread {
                    // A tween ends where it says; a spring's exit would run on unseen for a while.
                    let d = k.text_size(7.0);
                    let dot = el().key("sidebar-toggle-unread").size(d, d).radius(d / 2.0).fill(c.bg_accent);
                    let fade = Curve::tween(DOT_FADE, Easing::EASE_IN_OUT);
                    button = button.child(
                        dot.absolute(side - 1.5 - d / 2.0, 1.5 - d / 2.0)
                            .opacity(if open { 0.0 } else { 1.0 })
                            .opacity_motion(fade),
                    );
                }
                let x = if open && t.in_header { s.width() - self.padding[1] - side } else { lights };
                let toggle_ctx = NarrowToggleCtx {
                    sidebar: Rc::clone(&p.access),
                    inspector: in_pair.as_ref().map(|(_, a)| Rc::clone(a)),
                    shell_w: shell_w_cell.clone(),
                    main_min,
                    frame,
                    has_peek: peek.is_some(),
                    sidebar_effective_open: open,
                };
                let mut b = bind_sidebar_toggle(button, toggle_ctx)
                    .key(toggle_key)
                    .absolute(x, top + (toolbar_height(k) - side) / 2.0)
                    .motion(spring);
                if let Some(pk) = peek
                    && !open
                {
                    b = if shown {
                        bind_peek_hover(b, Rc::clone(&p.access), Duration::ZERO, pk.grace, PeekHover::Hold(PaneState::PEEK_TOGGLE))
                    } else {
                        bind_peek_hover(b, Rc::clone(&p.access), pk.toggle_delay, Duration::ZERO, PeekHover::Open(PaneState::PEEK_TOGGLE))
                    };
                }
                if floating {
                    b = b.raise();
                }
                overlay = Some(b);
            }
            let mut pane_hold: Option<Box<dyn FnOnce(El) -> El>> = None;
            if let Some(pk) = peek {
                let instant = Transition::none();
                if shown {
                    let hold = el().key("sidebar-peek-hold").pin(Some(0.0), Some(0.0), None, Some(0.0)).w(s.width() + pk.margin);
                    zones.push(bind_peek_hover(
                        hold.transition(instant),
                        Rc::clone(&p.access),
                        Duration::ZERO,
                        pk.grace,
                        PeekHover::Hold(PaneState::PEEK_HOLD),
                    ));
                    let pane_acc = Rc::clone(&p.access);
                    pane_hold = Some(Box::new(move |e: El| {
                        bind_peek_hover(e, pane_acc, Duration::ZERO, pk.grace, PeekHover::Hold(PaneState::PEEK_PANE))
                    }));
                } else if !open && !s.is_resizing() {
                    let default_below = if self.titlebar { top + toolbar_height(k) } else { top };
                    let below = pk.below.unwrap_or(default_below);
                    let edge = el().key("sidebar-peek-edge").pin(Some(0.0), Some(below), None, Some(0.0)).w(frame + pk.edge);
                    zones.push(bind_peek_hover(
                        edge.transition(instant),
                        Rc::clone(&p.access),
                        pk.edge_delay,
                        Duration::ZERO,
                        PeekHover::Open(0),
                    ));
                }
            }
            let band = self.titlebar.then(|| {
                // The title bar row clears the traffic lights, and the toggle wherever it floats.
                let clear = if toggle && (!open || !t.in_header) {
                    past_toggle
                } else if self.inset > 0.0 {
                    self.inset + t.past_lights
                } else {
                    0.0
                };
                let mut band = row()
                    .key("sidebar-titlebar")
                    .w_full()
                    .h(top + toolbar_height(k))
                    .pt(top)
                    .center_y()
                    .child(el().key("sidebar-titlebar-clear").w((clear - self.padding[0]).max(0.0)).motion(spring).a11y_hidden());
                if toggle && t.in_header {
                    band = band.child(el().key("sidebar-spacer").grow(1.0).a11y_hidden()).child(el().key("sidebar-toggle-slot").w(side).ml(8.0).a11y_hidden());
                }
                if self.window_drag { band.window_drag() } else { band }
            });
            let content = Contents {
                pad: self.padding,
                slide: peek.is_some(),
                peek,
                band,
                hold: pane_hold,
                effective_open: open,
                narrow: NarrowResizeCfg {
                    other: in_pair.as_ref().map(|(_, a)| Rc::clone(a)),
                    other_effective_open: inspector_open,
                    has_peek: peek.is_some(),
                    shell_w: shell_w_cell.clone(),
                    main_min,
                    frame,
                },
                on_width_change: self.on_sidebar_width_change,
            };
            dock(&d, sidebar_pane_key, p, true, content)
        });
        let has_toolbar = self.toolbar.is_some();
        let (toolbar, above) = if self.titlebar || has_toolbar {
            let tb = self
                .toolbar
                .unwrap_or_default()
                .default_window_drag(self.window_drag)
                .padding(if sidebar_open { 12.0 } else if self.in_panel { (past_toggle - frame).max(12.0) } else { past_toggle })
                .build(k)
                .motion(spring);
            if self.in_panel { (Some(tb), None) } else { (None, Some(tb)) }
        } else {
            (None, None)
        };
        let mut card = col()
            .key(main_pane_key)
            .role("main")
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .ml(if sidebar_open { 0.0 } else { frame })
            .mr(if inspector_open { 0.0 } else { frame })
            .mb(frame)
            .fill(c.bg_base)
            .motion(spring)
            .children(toolbar)
            .child(self.main.grow(1.0).min_h(0.0));
        if self.flat {
            let sides = [
                if !self.in_panel && has_toolbar { 1.0 } else { 0.0 },
                if inspector_open { 1.0 } else { 0.0 },
                0.0,
                if sidebar_open { 1.0 } else { 0.0 },
            ];
            if sides.iter().any(|&w| w > 0.0) {
                card = card.border_sides(sides, c.border_muted);
            }
        } else {
            card = card.radius(k.radius.lg).border(1.0, c.border_muted).clip_rounded(k.radius.lg);
        }
        let mut below = row().key("main-row").w_full().grow(1.0).min_h(0.0).motion(spring).child(card);
        if let Some(p) = self.inspector {
            let content = Contents {
                pad: [0.0; 2],
                slide: false,
                peek: None,
                band: None,
                hold: None,
                effective_open: inspector_open,
                narrow: NarrowResizeCfg {
                    other: sb_pair.as_ref().map(|(_, a)| Rc::clone(a)),
                    other_effective_open: sidebar_open,
                    has_peek: peek.is_some(),
                    shell_w: shell_w_cell.clone(),
                    main_min,
                    frame,
                },
                on_width_change: self.on_inspector_width_change,
            };
            below = below.child(dock(&d, inspector_pane_key, p, false, content));
        }
        let strip = (self.in_panel && (self.titlebar || has_toolbar)).then(|| {
            let s = el().key("titlebar-strip").w_full().h(frame);
            if self.window_drag { s.window_drag() } else { s }
        });
        let main = col().key("main-column").grow(1.0).min_w(0.0).h_full().motion(spring).children(above).children(strip).child(below);
        let mut split = row().key("split").w_full().h_full().motion(spring);
        if let Some(s) = sidebar {
            split = split.child(s);
        }
        let mut root = el().key(shell_key).w_full().h_full().child(split.child(main)).children(zones);
        if let Some(bg) = bg {
            root = root.fill(bg);
        }
        if let Some(o) = overlay {
            root = root.child(o);
        }
        if let (Some(min_main), Some(w_cell)) = (main_min, shell_w_cell) {
            let sb_clear = sb_pair.as_ref().map(|(_, a)| Rc::clone(a));
            root = root.on_layout_handler(LayoutHandler::from_erased(
                move |s: StateAccess<'_>, rect: [f32; 4], tx| {
                    w_cell.set(rect[2]);
                    let mut cleared = false;
                    if let Some(sb_acc) = &sb_clear {
                        let sb = sb_acc(s);
                        if sb.is_open()
                            && (sb.is_narrow_docked() || sb.is_peeking())
                            && available_main_width(rect[2], frame, true, sb.width(), false, 0.0) >= min_main
                        {
                            cleared = sb.clear_narrow_overrides();
                        }
                    }
                    if !cleared {
                        tx.live_only();
                    }
                },
            ));
        }
        bind_shell_clears(root, sb_pair, in_pair)
    }
}

/// Resolves a pane grip's horizontal drag direction for the element's layout direction so both
/// pointer drags and Left/Right arrow keys move the separator in the visual direction.
#[inline]
fn grip_direction(leading: bool, direction: Direction) -> DragDirection {
    DragDirection::from_reversed(!leading ^ (direction == Direction::Rtl))
}

const DOT_FADE: f32 = 0.15;
/// Points one increment from assistive technology (or a plain arrow) widens a pane by default.
const GRIP_STEP: f32 = 8.0;
/// Points one Shift-arrow widens a pane by default.
const GRIP_COARSE_STEP: f32 = GRIP_STEP * 4.0;

#[cfg(test)]
mod tests {
    use super::{Direction, DragDirection, grip_direction};

    #[test]
    fn grip_direction_flips_horizontal_direction_only_in_rtl() {
        // Leading sidebar grip: widens rightward in LTR, leftward in RTL.
        assert_eq!(grip_direction(true, Direction::Ltr), DragDirection::Forward);
        assert_eq!(grip_direction(true, Direction::Auto), DragDirection::Forward);
        assert_eq!(grip_direction(true, Direction::Rtl), DragDirection::Reversed);
        // Trailing inspector grip: widens leftward in LTR, rightward in RTL.
        assert_eq!(grip_direction(false, Direction::Ltr), DragDirection::Reversed);
        assert_eq!(grip_direction(false, Direction::Auto), DragDirection::Reversed);
        assert_eq!(grip_direction(false, Direction::Rtl), DragDirection::Forward);
    }

    fn probe_drag<S: 'static>(rt: &mut rune::Runtime<S>, x: f32, y: f32) -> Option<rune::TitlebarAction> {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        let mut action = rt.take_titlebar_action();
        if action.is_none() {
            rt.pointer_move(x + 10.0, y);
            action = rt.take_titlebar_action();
        }
        rt.pointer_up(x, y);
        rt.frame(1.0);
        action
    }

    #[test]
    fn split_view_page_and_toolbar_window_drag_opt_out_and_propagation() {
        use rune::{Cx, Env, Runtime, TitlebarAction, col, el};
        use super::{Page, PaneState, SplitView, Toolbar};
        use crate::Kit;

        struct S {
            sidebar: PaneState,
            split_drag: Option<bool>,
            toolbar_drag: Option<bool>,
            with_toolbar: bool,
            with_titlebar: bool,
            drag_first: bool,
        }
        fn view(s: &S, _: &mut Cx<S>) -> rune::El {
            let k = Kit::neutral(true);
            let mut split = SplitView::new(col().key("body").w_full().h_full())
                .sidebar(&s.sidebar, |s: &mut S| &mut s.sidebar, col().key("side"))
                .titlebar(s.with_titlebar)
                .toolbar_in_panel()
                .frame_inset(10.0)
                .reduced_motion(true);
            let build_tb = || {
                let tb = Toolbar::new().title("Docs");
                match s.toolbar_drag {
                    Some(on) => tb.window_drag(on),
                    None => tb,
                }
            };
            if s.drag_first {
                if let Some(on) = s.split_drag { split = split.window_drag(on); }
                if s.with_toolbar { split = split.toolbar(build_tb()); }
            } else {
                if s.with_toolbar { split = split.toolbar(build_tb()); }
                if let Some(on) = s.split_drag { split = split.window_drag(on); }
            }
            split.build(&k)
        }

        let mut rt = Runtime::new(
            S {
                sidebar: PaneState::new(240.0),
                split_drag: None,
                toolbar_drag: None,
                with_toolbar: true,
                with_titlebar: true,
                drag_first: false,
            },
            view,
            (800.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(true);
        rt.frame(0.0);

        let drag = Some(TitlebarAction::Drag);
        // Default: sidebar-titlebar, titlebar-strip, and toolbar all drag the window.
        assert_eq!(probe_drag(&mut rt, 180.0, 24.0), drag, "default sidebar-titlebar drags");
        assert_eq!(probe_drag(&mut rt, 400.0, 5.0), drag, "default titlebar-strip drags");
        assert_eq!(probe_drag(&mut rt, 320.0, 34.0), drag, "default toolbar drags");

        // SplitView::window_drag(false) disables all three regardless of builder order.
        for drag_first in [false, true] {
            rt.update(|s, tx| {
                s.split_drag = Some(false);
                s.toolbar_drag = None;
                s.with_toolbar = true;
                s.drag_first = drag_first;
                tx.instant();
            });
            rt.frame(0.0);
            assert_eq!(probe_drag(&mut rt, 180.0, 24.0), None);
            assert_eq!(probe_drag(&mut rt, 400.0, 5.0), None);
            assert_eq!(probe_drag(&mut rt, 320.0, 34.0), None);
        }

        // Default (omitted) empty toolbar also inherits SplitView::window_drag(false).
        rt.update(|s, tx| { s.with_toolbar = false; tx.instant(); });
        rt.frame(0.0);
        assert_eq!(probe_drag(&mut rt, 180.0, 24.0), None);
        assert_eq!(probe_drag(&mut rt, 400.0, 5.0), None);
        assert_eq!(probe_drag(&mut rt, 320.0, 34.0), None);

        // Explicit Toolbar::window_drag(true) overrides SplitView::window_drag(false).
        rt.update(|s, tx| { s.with_toolbar = true; s.toolbar_drag = Some(true); tx.instant(); });
        rt.frame(0.0);
        assert_eq!(probe_drag(&mut rt, 180.0, 24.0), None);
        assert_eq!(probe_drag(&mut rt, 400.0, 5.0), None);
        assert_eq!(probe_drag(&mut rt, 320.0, 34.0), drag);

        // Explicit Toolbar::window_drag(false) overrides default draggable SplitView.
        rt.update(|s, tx| { s.split_drag = None; s.toolbar_drag = Some(false); tx.instant(); });
        rt.frame(0.0);
        assert_eq!(probe_drag(&mut rt, 180.0, 24.0), drag);
        assert_eq!(probe_drag(&mut rt, 400.0, 5.0), drag);
        assert_eq!(probe_drag(&mut rt, 320.0, 34.0), None);

        // SplitView::titlebar(false).window_drag(false) disables drag on a supplied toolbar too.
        rt.update(|s, tx| { s.with_titlebar = false; s.split_drag = Some(false); s.toolbar_drag = None; tx.instant(); });
        rt.frame(0.0);
        assert_eq!(probe_drag(&mut rt, 320.0, 34.0), None);

        // Page forwards window_drag(false) and preserves explicit Toolbar::window_drag(true).
        let run_page = |page_drag: Option<bool>, tb_drag: Option<bool>| {
            let mut prt = Runtime::new(
                (page_drag, tb_drag),
                |&(page_drag, tb_drag): &(Option<bool>, Option<bool>), _: &mut Cx<(Option<bool>, Option<bool>)>| {
                    let k = Kit::neutral(true);
                    let mut p = Page::new(el().w_full().h_full()).toolbar_in_panel().frame_inset(10.0);
                    if let Some(on) = page_drag { p = p.window_drag(on); }
                    if let Some(on) = tb_drag { p = p.toolbar(Toolbar::new().title("Settings").window_drag(on)); }
                    else { p = p.title("Settings"); }
                    p.build(&k)
                },
                (600.0, 300.0),
                Env::new(true, 1.0),
            );
            prt.frame(0.0);
            (probe_drag(&mut prt, 120.0, 5.0), probe_drag(&mut prt, 120.0, 34.0))
        };
        assert_eq!(run_page(None, None), (drag, drag));
        assert_eq!(run_page(Some(false), None), (None, None));
        assert_eq!(run_page(Some(false), Some(true)), (None, drag));
        assert_eq!(run_page(None, Some(false)), (drag, None));

        // Standalone Toolbar defaults to draggable and honors window_drag(false).
        let run_tb = |tb_drag: Option<bool>| {
            let mut trt = Runtime::new(
                tb_drag,
                |&tb_drag: &Option<bool>, _: &mut Cx<Option<bool>>| {
                    let k = Kit::neutral(true);
                    let tb = Toolbar::new().title("Solo");
                    col().w_full().child(match tb_drag { Some(on) => tb.window_drag(on), None => tb }.build(&k))
                },
                (400.0, 120.0),
                Env::new(true, 1.0),
            );
            trt.frame(0.0);
            probe_drag(&mut trt, 40.0, 24.0)
        };
        assert_eq!(run_tb(None), drag);
        assert_eq!(run_tb(Some(false)), None);
        assert_eq!(run_tb(Some(true)), drag);
    }
}
