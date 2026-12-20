//! Composable headless [`Tabs`] primitive with WAI-ARIA `tablist` / `tab` / `tabpanel` roles,
//! horizontal or vertical roving focus, automatic or manual activation, disabled-tab skipping,
//! and custom caller-supplied visuals.

use std::rc::Rc;

use rune::{
    El, FocusGroupAxis, Key, KeyEvent, KeyHandler, Mods, Orientation, StateAccess, Tx, TxHandler,
    col, el, row,
};

use super::controls::swallow_aria_disabled_activate;
use super::popover::{apply_opt, builder_setters, handler_pair_setters};
use super::roving::{RovingAxis, RovingFocus, RovingOutcome};
use super::tab_strip::{aria_tab, select_tab_index};
use crate::{ItemHandler, nonblank};

type RenderTab = Box<dyn Fn(TabState<'_>) -> El>;

pub(crate) enum TabSelection {
    /// Selects the index when in bounds and enabled, else falls back to the first enabled tab.
    Index(usize),
    /// Preserves the caller's exact optional index (`None` leaves all tabs unselected).
    Exact(Option<usize>),
}

impl TabSelection {
    pub(crate) fn resolve(
        self,
        count: usize,
        is_disabled: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        match self {
            Self::Index(idx) => select_tab_index(count, Some(idx), is_disabled),
            Self::Exact(idx) => idx.filter(|&i| i < count),
        }
    }
}

pub(crate) struct NavMeta {
    pub(crate) id: String,
    pub(crate) key: String,
    pub(crate) label: String,
    pub(crate) disabled: bool,
    pub(crate) pinned: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct TabRovingConfig {
    pub(crate) axis: RovingAxis,
    pub(crate) wrap: bool,
    pub(crate) activation: TabActivation,
    pub(crate) consume_cross_axis: bool,
}

pub(crate) fn orientation_to_axis(orientation: Orientation) -> RovingAxis {
    match orientation {
        Orientation::Horizontal => RovingAxis::Horizontal,
        Orientation::Vertical => RovingAxis::Vertical,
    }
}

fn axis_to_focus_group(axis: RovingAxis) -> FocusGroupAxis {
    match axis {
        RovingAxis::Horizontal => FocusGroupAxis::Horizontal,
        RovingAxis::Vertical => FocusGroupAxis::Vertical,
        RovingAxis::Both => FocusGroupAxis::Both,
    }
}

pub(crate) fn prepare_tablist(
    tablist: Option<El>,
    key: &str,
    orientation: Orientation,
    activation: TabActivation,
    axis: RovingAxis,
    wrap: bool,
    label: Option<String>,
) -> El {
    let mut list = tablist.unwrap_or_else(|| match orientation {
        Orientation::Horizontal => row(),
        Orientation::Vertical => col(),
    });
    if list.key_ref().is_none() && !key.is_empty() {
        list = list.key([key, "-tablist"].concat());
    }
    list = list
        .role("tablist")
        .orientation(orientation)
        .focus_group()
        .focus_group_axis(axis_to_focus_group(axis))
        .focus_group_wrap(wrap);
    if activation == TabActivation::Manual {
        list = list.no_focus_follows();
    }
    apply_opt!(list; label => label);
    list
}

pub(crate) fn ensure_tab_key(el: El, base_key: &str, index: usize) -> (El, String) {
    match el.key_ref().map(str::to_owned) {
        Some(key) => (el, key),
        None => {
            let key = format!("{base_key}-tab-{index}");
            (el.key(key.clone()), key)
        }
    }
}

pub(crate) fn focused_nav_index(meta: &[NavMeta], tx: &Tx) -> Option<usize> {
    tx.focused()
        .and_then(|k| meta.iter().position(|m| m.key == k))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_roving_key(
    meta: &[NavMeta],
    active: Option<usize>,
    axis: RovingAxis,
    wrap: bool,
    space_activates: bool,
    type_ahead: bool,
    ev: &KeyEvent,
    tx: &Tx,
) -> RovingOutcome {
    RovingFocus::new()
        .axis(axis)
        .wrap(wrap)
        .space_activates(space_activates)
        .type_ahead_enabled(type_ahead)
        .active(active)
        .handle_key(
            ev,
            tx.key_direction(),
            tx.clock(),
            meta.len(),
            |i| meta[i].label.as_str(),
            |i| meta[i].disabled,
        )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn step_tab_roving_aria(
    meta: &[NavMeta],
    aria_disabled: &[bool],
    return_activates: &[bool],
    focused_idx: Option<usize>,
    cfg: TabRovingConfig,
    on_select: Option<&ItemHandler>,
    s: StateAccess<'_>,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    let is_aria_disabled = |idx: usize| aria_disabled.get(idx).copied().unwrap_or(false);
    let allows_return = |idx: usize| return_activates.get(idx).copied().unwrap_or(true);
    match run_roving_key(meta, focused_idx, cfg.axis, cfg.wrap, true, false, ev, tx) {
        RovingOutcome::Moved(idx) => {
            tx.focus(meta[idx].key.clone(), true);
            if cfg.activation == TabActivation::Automatic
                && !is_aria_disabled(idx)
                && let Some(cb) = on_select
            {
                cb(s, idx, &meta[idx].id, tx);
            }
            true
        }
        RovingOutcome::Activate(idx) => {
            if ev.key == Key::Enter && !allows_return(idx) {
                false
            } else if is_aria_disabled(idx) {
                tx.live_only();
                true
            } else if let Some(cb) = on_select {
                cb(s, idx, &meta[idx].id, tx);
                true
            } else {
                false
            }
        }
        RovingOutcome::Escape | RovingOutcome::Ignored => {
            cfg.consume_cross_axis
                && ev.mods == Mods::default()
                && match cfg.axis {
                    RovingAxis::Horizontal => matches!(ev.key, Key::Up | Key::Down),
                    RovingAxis::Vertical => matches!(ev.key, Key::Left | Key::Right),
                    RovingAxis::Both => false,
                }
        }
    }
}

/// How arrow keys inside a [`Tabs`] tablist change selection (WAI-ARIA Tabs Pattern).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TabActivation {
    /// Moving focus with arrow / Home / End keys selects the newly focused tab immediately.
    #[default]
    Automatic,
    /// Arrow / Home / End keys move focus only; `Enter` or `Space` selects the focused tab.
    Manual,
}

/// State passed to [`Tabs::render_tab`] for each tab trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabState<'a> {
    /// Zero-based index of the tab.
    pub index: usize,
    /// Stable identifier of the tab.
    pub id: &'a str,
    /// Accessible label of the tab.
    pub label: &'a str,
    /// Whether this tab is currently selected.
    pub selected: bool,
    /// Whether this tab is disabled.
    pub disabled: bool,
    /// Whether this tab is `aria-disabled` (focusable, non-interactive).
    pub aria_disabled: bool,
}

/// One tab trigger and its associated panel inside [`Tabs`].
pub struct TabItem {
    id: String,
    label: String,
    disabled: bool,
    aria_disabled: bool,
    return_activates: bool,
    controls: Option<String>,
    trigger: Option<El>,
    panel: Option<El>,
}

impl TabItem {
    /// Creates a tab item with stable `id` and accessible `label`.
    #[inline]
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self::new_inner(id.into(), label.into())
    }

    fn new_inner(id: String, label: String) -> Self {
        Self {
            id,
            label,
            disabled: false,
            aria_disabled: false,
            return_activates: true,
            controls: None,
            trigger: None,
            panel: None,
        }
    }

    builder_setters!((set(bool): disabled, aria_disabled) (some_into(String): controls) (some(El): trigger, panel));

    /// Whether pressing `Enter` activates this tab (default `true`).
    pub fn press_on_return(mut self, enabled: bool) -> Self {
        self.return_activates = enabled;
        self
    }
}

/// Composable headless tabs builder (`role="tablist"`, `role="tab"`, `role="tabpanel"`) with zero
/// default visual chrome.
pub struct Tabs {
    key: String,
    label: Option<String>,
    orientation: Orientation,
    axis: Option<RovingAxis>,
    activation: TabActivation,
    selected: TabSelection,
    wrap: bool,
    tabs: Vec<TabItem>,
    tablist: Option<El>,
    render_tab: Option<RenderTab>,
    on_select: Option<ItemHandler>,
}

impl Tabs {
    /// Creates a horizontal headless tabs group keyed `key` with [`TabActivation::Automatic`].
    #[inline]
    pub fn new(key: impl Into<String>) -> Self {
        Self::new_inner(key.into())
    }

    fn new_inner(key: String) -> Self {
        Self {
            key,
            label: None,
            orientation: Orientation::Horizontal,
            axis: None,
            activation: TabActivation::Automatic,
            selected: TabSelection::Index(0),
            wrap: true,
            tabs: Vec::new(),
            tablist: None,
            render_tab: None,
            on_select: None,
        }
    }

    builder_setters!(
        (nonblank: label)
        (set: orientation => orientation: Orientation, activation => activation: TabActivation, wrap => wrap: bool)
        (some: tablist => tablist: El, on_select_handler => on_select: ItemHandler)
        (boxed: render_tab: impl Fn(TabState<'_>) -> El + 'static)
        (push: tab, tabs => tabs: TabItem)
    );

    /// Overrides the arrow-key roving focus axis (defaults to matching [`Self::orientation`]).
    pub fn axis(mut self, axis: RovingAxis) -> Self {
        self.axis = Some(axis);
        self
    }

    /// Zero-based index of the currently selected tab.
    pub fn selected(mut self, index: usize) -> Self {
        self.selected = TabSelection::Index(index);
        self
    }

    /// Optional zero-based index of the currently selected tab without falling back to the first
    /// enabled tab when `None` (leaves all tabs unselected).
    pub fn selected_opt(mut self, index: Option<usize>) -> Self {
        self.selected = TabSelection::Exact(index);
        self
    }

    handler_pair_setters!(cast: on_select, on_select_tx => on_select_handler(i: usize, id: &str););

    /// Builds only the `tablist` [`El`] without synthesizing `tabpanel` elements or default
    /// `{key}-panel-{index}` `aria-controls` relations.
    ///
    /// Attach explicit external panel targets per tab with [`TabItem::controls`].
    pub fn build_tablist(self) -> El {
        self.build_inner(false).0
    }

    /// Builds the `tablist` and active `tabpanel` separately so callers can arrange them in any
    /// layout. Only the selected tab receives the default `{key}-panel-{index}` `aria-controls`
    /// relation matching the returned panel; attach explicit targets with [`TabItem::controls`].
    pub fn build_parts(self) -> (El, Option<El>) {
        self.build_inner(true)
    }

    fn build_inner(self, emit_panels: bool) -> (El, Option<El>) {
        let count = self.tabs.len();
        let selected = self.selected.resolve(count, |i| self.tabs[i].disabled);
        let axis = self
            .axis
            .unwrap_or_else(|| orientation_to_axis(self.orientation));

        let mut list = prepare_tablist(
            self.tablist,
            &self.key,
            self.orientation,
            self.activation,
            axis,
            self.wrap,
            self.label,
        );
        let mut meta = Vec::with_capacity(if self.on_select.is_some() { count } else { 0 });
        let mut aria_dis = Vec::with_capacity(if self.on_select.is_some() { count } else { 0 });
        let mut return_acts = Vec::with_capacity(if self.on_select.is_some() { count } else { 0 });
        let mut active_panel = None;

        for (i, mut tab) in self.tabs.into_iter().enumerate() {
            let is_selected = selected == Some(i);
            let is_aria_disabled = !tab.disabled && tab.aria_disabled;
            let interactive = !tab.disabled && !is_aria_disabled;
            let visual = if let Some(render) = &self.render_tab {
                render(TabState {
                    index: i,
                    id: &tab.id,
                    label: &tab.label,
                    selected: is_selected,
                    disabled: tab.disabled,
                    aria_disabled: is_aria_disabled,
                })
            } else {
                tab.trigger.take().unwrap_or_else(el)
            };
            let (mut trigger, tab_key) = ensure_tab_key(visual, &self.key, i);
            if self.on_select.is_some() {
                meta.push(NavMeta {
                    id: tab.id.clone(),
                    key: tab_key.clone(),
                    label: tab.label.clone(),
                    disabled: tab.disabled,
                    pinned: false,
                });
                aria_dis.push(is_aria_disabled);
                return_acts.push(tab.return_activates);
            }

            let panel_key = (emit_panels && is_selected).then(|| format!("{}-panel-{i}", self.key));
            trigger = aria_tab(trigger, i, count, is_selected, !tab.disabled).checked(is_selected);
            trigger = if tab.disabled {
                trigger.disabled(true)
            } else if is_aria_disabled {
                let t = swallow_aria_disabled_activate(trigger.aria_disabled(true), tab.return_activates);
                if tab.return_activates { t } else { t.no_press_on_return() }
            } else {
                trigger.disabled(false)
            };
            let controls_key = tab.controls.map_or_else(|| panel_key.clone(), nonblank);
            apply_opt!(trigger; (!tab.label.is_empty()).then(|| tab.label.clone()) => label, controls_key => controls);
            if interactive {
                trigger = if tab.return_activates {
                    trigger.press_on_return()
                } else {
                    trigger.no_press_on_return()
                };
                if let Some(on_select) = &self.on_select {
                    let cb = on_select.clone();
                    let id = tab.id;
                    trigger = trigger.chain_on_press(TxHandler::from_erased(move |s, tx| {
                        cb(s, i, &id, tx);
                    }));
                }
            }
            list = list.child(trigger);

            if is_selected && let Some(panel_key) = panel_key {
                let mut panel = tab
                    .panel
                    .unwrap_or_else(el)
                    .key(panel_key)
                    .role("tabpanel")
                    .labelled_by(tab_key);
                apply_opt!(panel; (!tab.label.is_empty()).then_some(tab.label) => label);
                active_panel = Some(panel);
            }
        }

        if let Some(on_select) = self.on_select {
            let meta: Rc<[NavMeta]> = meta.into();
            let aria_dis: Rc<[bool]> = aria_dis.into();
            let return_acts: Rc<[bool]> = return_acts.into();
            let cfg = TabRovingConfig {
                axis,
                wrap: self.wrap,
                activation: self.activation,
                consume_cross_axis: true,
            };
            list = list.on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
                let focused = focused_nav_index(&meta, tx).or(selected);
                step_tab_roving_aria(&meta, &aria_dis, &return_acts, focused, cfg, Some(&on_select), s, ev, tx)
            }));
        }

        (list, active_panel)
    }

    /// Builds an unstyled container stacking the `tablist` and active `tabpanel` (`col()` for
    /// horizontal tabs, `row()` for vertical tabs).
    pub fn build(self) -> El {
        let key = self.key.clone();
        let orientation = self.orientation;
        let (list, panel) = self.build_parts();
        let mut root = match orientation {
            Orientation::Horizontal => col(),
            Orientation::Vertical => row(),
        }
        .key(key)
        .child(list);
        apply_opt!(root; panel => child);
        root
    }
}

#[cfg(test)]
#[path = "tabs_tests.rs"]
mod tests;
