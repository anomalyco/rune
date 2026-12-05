//! Composable headless [`Segmented`] and [`SegmentedItem`] primitives supporting mutually
//! exclusive radio-group segments ([`SegmentedMode::Radio`], delegating to [`RadioGroup`]),
//! tab-bar segments ([`SegmentedMode::Tabs`], delegating to [`Tabs::build_tablist`]), and
//! toggle-button groups ([`SegmentedMode::Toggle`], delegating to [`Toggle`] and [`crate::RovingFocus`]).

use std::rc::Rc;

use rune::{El, KeyEvent, Orientation, Tx, col, el, row};

use super::controls::Toggle;
use super::radio::{
    AnyState, BindKey, BindPress, NavMeta, RadioGroup, RadioItem, RadioSelection,
    RovingGroupConfig, SelectCb, make_roving_handler,
};
use super::roving::RovingAxis;
use super::tabs::{TabActivation, TabItem, Tabs};
use crate::{Acts, format_shortcut, nonblank};

type BindRadio = Box<dyn FnOnce(RadioGroup) -> RadioGroup>;
type BindTabs = Box<dyn FnOnce(Tabs) -> Tabs>;
type RenderSegment = Box<dyn Fn(SegmentedItemState<'_>) -> El>;

/// Accessibility role and selection semantics for [`Segmented`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SegmentedMode {
    /// Mutually exclusive single-select WAI-ARIA radio group (`role="radiogroup"` /
    /// `role="radio"`, `aria-checked`). Default, matching styled `SegmentedControl`.
    #[default]
    Radio,
    /// WAI-ARIA tab bar (`role="tablist"` with `aria-orientation` / `role="tab"`,
    /// `aria-selected`), delegating to [`Tabs::build_tablist`].
    Tabs,
    /// Toggle-button group (`role="group"` / `role="button"`, `aria-pressed`) with roving arrow
    /// focus that moves focus without toggling; `Space`, `Enter`, or click toggles segments.
    /// Supports both single-select (via [`Segmented::selected`] / [`Segmented::selected_opt`]) and
    /// multi-toggle (via per-item [`SegmentedItem::selected`]).
    Toggle,
}

/// State passed to [`Segmented::render_item`] for each segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SegmentedItemState<'a> {
    /// Zero-based index of the segment.
    pub index: usize,
    /// Stable identifier of the segment.
    pub id: &'a str,
    /// Accessible label of the segment.
    pub label: &'a str,
    /// Optional accessible description of the segment.
    pub description: Option<&'a str>,
    /// Whether this segment is currently selected / checked / pressed.
    pub selected: bool,
    /// Whether this segment is disabled (individually or via its parent [`Segmented`]).
    pub disabled: bool,
}

/// One segment inside a headless [`Segmented`] control.
pub struct SegmentedItem {
    id: String,
    label: String,
    description: Option<String>,
    controls: Option<String>,
    shortcut: Option<String>,
    selected: bool,
    disabled: bool,
    return_activates: bool,
    visual: Option<El>,
    acts: Acts,
}

impl SegmentedItem {
    /// Creates a segment with stable `id` and accessible `label`.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            description: None,
            controls: None,
            shortcut: None,
            selected: false,
            disabled: false,
            return_activates: true,
            visual: None,
            acts: Acts::default(),
        }
    }

    /// Optional accessible description (`aria-description`). Preserves `""` so callers can
    /// suppress [`El::help`] description fallback.
    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.description = Some(desc.into());
        self
    }

    /// Sets `aria-controls` to the key of the element controlled by this segment.
    pub fn controls(mut self, key: impl Into<String>) -> Self {
        self.controls = Some(key.into());
        self
    }

    /// Shortcut hint exposed to assistive technology (accepts display text or accelerator syntax).
    pub fn shortcut(mut self, shortcut: impl Into<String>) -> Self {
        self.shortcut = nonblank(shortcut);
        self
    }

    /// Marks this segment selected / checked / pressed when no group-level selection setter is
    /// called (enables multi-toggle in [`SegmentedMode::Toggle`]).
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Disables the segment: removes it from focus/roving order and drops press handlers.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Whether `Enter` activates this segment while focused in addition to `Space`
    /// (default `true`). Ignored in [`SegmentedMode::Tabs`], where tabs always accept `Enter`.
    pub fn press_on_return(mut self, enabled: bool) -> Self {
        self.return_activates = enabled;
        self
    }

    /// Custom visual [`El`] for this segment (used when [`Segmented::render_item`] is unset). An
    /// explicit [`El::key`] already set on `visual` is preserved.
    pub fn visual(mut self, visual: El) -> Self {
        self.visual = Some(visual);
        self
    }

    /// Per-segment activation handler invoked when enabled.
    pub fn on_select<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.acts.press(f);
        self
    }

    /// [`Self::on_select`] receiving [`Tx`].
    pub fn on_select_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.acts.press_tx(f);
        self
    }

    /// State-independent activation handler receiving [`Tx`].
    pub fn on_select_tx_any(mut self, f: impl Fn(&mut Tx) + 'static) -> Self {
        self.acts.press_tx_any(f);
        self
    }

    /// Replaces any queued activation handlers with those collected in `acts`.
    pub fn with_acts(mut self, acts: Acts) -> Self {
        self.acts = acts;
        self
    }

    /// Returns this segment's stable identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns this segment's accessible label.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Returns whether this segment is marked selected.
    pub fn is_selected(&self) -> bool {
        self.selected
    }

    /// Returns whether this segment is marked disabled.
    pub fn is_disabled(&self) -> bool {
        self.disabled
    }

    fn into_radio_item(self) -> RadioItem {
        let mut item = RadioItem::new(self.id, self.label)
            .checked(self.selected)
            .disabled(self.disabled)
            .press_on_return(self.return_activates)
            .with_acts(self.acts);
        if let Some(desc) = self.description {
            item = item.description(desc);
        }
        if let Some(ctrl) = self.controls {
            item = item.controls(ctrl);
        }
        if let Some(sc) = self.shortcut {
            item = item.shortcut(sc);
        }
        if let Some(visual) = self.visual {
            item = item.visual(visual);
        }
        item
    }
}

/// Composable headless segmented-control builder with zero default visual chrome.
///
/// Supports three WAI-ARIA modes:
/// - [`SegmentedMode::Radio`] (default): delegates to [`RadioGroup`] (`radiogroup` / `radio`,
///   `aria-checked`, horizontal roving by default, `aria-orientation` omitted unless set).
/// - [`SegmentedMode::Tabs`] ([`Self::as_tabs`]): delegates to [`Tabs::build_tablist`] (`tablist`
///   / `tab`, `aria-selected`, horizontal `aria-orientation` by default).
/// - [`SegmentedMode::Toggle`] ([`Self::as_toggle`]): builds a `group` of [`Toggle`] buttons
///   (`aria-pressed`) where arrows move focus without toggling and `Space` / `Enter` / click
///   toggles the segment.
pub struct Segmented {
    key: String,
    mode: SegmentedMode,
    activation: TabActivation,
    label: Option<String>,
    description: Option<String>,
    orientation: Option<Orientation>,
    axis: Option<RovingAxis>,
    selection: RadioSelection,
    wrap: bool,
    disabled: bool,
    return_activates: bool,
    items: Vec<SegmentedItem>,
    container: Option<El>,
    render_item: Option<RenderSegment>,
    bind_radio: Option<BindRadio>,
    bind_tabs: Option<BindTabs>,
    bind_toggle_key: Option<BindKey>,
    bind_toggle_press: Option<BindPress>,
    on_select_toggle: Option<SelectCb>,
}

impl Segmented {
    /// Creates a horizontal headless segmented control keyed `key` in [`SegmentedMode::Radio`].
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            mode: SegmentedMode::Radio,
            activation: TabActivation::Automatic,
            label: None,
            description: None,
            orientation: None,
            axis: None,
            selection: RadioSelection::FromItems,
            wrap: true,
            disabled: false,
            return_activates: true,
            items: Vec::new(),
            container: None,
            render_item: None,
            bind_radio: None,
            bind_tabs: None,
            bind_toggle_key: None,
            bind_toggle_press: None,
            on_select_toggle: None,
        }
    }

    /// Resolves the next single-select value when segment `index` is activated.
    ///
    /// When `allow_empty` is `false`, returns `Some(index)`. When `allow_empty` is `true`,
    /// activating the already-selected segment clears selection to `None`.
    pub fn next_selected(current: Option<usize>, index: usize, allow_empty: bool) -> Option<usize> {
        if allow_empty && current == Some(index) {
            None
        } else {
            Some(index)
        }
    }

    /// Selects the accessibility role and selection mode ([`SegmentedMode::Radio`] by default).
    pub fn mode(mut self, mode: SegmentedMode) -> Self {
        self.mode = mode;
        self
    }

    /// Switches to [`SegmentedMode::Tabs`] (`tablist` / `tab` via [`Tabs::build_tablist`]).
    pub fn as_tabs(mut self) -> Self {
        self.mode = SegmentedMode::Tabs;
        self
    }

    /// Switches to [`SegmentedMode::Toggle`] (`group` / `button` with `aria-pressed`).
    pub fn as_toggle(mut self) -> Self {
        self.mode = SegmentedMode::Toggle;
        self
    }

    /// Sets [`TabActivation::Automatic`] (default) or [`TabActivation::Manual`] for
    /// [`SegmentedMode::Tabs`].
    pub fn activation(mut self, activation: TabActivation) -> Self {
        self.activation = activation;
        self
    }

    /// Accessible name (`aria-label`) for the segment container.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Accessible description (`aria-description`) for the segment container.
    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.description = Some(desc.into());
        self
    }

    /// Explicit `aria-orientation` (omitted in `Radio` and `Toggle` modes unless set; defaults to
    /// [`Orientation::Horizontal`] in `Tabs` mode).
    pub fn orientation(mut self, orientation: Orientation) -> Self {
        self.orientation = Some(orientation);
        self
    }

    /// Overrides the arrow-key navigation axis in [`SegmentedMode::Radio`] and
    /// [`SegmentedMode::Toggle`] (defaults to [`RovingAxis::Horizontal`], or
    /// [`RovingAxis::Vertical`] when [`Self::orientation`] is vertical).
    pub fn axis(mut self, axis: RovingAxis) -> Self {
        self.axis = Some(axis);
        self
    }

    /// Selects the segment at zero-based `index` when in bounds.
    pub fn selected(mut self, index: usize) -> Self {
        self.selection = RadioSelection::Index(index);
        self
    }

    /// Optional zero-based index of the selected segment (`None` leaves all segments unselected).
    pub fn selected_opt(mut self, index: Option<usize>) -> Self {
        self.selection = RadioSelection::Exact(index);
        self
    }

    /// Selects the first segment whose `id` matches `id` (`None` leaves all segments unselected).
    pub fn selected_id(mut self, id: Option<&str>) -> Self {
        self.selection = RadioSelection::Id(id.map(str::to_owned));
        self
    }

    /// Whether arrow navigation wraps around the ends (default `true`).
    pub fn wrap(mut self, wrap: bool) -> Self {
        self.wrap = wrap;
        self
    }

    /// Disables the entire control and every segment inside it, suppressing focus and activation.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Whether `Enter` activates the focused segment in addition to `Space` (default `true`) in
    /// [`SegmentedMode::Radio`] and [`SegmentedMode::Toggle`].
    pub fn press_on_return(mut self, enabled: bool) -> Self {
        self.return_activates = enabled;
        self
    }

    /// Appends one [`SegmentedItem`].
    pub fn item(mut self, item: SegmentedItem) -> Self {
        self.items.push(item);
        self
    }

    /// Appends multiple [`SegmentedItem`]s.
    pub fn items(mut self, items: impl IntoIterator<Item = SegmentedItem>) -> Self {
        self.items.extend(items);
        self
    }

    /// Supplies a custom container [`El`]. An explicit [`El::key`] already set on `container` is
    /// preserved; otherwise `key` is assigned when non-empty.
    pub fn container(mut self, container: El) -> Self {
        self.container = Some(container);
        self
    }

    /// Render-prop slot invoked for every segment with its [`SegmentedItemState`].
    pub fn render_item(mut self, render: impl Fn(SegmentedItemState<'_>) -> El + 'static) -> Self {
        self.render_item = Some(Box::new(render));
        self
    }

    /// Called when the user activates an enabled segment.
    pub fn on_select<S: 'static>(self, f: impl Fn(&mut S, usize, &str) + 'static) -> Self {
        self.on_select_tx(move |s: &mut S, i, id, _: &mut Tx| f(s, i, id))
    }

    /// [`Self::on_select`] receiving [`Tx`].
    pub fn on_select_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, usize, &str, &mut Tx) + 'static,
    ) -> Self {
        let f = Rc::new(f);
        let f_radio = f.clone();
        self.bind_radio = Some(Box::new(move |rg: RadioGroup| {
            rg.on_select_tx(move |s: &mut S, i, id, tx| f_radio(s, i, id, tx))
        }));
        let f_tabs = f.clone();
        self.bind_tabs = Some(Box::new(move |tabs: Tabs| {
            tabs.on_select_tx(move |s: &mut S, i, id, tx| f_tabs(s, i, id, tx))
        }));
        self.bind_toggle_key = Some(Box::new(|e: El, h| {
            e.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| h(s as &mut AnyState, ev, tx))
        }));
        self.bind_toggle_press = Some(Rc::new(|e: El, h| {
            e.chain_on_press_tx(move |s: &mut S, tx: &mut Tx| h(s as &mut AnyState, tx))
        }));
        self.on_select_toggle =
            Some(Rc::new(move |s: &mut AnyState, i: usize, id: &str, tx: &mut Tx| {
                if let Some(s) = s.downcast_mut::<S>() {
                    f(s, i, id, tx);
                }
            }));
        self
    }

    /// Builds the decorated segmented-control [`El`].
    pub fn build(self) -> El {
        match self.mode {
            SegmentedMode::Radio => self.build_radio(),
            SegmentedMode::Tabs => self.build_tabs(),
            SegmentedMode::Toggle => self.build_toggle(),
        }
    }

    fn effective_axis(&self) -> RovingAxis {
        self.axis.unwrap_or_else(|| match self.orientation {
            Some(Orientation::Vertical) => RovingAxis::Vertical,
            Some(Orientation::Horizontal) | None => RovingAxis::Horizontal,
        })
    }

    fn default_container(orientation: Option<Orientation>) -> El {
        match orientation {
            Some(Orientation::Vertical) => col(),
            Some(Orientation::Horizontal) | None => row(),
        }
    }

    fn build_radio(self) -> El {
        let axis = self.effective_axis();
        let container = self.container.unwrap_or_else(|| Self::default_container(self.orientation));
        let mut rg = RadioGroup::new(self.key)
            .axis(axis)
            .with_selection(self.selection)
            .wrap(self.wrap)
            .disabled(self.disabled)
            .press_on_return(self.return_activates)
            .container(container)
            .items(self.items.into_iter().map(SegmentedItem::into_radio_item));
        if let Some(orientation) = self.orientation {
            rg = rg.orientation(orientation);
        }
        if let Some(label) = self.label {
            rg = rg.label(label);
        }
        if let Some(desc) = self.description {
            rg = rg.description(desc);
        }
        if let Some(render) = self.render_item {
            rg = rg.render_item(move |st| {
                render(SegmentedItemState {
                    index: st.index,
                    id: st.id,
                    label: st.label,
                    description: st.description,
                    selected: st.checked,
                    disabled: st.disabled,
                })
            });
        }
        if let Some(bind) = self.bind_radio {
            rg = bind(rg);
        }
        rg.build()
    }

    fn build_tabs(self) -> El {
        let orientation = self.orientation.unwrap_or(Orientation::Horizontal);
        let count = self.items.len();
        let selected = self
            .selection
            .resolve_by(count, |i| self.items[i].id.as_str(), |i| self.items[i].selected);

        let mut container =
            self.container.unwrap_or_else(|| Self::default_container(Some(orientation)));
        if container.key_ref().is_none() && !self.key.is_empty() {
            container = container.key(self.key.clone());
        }
        if let Some(desc) = self.description {
            container = container.description(desc);
        }

        let has_group_select = self.bind_tabs.is_some();
        let mut tab_items = Vec::with_capacity(count);
        for (i, mut item) in self.items.into_iter().enumerate() {
            let is_disabled = self.disabled || item.disabled;
            let is_selected = selected == Some(i);
            let mut visual = if let Some(render) = &self.render_item {
                render(SegmentedItemState {
                    index: i,
                    id: &item.id,
                    label: &item.label,
                    description: item.description.as_deref(),
                    selected: is_selected,
                    disabled: is_disabled,
                })
            } else {
                item.visual.take().unwrap_or_else(el)
            };
            if visual.key_ref().is_none() && !self.key.is_empty() {
                visual = visual.key(format!("{}-item-{i}", self.key));
            }
            if let Some(desc) = item.description {
                visual = visual.description(desc);
            }
            if let Some(sc) =
                item.shortcut.as_deref().map(format_shortcut).filter(|s| !s.is_empty())
            {
                visual = visual.shortcut_hint(sc);
            }
            if !has_group_select {
                visual = item.acts.apply(visual, !is_disabled);
            }
            let label = nonblank(item.label).unwrap_or_default();
            let mut tab = TabItem::new(item.id, label).disabled(is_disabled).trigger(visual);
            if let Some(ctrl) = item.controls {
                tab = tab.controls(ctrl);
            }
            tab_items.push(tab);
        }

        let mut tabs = Tabs::new(self.key)
            .orientation(orientation)
            .activation(self.activation)
            .selected_opt(selected)
            .wrap(self.wrap)
            .tablist(container)
            .tabs(tab_items);
        if let Some(label) = self.label {
            tabs = tabs.label(label);
        }
        if !self.disabled
            && let Some(bind) = self.bind_tabs
        {
            tabs = bind(tabs);
        }
        let mut built = tabs.build_tablist();
        if self.disabled {
            built = built.disabled(true);
        }
        built
    }

    fn build_toggle(self) -> El {
        let axis = self.effective_axis();
        let count = self.items.len();
        let resolved_sel = self
            .selection
            .resolve_by(count, |i| self.items[i].id.as_str(), |i| self.items[i].selected);

        let mut root = self.container.unwrap_or_else(|| Self::default_container(self.orientation));
        if root.key_ref().is_none() && !self.key.is_empty() {
            root = root.key(self.key.clone());
        }
        root = root.role("group").focus_group().disabled(self.disabled);
        if let Some(orientation) = self.orientation {
            root = root.orientation(orientation);
        }
        if let Some(label) = self.label {
            root = root.label(label);
        }
        if let Some(desc) = self.description {
            root = root.description(desc);
        }

        let has_key_handler = !self.disabled && self.bind_toggle_key.is_some();
        let mut resolved = Vec::with_capacity(count);
        for (i, mut item) in self.items.into_iter().enumerate() {
            let is_disabled = self.disabled || item.disabled;
            let is_selected = self.selection.is_selected(i, item.selected, resolved_sel);
            let visual = if let Some(render) = &self.render_item {
                render(SegmentedItemState {
                    index: i,
                    id: &item.id,
                    label: &item.label,
                    description: item.description.as_deref(),
                    selected: is_selected,
                    disabled: is_disabled,
                })
            } else {
                item.visual.take().unwrap_or_else(el)
            };
            let (item_key, has_explicit_key) = match visual.key_ref() {
                Some(k) => (k.to_owned(), true),
                None if !self.key.is_empty() => (format!("{}-item-{i}", self.key), false),
                None => (format!("item-{i}"), false),
            };
            let assign_key = !has_explicit_key && (!self.key.is_empty() || has_key_handler);
            resolved.push((item, visual, item_key, assign_key, is_selected, is_disabled));
        }

        let active_stop = resolved
            .iter()
            .position(|(_, _, _, _, sel, dis)| *sel && !*dis)
            .or_else(|| resolved.iter().position(|(_, _, _, _, _, dis)| !*dis));

        if !self.disabled
            && let Some(bind_key) = self.bind_toggle_key
        {
            let meta: Rc<[NavMeta]> = resolved
                .iter()
                .map(|(item, _, key, _, _, is_disabled)| NavMeta {
                    id: item.id.clone(),
                    key: key.clone(),
                    label: item.label.clone(),
                    disabled: *is_disabled,
                })
                .collect();
            let handler = make_roving_handler(
                meta,
                RovingGroupConfig {
                    axis,
                    wrap: self.wrap,
                    return_activates: self.return_activates,
                    select_on_move: false,
                    fallback_active: active_stop,
                },
                self.on_select_toggle.clone(),
            );
            root = bind_key(root, handler);
        }

        let mut built_items = Vec::with_capacity(count);
        for (i, (item, mut visual, item_key, assign_key, is_selected, is_disabled)) in
            resolved.into_iter().enumerate()
        {
            if assign_key {
                visual = visual.key(item_key);
            }
            let id = item.id;
            let mut toggle = Toggle::new(is_selected, visual)
                .disabled(is_disabled)
                .press_on_return(self.return_activates && item.return_activates)
                .with_acts(item.acts);
            if !item.label.trim().is_empty() {
                toggle = toggle.label(item.label);
            }
            if let Some(desc) = item.description {
                toggle = toggle.description(desc);
            }
            let mut node =
                toggle.build().focus_selected(active_stop == Some(i)).position_in_set(i + 1, count);
            if let Some(sc) =
                item.shortcut.as_deref().map(format_shortcut).filter(|s| !s.is_empty())
            {
                node = node.shortcut_hint(sc);
            }
            if let Some(ctrl) = item.controls.and_then(nonblank) {
                node = node.controls(ctrl);
            }
            if !is_disabled
                && let (Some(bind_press), Some(on_select)) =
                    (&self.bind_toggle_press, &self.on_select_toggle)
            {
                let cb = on_select.clone();
                node = bind_press(
                    node,
                    Rc::new(move |s: &mut AnyState, tx: &mut Tx| cb(s, i, &id, tx)),
                );
            }
            built_items.push(node);
        }

        root.children(built_items)
    }
}

#[cfg(test)]
#[path = "segmented_tests.rs"]
mod tests;