//! Composable headless [`Tabs`] primitive with WAI-ARIA `tablist` / `tab` / `tabpanel` roles,
//! horizontal or vertical roving focus, automatic or manual activation, disabled-tab skipping,
//! and custom caller-supplied visuals.

use std::any::Any;
use std::rc::Rc;

use rune::{El, Key, KeyEvent, Mods, Orientation, Tx, col, el, row};

use super::roving::{RovingAxis, RovingFocus, RovingOutcome};
use crate::nonblank;

type AnyState = dyn Any + 'static;
type SelectCb = Rc<dyn Fn(&mut AnyState, usize, &str, &mut Tx)>;
type BindKey = Box<dyn FnOnce(El, Rc<dyn Fn(&mut AnyState, &KeyEvent, &mut Tx) -> bool>) -> El>;
type BindPress = Rc<dyn Fn(El, Rc<dyn Fn(&mut AnyState, &mut Tx)>) -> El>;
type RenderTab = Box<dyn Fn(TabState<'_>) -> El>;

enum TabSelection {
    /// Selects the index when in bounds and enabled, else falls back to the first enabled tab.
    Index(usize),
    /// Preserves the caller's exact optional index (`None` leaves all tabs unselected).
    Exact(Option<usize>),
}

struct TabNavMeta {
    id: String,
    key: String,
    label: String,
    disabled: bool,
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
}

/// One tab trigger and its associated panel inside [`Tabs`].
pub struct TabItem {
    id: String,
    label: String,
    disabled: bool,
    controls: Option<String>,
    trigger: Option<El>,
    panel: Option<El>,
}

impl TabItem {
    /// Creates a tab item with stable `id` and accessible `label`.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            disabled: false,
            controls: None,
            trigger: None,
            panel: None,
        }
    }

    /// Disables the tab trigger so it cannot be focused or selected.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Overrides the `aria-controls` target key (`El::controls`) for this tab, such as when
    /// multiple tabs control a shared external `tabpanel`.
    ///
    /// In [`Tabs::build_parts`] and [`Tabs::build`], tabs without an override default to
    /// `{key}-panel-{index}` (passing `""` clears `aria-controls`). In [`Tabs::build_tablist`],
    /// `aria-controls` is attached only when set here.
    pub fn controls(mut self, key: impl Into<String>) -> Self {
        self.controls = Some(key.into());
        self
    }

    /// Custom visual [`El`] for this tab trigger (used when [`Tabs::render_tab`] is not set).
    ///
    /// If the element already carries an explicit [`El::key`], [`Tabs`] preserves it for the tab
    /// node, `tabpanel` `labelled_by`, and roving keyboard focus instead of overwriting it with
    /// `{key}-tab-{index}`.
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
    selected: TabSelection,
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
            selected: TabSelection::Index(0),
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
        self.selected = TabSelection::Index(index);
        self
    }

    /// Optional zero-based index of the currently selected tab without falling back to the first
    /// enabled tab when `None` (leaves all tabs unselected).
    pub fn selected_opt(mut self, index: Option<usize>) -> Self {
        self.selected = TabSelection::Exact(index);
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
    ///
    /// An explicit [`El::key`] already set on `tablist` is preserved; otherwise `{key}-tablist`
    /// is assigned when `key` is non-empty.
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

    /// Builds only the `tablist` [`El`] without synthesizing `tabpanel` elements or default
    /// `{key}-panel-{index}` `aria-controls` relations.
    ///
    /// Attach explicit external panel targets per tab with [`TabItem::controls`].
    pub fn build_tablist(self) -> El {
        self.build_inner(false).0
    }

    /// Builds the `tablist` and active `tabpanel` separately so callers can arrange them in any
    /// layout.
    pub fn build_parts(self) -> (El, Option<El>) {
        self.build_inner(true)
    }

    fn build_inner(self, emit_panels: bool) -> (El, Option<El>) {
        let count = self.tabs.len();
        let selected = match self.selected {
            TabSelection::Index(idx) => (idx < count && !self.tabs[idx].disabled)
                .then_some(idx)
                .or_else(|| self.tabs.iter().position(|t| !t.disabled)),
            TabSelection::Exact(idx) => idx.filter(|&i| i < count),
        };

        let mut list = self.tablist.unwrap_or_else(|| match self.orientation {
            Orientation::Horizontal => row(),
            Orientation::Vertical => col(),
        });
        if list.key_ref().is_none() && !self.key.is_empty() {
            list = list.key(format!("{}-tablist", self.key));
        }
        list = list
            .role("tablist")
            .orientation(self.orientation)
            .focus_group();
        if let Some(label) = self.label {
            list = list.label(label);
        }

        let mut resolved = Vec::with_capacity(count);
        for (i, mut tab) in self.tabs.into_iter().enumerate() {
            let is_selected = selected == Some(i);
            let visual = if let Some(render) = &self.render_tab {
                render(TabState {
                    index: i,
                    id: &tab.id,
                    label: &tab.label,
                    selected: is_selected,
                    disabled: tab.disabled,
                })
            } else {
                tab.trigger.take().unwrap_or_else(el)
            };
            let (tab_key, has_explicit_key) = match visual.key_ref() {
                Some(k) => (k.to_owned(), true),
                None => (format!("{}-tab-{i}", self.key), false),
            };
            resolved.push((tab, visual, tab_key, has_explicit_key));
        }

        if let Some(bind_key) = self.bind_key {
            let meta: Rc<[TabNavMeta]> = resolved
                .iter()
                .map(|(tab, _, tab_key, _)| TabNavMeta {
                    id: tab.id.clone(),
                    key: tab_key.clone(),
                    label: tab.label.clone(),
                    disabled: tab.disabled,
                })
                .collect();
            let axis = match self.orientation {
                Orientation::Horizontal => RovingAxis::Horizontal,
                Orientation::Vertical => RovingAxis::Vertical,
            };
            let wrap = self.wrap;
            let activation = self.activation;
            let on_select = self.on_select.clone();

            let handler = Rc::new(move |s: &mut AnyState, ev: &KeyEvent, tx: &mut Tx| -> bool {
                let focused_idx = tx
                    .focused()
                    .and_then(|k| meta.iter().position(|m| m.key == k))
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
                    |i| meta[i].label.as_str(),
                    |i| meta[i].disabled,
                ) {
                    RovingOutcome::Moved(idx) => {
                        tx.focus(meta[idx].key.clone(), true);
                        if activation == TabActivation::Automatic
                            && let Some(cb) = &on_select
                        {
                            cb(s, idx, &meta[idx].id, tx);
                        }
                        true
                    }
                    RovingOutcome::Activate(idx) => {
                        if let Some(cb) = &on_select {
                            cb(s, idx, &meta[idx].id, tx);
                            true
                        } else {
                            false
                        }
                    }
                    RovingOutcome::Escape | RovingOutcome::Ignored => {
                        // Prevent Rune's generic `focus_group()` handler from mapping cross-axis
                        // arrow keys to tab selection (bypassing `orientation` and manual mode).
                        ev.mods == Mods::default()
                            && match axis {
                                RovingAxis::Horizontal => matches!(ev.key, Key::Up | Key::Down),
                                RovingAxis::Vertical => matches!(ev.key, Key::Left | Key::Right),
                                RovingAxis::Both => false,
                            }
                    }
                }
            });
            list = bind_key(list, handler);
        }

        let mut active_panel = None;
        for (i, (tab, visual, tab_key, has_explicit_key)) in resolved.into_iter().enumerate() {
            let is_selected = selected == Some(i);
            let panel_key = emit_panels.then(|| format!("{}-panel-{i}", self.key));
            let mut trigger = if has_explicit_key { visual } else { visual.key(tab_key.clone()) };
            trigger = trigger
                .role("tab")
                .checked(is_selected)
                .focus_selected(is_selected)
                .position_in_set(i + 1, count)
                .focusable(!tab.disabled)
                .disabled(tab.disabled);
            if !tab.label.is_empty() {
                trigger = trigger.label(tab.label.clone());
            }
            let controls_key = match tab.controls {
                Some(k) => nonblank(k),
                None => panel_key.clone(),
            };
            if let Some(ctrl) = controls_key {
                trigger = trigger.controls(ctrl);
            }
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

            if is_selected && let Some(panel_key) = panel_key {
                let mut panel = tab
                    .panel
                    .unwrap_or_else(el)
                    .key(panel_key)
                    .role("tabpanel")
                    .labelled_by(tab_key);
                if !tab.label.is_empty() {
                    panel = panel.label(tab.label);
                }
                active_panel = Some(panel);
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

#[cfg(test)]
mod tests {
    use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Orientation, Runtime, col, el, row, text};

    use super::{TabActivation, TabItem, Tabs};
    use crate::{Kit, SegmentedControl, State};

    fn settle<S: 'static>(rt: &mut Runtime<S>) {
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
    }

    fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
        rt.key(KeyEvent { key, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    }

    fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
        if v["key"] == key {
            return Some(v);
        }
        v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
    }

    fn has_state(node: &serde_json::Value, state: &str) -> bool {
        node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
    }

    fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
    }

    #[test]
    fn styled_segmented_tabs_and_headless_tabs_agree_on_a11y_and_navigation() {
        #[derive(Default)]
        struct App {
            styled: usize,
            headless: usize,
        }

        fn view(s: &App, _: &mut Cx<App>) -> El {
            let k = Kit::neutral(true);
            col()
                .gap(8.0)
                .child(
                    SegmentedControl::new(&["General", "Billing", "Security"], Some(s.styled))
                        .label("Settings")
                        .segment_state(1, State::Disabled)
                        .controls(0, "shared-panel")
                        .controls(1, "shared-panel")
                        .controls(2, "shared-panel")
                        .as_tabs()
                        .on_pick(|s: &mut App, i, _| s.styled = i)
                        .build(&k)
                        .key("styled"),
                )
                .child(
                    Tabs::new("headless")
                        .label("Settings")
                        .selected(s.headless)
                        .tab(TabItem::new("general", "General").controls("shared-panel"))
                        .tab(TabItem::new("billing", "Billing").disabled(true).controls("shared-panel"))
                        .tab(TabItem::new("security", "Security").controls("shared-panel"))
                        .render_tab(|st| row().size(70.0, 24.0).child(text(st.label)))
                        .on_select(|s: &mut App, i, _| s.headless = i)
                        .build_tablist(),
                )
                .child(
                    col()
                        .key("shared-panel")
                        .role("tabpanel")
                        .label("Settings panel")
                        .size(200.0, 32.0),
                )
        }

        let mut rt = Runtime::new(App::default(), view, (320.0, 180.0), Env::new(true, 1.0));
        settle(&mut rt);

        let tree = rt.accessibility_json();
        let s_list = find_a11y(&tree, "styled").expect("styled tablist");
        let h_list = find_a11y(&tree, "headless-tablist").expect("headless tablist");
        assert_eq!(s_list["role"], "tab-list");
        assert_eq!(s_list["role"], h_list["role"]);
        assert_eq!(s_list["orientation"], "horizontal");
        assert_eq!(s_list["orientation"], h_list["orientation"]);
        assert_eq!(s_list["name"], h_list["name"]);
        assert_eq!(s_list["setSize"], 3);
        assert_eq!(s_list["setSize"], h_list["setSize"]);

        let panel = find_a11y(&tree, "shared-panel").expect("shared tabpanel");
        assert_eq!(panel["role"], "tab-panel");

        for i in 0..3 {
            let st = find_a11y(s_list, &format!("segment{i}")).expect("styled tab");
            let ht = find_a11y(h_list, &format!("headless-tab-{i}")).expect("headless tab");
            assert_eq!(st["role"], "tab");
            assert_eq!(st["role"], ht["role"]);
            assert_eq!(st["name"], ht["name"]);
            assert_eq!(st["position"], i + 1);
            assert_eq!(st["position"], ht["position"]);
            assert_eq!(st["controls"], serde_json::json!(["shared-panel"]));
            assert_eq!(st["controls"], ht["controls"]);
            assert_eq!(has_state(st, "selected"), i == 0);
            assert_eq!(has_state(st, "selected"), has_state(ht, "selected"));
            assert!(!has_state(st, "checked") && !has_state(ht, "checked"));
            assert_eq!(has_state(st, "disabled"), i == 1);
            assert_eq!(has_state(st, "disabled"), has_state(ht, "disabled"));
            if i == 1 {
                assert!(st["actions"].is_null());
                assert!(ht["actions"].is_null());
            }
        }

        // Identical horizontal roving (skipping disabled tab 1, wrap, End, Home).
        rt.update(|_, tx| tx.focus("styled", true));
        settle(&mut rt);
        press_key(&mut rt, Key::Right);
        assert_eq!(rt.state.styled, 2);
        press_key(&mut rt, Key::Right);
        assert_eq!(rt.state.styled, 0);
        press_key(&mut rt, Key::End);
        assert_eq!(rt.state.styled, 2);
        press_key(&mut rt, Key::Home);
        assert_eq!(rt.state.styled, 0);

        rt.update(|_, tx| tx.focus("headless-tab-0", true));
        settle(&mut rt);
        press_key(&mut rt, Key::Right);
        assert_eq!(rt.state.headless, 2);
        press_key(&mut rt, Key::Right);
        assert_eq!(rt.state.headless, 0);
        press_key(&mut rt, Key::End);
        assert_eq!(rt.state.headless, 2);
        press_key(&mut rt, Key::Home);
        assert_eq!(rt.state.headless, 0);
    }

    #[test]
    fn rtl_roving_parity_between_styled_segmented_tabs_and_headless_tabs() {
        #[derive(Default)]
        struct App {
            styled: usize,
            headless: usize,
        }

        fn view(s: &App, _: &mut Cx<App>) -> El {
            let k = Kit::neutral(true);
            col()
                .dir(Direction::Rtl)
                .gap(8.0)
                .child(
                    SegmentedControl::new(&["الأول", "معطل", "الثالث"], Some(s.styled))
                        .label("تبويبات")
                        .segment_state(1, State::Disabled)
                        .as_tabs()
                        .on_pick(|s: &mut App, i, _| s.styled = i)
                        .build(&k)
                        .key("rtl-styled"),
                )
                .child(
                    Tabs::new("rtl-h")
                        .label("تبويبات")
                        .selected(s.headless)
                        .tab(TabItem::new("a", "الأول"))
                        .tab(TabItem::new("b", "معطل").disabled(true))
                        .tab(TabItem::new("c", "الثالث"))
                        .render_tab(|st| row().size(64.0, 24.0).child(text(st.label)))
                        .on_select(|s: &mut App, i, _| s.headless = i)
                        .build_tablist(),
                )
        }

        let mut rt = Runtime::new(App::default(), view, (320.0, 140.0), Env::new(true, 1.0));
        settle(&mut rt);

        rt.update(|_, tx| tx.focus("rtl-styled", true));
        settle(&mut rt);
        press_key(&mut rt, Key::Left);
        assert_eq!(rt.state.styled, 2, "RTL Left skips disabled tab forward");
        press_key(&mut rt, Key::Right);
        assert_eq!(rt.state.styled, 0, "RTL Right skips disabled tab backward");

        rt.update(|_, tx| tx.focus("rtl-h-tab-0", true));
        settle(&mut rt);
        press_key(&mut rt, Key::Left);
        assert_eq!(rt.state.headless, 2, "headless RTL Left skips disabled tab forward");
        press_key(&mut rt, Key::Right);
        assert_eq!(rt.state.headless, 0, "headless RTL Right skips disabled tab backward");
    }

    #[test]
    fn headless_tabs_vertical_cross_axis_and_wrap_false() {
        #[derive(Default)]
        struct App {
            selected: usize,
        }

        fn view(s: &App, _: &mut Cx<App>) -> El {
            Tabs::new("v")
                .label("Sections")
                .orientation(Orientation::Vertical)
                .wrap(false)
                .selected(s.selected)
                .tab(TabItem::new("one", "One").panel(el().size(80.0, 24.0)))
                .tab(TabItem::new("two", "Two").disabled(true).panel(el().size(80.0, 24.0)))
                .tab(TabItem::new("three", "Three").panel(el().size(80.0, 24.0)))
                .render_tab(|st| row().size(64.0, 24.0).child(text(st.label)))
                .on_select(|s: &mut App, i, _| s.selected = i)
                .build()
        }

        let mut rt = Runtime::new(App::default(), view, (240.0, 140.0), Env::new(true, 1.0));
        settle(&mut rt);

        let tree = rt.accessibility_json();
        assert_eq!(find_a11y(&tree, "v-tablist").unwrap()["orientation"], "vertical");

        rt.update(|_, tx| tx.focus("v-tab-0", true));
        settle(&mut rt);
        press_key(&mut rt, Key::Right);
        press_key(&mut rt, Key::Left);
        assert_eq!(rt.state.selected, 0, "cross-axis arrows ignore vertical tablist");
        assert_eq!(focused_key(&rt).as_deref(), Some("v-tab-0"));

        press_key(&mut rt, Key::Down);
        assert_eq!(rt.state.selected, 2, "Down skips disabled tab");
        press_key(&mut rt, Key::Down);
        assert_eq!(rt.state.selected, 2, "wrap(false) clamps at last enabled tab");
        press_key(&mut rt, Key::Home);
        assert_eq!(rt.state.selected, 0);
        press_key(&mut rt, Key::End);
        assert_eq!(rt.state.selected, 2);
    }

    #[test]
    fn headless_tabs_manual_activation_space_enter_and_cross_axis() {
        #[derive(Default)]
        struct App {
            selected: usize,
        }

        fn view(s: &App, _: &mut Cx<App>) -> El {
            Tabs::new("m")
                .label("Manual tabs")
                .activation(TabActivation::Manual)
                .selected(s.selected)
                .tab(TabItem::new("a", "Alpha").panel(el().size(80.0, 24.0)))
                .tab(TabItem::new("b", "Beta").disabled(true).panel(el().size(80.0, 24.0)))
                .tab(TabItem::new("c", "Gamma").panel(el().size(80.0, 24.0)))
                .render_tab(|st| row().size(64.0, 24.0).child(text(st.label)))
                .on_select(|s: &mut App, i, _| s.selected = i)
                .build()
        }

        let mut rt = Runtime::new(App::default(), view, (260.0, 120.0), Env::new(true, 1.0));
        settle(&mut rt);

        rt.update(|_, tx| tx.focus("m-tab-0", true));
        settle(&mut rt);
        press_key(&mut rt, Key::Right);
        assert_eq!(focused_key(&rt).as_deref(), Some("m-tab-2"));
        assert_eq!(rt.state.selected, 0, "manual arrow moves focus without selecting");

        press_key(&mut rt, Key::Down);
        press_key(&mut rt, Key::Up);
        assert_eq!(focused_key(&rt).as_deref(), Some("m-tab-2"));
        assert_eq!(rt.state.selected, 0, "cross-axis arrows must not activate in manual mode");

        press_key(&mut rt, Key::Text(" ".into()));
        assert_eq!(rt.state.selected, 2, "Space activates focused tab in manual mode");

        press_key(&mut rt, Key::Home);
        assert_eq!(focused_key(&rt).as_deref(), Some("m-tab-0"));
        assert_eq!(rt.state.selected, 2);

        press_key(&mut rt, Key::Enter);
        assert_eq!(rt.state.selected, 0, "Enter activates focused tab in manual mode");
    }

    #[test]
    fn headless_tabs_selected_opt_none_and_explicit_trigger_keys() {
        #[derive(Default)]
        struct App {
            selected: usize,
        }

        fn view(s: &App, _: &mut Cx<App>) -> El {
            let (custom_list, custom_panel) = Tabs::new("custom")
                .label("Custom keyed")
                .selected(s.selected)
                .tab(
                    TabItem::new("a", "")
                        .trigger(row().key("custom-a").label("Alpha Tab").size(64.0, 24.0))
                        .panel(col().size(100.0, 24.0).child(text("Alpha body"))),
                )
                .tab(
                    TabItem::new("b", "")
                        .trigger(row().key("custom-b").label("Beta Tab").size(64.0, 24.0))
                        .panel(col().size(100.0, 24.0).child(text("Beta body"))),
                )
                .on_select(|s: &mut App, i, _| s.selected = i)
                .build_parts();

            let empty_sel = Tabs::new("opt")
                .label("Unselected")
                .selected_opt(None)
                .tab(TabItem::new("x", "One").trigger(row().size(50.0, 24.0)))
                .tab(TabItem::new("y", "Two").trigger(row().size(50.0, 24.0)))
                .build_tablist();

            let mut body = col().gap(8.0).child(custom_list);
            if let Some(p) = custom_panel {
                body = body.child(p);
            }
            body.child(empty_sel)
        }

        let mut rt = Runtime::new(App::default(), view, (260.0, 140.0), Env::new(true, 1.0));
        settle(&mut rt);

        let tree = rt.accessibility_json();
        let tab_a = find_a11y(&tree, "custom-a").expect("explicit trigger key preserved");
        assert_eq!(tab_a["controls"], serde_json::json!(["custom-panel-0"]));
        let panel_0 = find_a11y(&tree, "custom-panel-0").expect("active tabpanel");
        assert_eq!(panel_0["role"], "tab-panel");
        assert_eq!(panel_0["name"], "Alpha Tab", "tabpanel name resolved via labelled_by custom key");

        for i in 0..2 {
            let t = find_a11y(&tree, &format!("opt-tab-{i}")).expect("unselected tab");
            assert!(!has_state(t, "selected"));
            assert!(t["controls"].is_null(), "build_tablist omits default dangling controls");
        }

        rt.update(|_, tx| tx.focus("custom-a", true));
        settle(&mut rt);
        press_key(&mut rt, Key::Right);
        assert_eq!(focused_key(&rt).as_deref(), Some("custom-b"));
        assert_eq!(rt.state.selected, 1);
        let tree2 = rt.accessibility_json();
        assert_eq!(find_a11y(&tree2, "custom-panel-1").unwrap()["name"], "Beta Tab");
    }
}
