//! Composable headless [`Tabs`] primitive with WAI-ARIA `tablist` / `tab` / `tabpanel` roles,
//! horizontal or vertical roving focus, automatic or manual activation, disabled-tab skipping,
//! and custom caller-supplied visuals.

use std::rc::Rc;

use rune::{
    El, Key, KeyEvent, KeyHandler, Mods, Orientation, StateAccess, Tx, TxHandler, col, el, row,
};

use super::popover::{apply_opt, builder_setters, handler_pair_setters};
use super::roving::{RovingAxis, RovingFocus, RovingOutcome};
use super::tab_strip::{aria_tab, select_tab_index};
use crate::{ItemHandler, nonblank};

type RenderTab = Box<dyn Fn(TabState<'_>) -> El>;

enum TabSelection {
    /// Selects the index when in bounds and enabled, else falls back to the first enabled tab.
    Index(usize),
    /// Preserves the caller's exact optional index (`None` leaves all tabs unselected).
    Exact(Option<usize>),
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

pub(crate) fn prepare_tablist(
    tablist: Option<El>,
    key: &str,
    orientation: Orientation,
    label: Option<String>,
) -> El {
    let mut list = tablist.unwrap_or_else(|| match orientation {
        Orientation::Horizontal => row(),
        Orientation::Vertical => col(),
    });
    if list.key_ref().is_none() && !key.is_empty() {
        list = list.key([key, "-tablist"].concat());
    }
    list = list.role("tablist").orientation(orientation).focus_group();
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

pub(crate) fn step_tab_roving(
    meta: &[NavMeta],
    focused_idx: Option<usize>,
    cfg: TabRovingConfig,
    on_select: Option<&ItemHandler>,
    s: StateAccess<'_>,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    match run_roving_key(meta, focused_idx, cfg.axis, cfg.wrap, true, false, ev, tx) {
        RovingOutcome::Moved(idx) => {
            tx.focus(meta[idx].key.clone(), true);
            if cfg.activation == TabActivation::Automatic
                && let Some(cb) = on_select
            {
                cb(s, idx, &meta[idx].id, tx);
            }
            true
        }
        RovingOutcome::Activate(idx) => {
            if let Some(cb) = on_select {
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
    #[inline]
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self::new_inner(id.into(), label.into())
    }

    fn new_inner(id: String, label: String) -> Self {
        Self {
            id,
            label,
            disabled: false,
            controls: None,
            trigger: None,
            panel: None,
        }
    }

    builder_setters!((set(bool): disabled) (some_into(String): controls) (some(El): trigger, panel));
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
    /// layout.
    pub fn build_parts(self) -> (El, Option<El>) {
        self.build_inner(true)
    }

    fn build_inner(self, emit_panels: bool) -> (El, Option<El>) {
        let count = self.tabs.len();
        let selected = match self.selected {
            TabSelection::Index(idx) => {
                select_tab_index(count, Some(idx), |i| self.tabs[i].disabled)
            }
            TabSelection::Exact(idx) => idx.filter(|&i| i < count),
        };

        let mut list = prepare_tablist(self.tablist, &self.key, self.orientation, self.label);
        let mut meta = Vec::with_capacity(if self.on_select.is_some() { count } else { 0 });
        let mut active_panel = None;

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
            let (mut trigger, tab_key) = ensure_tab_key(visual, &self.key, i);
            if self.on_select.is_some() {
                meta.push(NavMeta {
                    id: tab.id.clone(),
                    key: tab_key.clone(),
                    label: tab.label.clone(),
                    disabled: tab.disabled,
                    pinned: false,
                });
            }

            let panel_key = emit_panels.then(|| format!("{}-panel-{i}", self.key));
            trigger = aria_tab(trigger, i, count, is_selected, !tab.disabled)
                .checked(is_selected)
                .disabled(tab.disabled);
            let controls_key = tab.controls.map_or_else(|| panel_key.clone(), nonblank);
            apply_opt!(trigger; (!tab.label.is_empty()).then(|| tab.label.clone()) => label, controls_key => controls);
            if !tab.disabled {
                trigger = trigger.press_on_return();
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
            let cfg = TabRovingConfig {
                axis: orientation_to_axis(self.orientation),
                wrap: self.wrap,
                activation: self.activation,
                consume_cross_axis: true,
            };
            list = list.on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
                let focused = focused_nav_index(&meta, tx).or(selected);
                step_tab_roving(&meta, focused, cfg, Some(&on_select), s, ev, tx)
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
mod tests {
    use rune::{Cx, El, Env, Key, KeyEvent, Mods, Orientation, Runtime, col, el, row, text};

    use super::{TabActivation, TabItem, Tabs};

    fn settle<S: 'static>(rt: &mut Runtime<S>) {
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
    }

    fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
        rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }

    fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
        if v["key"] == key {
            return Some(v);
        }
        v["children"]
            .as_array()?
            .iter()
            .find_map(|c| find_a11y(c, key))
    }

    fn has_state(node: &serde_json::Value, state: &str) -> bool {
        node["states"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|s| s == state))
    }

    fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.focused)
            .and_then(|e| e.key)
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
                .tab(
                    TabItem::new("two", "Two")
                        .disabled(true)
                        .panel(el().size(80.0, 24.0)),
                )
                .tab(TabItem::new("three", "Three").panel(el().size(80.0, 24.0)))
                .render_tab(|st| row().size(64.0, 24.0).child(text(st.label)))
                .on_select(|s: &mut App, i, _| s.selected = i)
                .build()
        }

        let mut rt = Runtime::new(App::default(), view, (240.0, 140.0), Env::new(true, 1.0));
        settle(&mut rt);

        let tree = rt.accessibility_json();
        assert_eq!(
            find_a11y(&tree, "v-tablist").unwrap()["orientation"],
            "vertical"
        );

        rt.update(|_, tx| tx.focus("v-tab-0", true));
        settle(&mut rt);
        press_key(&mut rt, Key::Right);
        press_key(&mut rt, Key::Left);
        assert_eq!(
            rt.state.selected, 0,
            "cross-axis arrows ignore vertical tablist"
        );
        assert_eq!(focused_key(&rt).as_deref(), Some("v-tab-0"));

        press_key(&mut rt, Key::Down);
        assert_eq!(rt.state.selected, 2, "Down skips disabled tab");
        press_key(&mut rt, Key::Down);
        assert_eq!(
            rt.state.selected, 2,
            "wrap(false) clamps at last enabled tab"
        );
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
                .tab(
                    TabItem::new("b", "Beta")
                        .disabled(true)
                        .panel(el().size(80.0, 24.0)),
                )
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
        assert_eq!(
            rt.state.selected, 0,
            "manual arrow moves focus without selecting"
        );

        press_key(&mut rt, Key::Down);
        press_key(&mut rt, Key::Up);
        assert_eq!(focused_key(&rt).as_deref(), Some("m-tab-2"));
        assert_eq!(
            rt.state.selected, 0,
            "cross-axis arrows must not activate in manual mode"
        );

        press_key(&mut rt, Key::Text(" ".into()));
        assert_eq!(
            rt.state.selected, 2,
            "Space activates focused tab in manual mode"
        );

        press_key(&mut rt, Key::Home);
        assert_eq!(focused_key(&rt).as_deref(), Some("m-tab-0"));
        assert_eq!(rt.state.selected, 2);

        press_key(&mut rt, Key::Enter);
        assert_eq!(
            rt.state.selected, 0,
            "Enter activates focused tab in manual mode"
        );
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
        assert_eq!(
            panel_0["name"], "Alpha Tab",
            "tabpanel name resolved via labelled_by custom key"
        );

        for i in 0..2 {
            let t = find_a11y(&tree, &format!("opt-tab-{i}")).expect("unselected tab");
            assert!(!has_state(t, "selected"));
            assert!(
                t["controls"].is_null(),
                "build_tablist omits default dangling controls"
            );
        }

        rt.update(|_, tx| tx.focus("custom-a", true));
        settle(&mut rt);
        press_key(&mut rt, Key::Right);
        assert_eq!(focused_key(&rt).as_deref(), Some("custom-b"));
        assert_eq!(rt.state.selected, 1);
        let tree2 = rt.accessibility_json();
        assert_eq!(
            find_a11y(&tree2, "custom-panel-1").unwrap()["name"],
            "Beta Tab"
        );
    }
}
