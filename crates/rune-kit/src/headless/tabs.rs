//! Composable headless [`Tabs`] primitive with WAI-ARIA `tablist` / `tab` / `tabpanel` roles,
//! horizontal or vertical roving focus, automatic or manual activation, disabled-tab skipping,
//! and custom caller-supplied visuals.

use std::any::Any;
use std::rc::Rc;

use rune::{El, KeyEvent, Orientation, Tx, col, el, row};

use super::roving::{RovingAxis, RovingFocus, RovingOutcome};
use crate::nonblank;

type AnyState = dyn Any + 'static;
type SelectCb = Rc<dyn Fn(&mut AnyState, usize, &str, &mut Tx)>;
type BindKey = Box<dyn FnOnce(El, Rc<dyn Fn(&mut AnyState, &KeyEvent, &mut Tx) -> bool>) -> El>;
type BindPress = Rc<dyn Fn(El, Rc<dyn Fn(&mut AnyState, &mut Tx)>) -> El>;
type RenderTab = Box<dyn Fn(TabState<'_>) -> El>;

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
}

/// One tab trigger and its associated panel inside [`Tabs`].
pub struct TabItem {
    id: String,
    label: String,
    disabled: bool,
    trigger: Option<El>,
    panel: Option<El>,
}

impl TabItem {
    /// Creates a tab item with stable `id` and accessible `label`.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self { id: id.into(), label: label.into(), disabled: false, trigger: None, panel: None }
    }

    /// Disables the tab trigger so it cannot be focused or selected.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Custom visual [`El`] for this tab trigger (used when [`Tabs::render_tab`] is not set).
    pub fn trigger(mut self, trigger: El) -> Self {
        self.trigger = Some(trigger);
        self
    }

    /// Custom [`El`] rendered inside the active `tabpanel` when this tab is selected.
    pub fn panel(mut self, panel: El) -> Self {
        self.panel = Some(panel);
        self
    }
}

/// Composable headless tabs builder (`role="tablist"`, `role="tab"`, `role="tabpanel"`) with zero
/// default visual chrome.
pub struct Tabs {
    key: String,
    label: Option<String>,
    orientation: Orientation,
    activation: TabActivation,
    selected: usize,
    wrap: bool,
    tabs: Vec<TabItem>,
    tablist: Option<El>,
    render_tab: Option<RenderTab>,
    on_select: Option<SelectCb>,
    bind_key: Option<BindKey>,
    bind_press: Option<BindPress>,
}

impl Tabs {
    /// Creates a horizontal headless tabs group keyed `key` with [`TabActivation::Automatic`].
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            label: None,
            orientation: Orientation::Horizontal,
            activation: TabActivation::Automatic,
            selected: 0,
            wrap: true,
            tabs: Vec::new(),
            tablist: None,
            render_tab: None,
            on_select: None,
            bind_key: None,
            bind_press: None,
        }
    }

    /// Accessible name for the `tablist`.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Layout and arrow-key orientation (default [`Orientation::Horizontal`]).
    pub fn orientation(mut self, orientation: Orientation) -> Self {
        self.orientation = orientation;
        self
    }

    /// Sets [`TabActivation::Automatic`] (default) or [`TabActivation::Manual`].
    pub fn activation(mut self, activation: TabActivation) -> Self {
        self.activation = activation;
        self
    }

    /// Zero-based index of the currently selected tab.
    pub fn selected(mut self, index: usize) -> Self {
        self.selected = index;
        self
    }

    /// Whether arrow navigation wraps around the ends (default `true`).
    pub fn wrap(mut self, wrap: bool) -> Self {
        self.wrap = wrap;
        self
    }

    /// Appends one [`TabItem`].
    pub fn tab(mut self, tab: TabItem) -> Self {
        self.tabs.push(tab);
        self
    }

    /// Appends multiple [`TabItem`]s.
    pub fn tabs(mut self, tabs: impl IntoIterator<Item = TabItem>) -> Self {
        self.tabs.extend(tabs);
        self
    }

    /// Supplies a custom container [`El`] for the `tablist` (defaults to unstyled `row()` for
    /// horizontal or `col()` for vertical).
    pub fn tablist(mut self, tablist: El) -> Self {
        self.tablist = Some(tablist);
        self
    }

    /// Render-prop slot invoked for every tab trigger with its [`TabState`].
    pub fn render_tab(mut self, render: impl Fn(TabState<'_>) -> El + 'static) -> Self {
        self.render_tab = Some(Box::new(render));
        self
    }

    /// Called when the user selects an enabled tab (by click, arrow in Automatic mode, or
    /// `Enter`/`Space` in Manual mode).
    pub fn on_select<S: 'static>(self, f: impl Fn(&mut S, usize, &str) + 'static) -> Self {
        self.on_select_tx(move |s: &mut S, i, id, _: &mut Tx| f(s, i, id))
    }

    /// [`Self::on_select`] with [`Tx`].
    pub fn on_select_tx<S: 'static>(mut self, f: impl Fn(&mut S, usize, &str, &mut Tx) + 'static) -> Self {
        if self.bind_key.is_none() {
            self.bind_key = Some(Box::new(|e: El, h| {
                e.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| h(s as &mut AnyState, ev, tx))
            }));
        }
        if self.bind_press.is_none() {
            self.bind_press = Some(Rc::new(|e: El, h| {
                e.on_press_tx(move |s: &mut S, tx: &mut Tx| h(s as &mut AnyState, tx))
            }));
        }
        self.on_select = Some(Rc::new(move |s: &mut AnyState, i: usize, id: &str, tx: &mut Tx| {
            if let Some(s) = s.downcast_mut::<S>() {
                f(s, i, id, tx);
            }
        }));
        self
    }

    /// Builds the `tablist` and active `tabpanel` separately so callers can arrange them in any
    /// layout.
    pub fn build_parts(self) -> (El, Option<El>) {
        let count = self.tabs.len();
        let selected = (self.selected < count && !self.tabs[self.selected].disabled)
            .then_some(self.selected)
            .or_else(|| self.tabs.iter().position(|t| !t.disabled));

        let mut list = self.tablist.unwrap_or_else(|| match self.orientation {
            Orientation::Horizontal => row(),
            Orientation::Vertical => col(),
        });
        list = list
            .key(format!("{}-tablist", self.key))
            .role("tablist")
            .orientation(self.orientation)
            .focus_group();
        if let Some(label) = self.label {
            list = list.label(label);
        }

        let meta: Rc<[(String, String, bool)]> = self
            .tabs
            .iter()
            .map(|t| (t.id.clone(), t.label.clone(), t.disabled))
            .collect();

        if let Some(bind_key) = self.bind_key {
            let key_prefix = self.key.clone();
            let axis = match self.orientation {
                Orientation::Horizontal => RovingAxis::Horizontal,
                Orientation::Vertical => RovingAxis::Vertical,
            };
            let wrap = self.wrap;
            let activation = self.activation;
            let on_select = self.on_select.clone();

            let handler = Rc::new(move |s: &mut AnyState, ev: &KeyEvent, tx: &mut Tx| -> bool {
                let prefix = format!("{key_prefix}-tab-");
                let focused_idx = tx
                    .focused()
                    .and_then(|k| k.strip_prefix(&prefix))
                    .and_then(|n| n.parse::<usize>().ok())
                    .or(selected);
                let mut roving = RovingFocus::new()
                    .axis(axis)
                    .wrap(wrap)
                    .space_activates(true)
                    .type_ahead_enabled(false)
                    .active(focused_idx);
                match roving.handle_key(
                    ev,
                    tx.key_direction(),
                    tx.clock(),
                    meta.len(),
                    |i| meta[i].1.as_str(),
                    |i| meta[i].2,
                ) {
                    RovingOutcome::Moved(idx) => {
                        tx.focus(format!("{key_prefix}-tab-{idx}"), true);
                        if activation == TabActivation::Automatic
                            && let Some(cb) = &on_select
                        {
                            cb(s, idx, &meta[idx].0, tx);
                        }
                        true
                    }
                    RovingOutcome::Activate(idx) => {
                        if let Some(cb) = &on_select {
                            cb(s, idx, &meta[idx].0, tx);
                            true
                        } else {
                            false
                        }
                    }
                    RovingOutcome::Escape | RovingOutcome::Ignored => false,
                }
            });
            list = bind_key(list, handler);
        }

        let mut active_panel = None;
        for (i, tab) in self.tabs.into_iter().enumerate() {
            let is_selected = selected == Some(i);
            let tab_key = format!("{}-tab-{i}", self.key);
            let panel_key = format!("{}-panel-{i}", self.key);
            let visual = if let Some(render) = &self.render_tab {
                render(TabState {
                    index: i,
                    id: &tab.id,
                    label: &tab.label,
                    selected: is_selected,
                    disabled: tab.disabled,
                })
            } else {
                tab.trigger.unwrap_or_else(el)
            };

            let mut trigger = visual
                .key(tab_key.clone())
                .role("tab")
                .label(tab.label.clone())
                .checked(is_selected)
                .focus_selected(is_selected)
                .position_in_set(i + 1, count)
                .controls(panel_key.clone())
                .focusable(!tab.disabled)
                .disabled(tab.disabled);
            if !tab.disabled {
                trigger = trigger.press_on_return();
                if let (Some(bind_press), Some(on_select)) = (&self.bind_press, &self.on_select) {
                    let cb = on_select.clone();
                    let id = tab.id;
                    trigger = bind_press(
                        trigger,
                        Rc::new(move |s: &mut AnyState, tx: &mut Tx| cb(s, i, &id, tx)),
                    );
                }
            }
            list = list.child(trigger);

            if is_selected {
                active_panel = Some(
                    tab.panel
                        .unwrap_or_else(el)
                        .key(panel_key)
                        .role("tabpanel")
                        .labelled_by(tab_key)
                        .label(tab.label),
                );
            }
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
        if let Some(p) = panel {
            root = root.child(p);
        }
        root
    }
}
