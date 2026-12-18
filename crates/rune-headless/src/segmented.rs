//! Composable headless [`Segmented`] and [`SegmentedItem`] primitives supporting mutually
//! exclusive radio-group segments ([`SegmentedMode::Radio`], delegating to [`RadioGroup`]),
//! tab-bar segments ([`SegmentedMode::Tabs`], delegating to [`Tabs::build_tablist`]), and
//! toggle-button groups ([`SegmentedMode::Toggle`], delegating to [`Toggle`] and [`crate::RovingFocus`]).

use rune::{El, Orientation, el};

use super::controls::Toggle;
use super::radio::{
    ChoiceGroupMeta, ChoiceItemMeta, RadioGroup, impl_choice_group_setters,
    impl_choice_item_setters,
};
use super::roving::RovingAxis;
use super::tabs::{TabActivation, TabItem, Tabs};
use crate::nonblank;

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
    /// Whether this segment is `aria-disabled` (focusable, non-interactive).
    pub aria_disabled: bool,
}

impl<'a> SegmentedItemState<'a> {
    fn from_meta(
        index: usize,
        item: &'a ChoiceItemMeta,
        selected: bool,
        disabled: bool,
        aria_disabled: bool,
    ) -> Self {
        Self {
            index,
            id: &item.id,
            label: &item.label,
            description: item.description.as_deref(),
            selected,
            disabled,
            aria_disabled,
        }
    }
}

/// One segment inside a headless [`Segmented`] control.
pub struct SegmentedItem {
    meta: ChoiceItemMeta,
}

impl_choice_item_setters!(SegmentedItem, selected, is_selected, "segment");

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
    group: ChoiceGroupMeta,
    mode: SegmentedMode,
    activation: TabActivation,
    render_item: Option<RenderSegment>,
}

impl_choice_group_setters!(Segmented, SegmentedItem, SegmentedItemState);

impl Segmented {
    /// Creates a horizontal headless segmented control keyed `key` in [`SegmentedMode::Radio`].
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            group: ChoiceGroupMeta::new(key),
            mode: SegmentedMode::Radio,
            activation: TabActivation::Automatic,
            render_item: None,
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

    /// Builds the decorated segmented-control [`El`].
    pub fn build(self) -> El {
        match self.mode {
            SegmentedMode::Radio => self.build_radio(),
            SegmentedMode::Tabs => self.build_tabs(),
            SegmentedMode::Toggle => self.build_toggle(),
        }
    }

    fn effective_axis(&self) -> RovingAxis {
        self.group.axis.unwrap_or(match self.group.orientation {
            Some(Orientation::Vertical) => RovingAxis::Vertical,
            Some(Orientation::Horizontal) | None => RovingAxis::Horizontal,
        })
    }

    fn build_radio(mut self) -> El {
        self.group.axis = Some(self.effective_axis());
        if self.group.container.is_none() {
            self.group.container = Some(ChoiceGroupMeta::default_container(
                self.group.orientation,
                true,
            ));
        }
        let mut rg = RadioGroup::from_group(self.group);
        if let Some(render) = self.render_item {
            rg = rg.render_item(move |st| {
                render(SegmentedItemState {
                    index: st.index,
                    id: st.id,
                    label: st.label,
                    description: st.description,
                    selected: st.checked,
                    disabled: st.disabled,
                    aria_disabled: st.aria_disabled,
                })
            });
        }
        rg.build()
    }

    fn build_tabs(self) -> El {
        let axis = self.effective_axis();
        let orientation = self.group.orientation.unwrap_or(Orientation::Horizontal);
        let selected = self.group.resolve_selection();

        let mut container = self
            .group
            .container
            .unwrap_or_else(|| ChoiceGroupMeta::default_container(Some(orientation), true));
        if container.key_ref().is_none() && !self.group.key.is_empty() {
            container = container.key(self.group.key.clone());
        }
        if let Some(desc) = self.group.description {
            container = container.description(desc);
        }

        let tab_items: Vec<TabItem> = self
            .group
            .items
            .into_iter()
            .enumerate()
            .map(|(i, mut item)| {
                let is_disabled = self.group.disabled || item.disabled;
                let is_aria_disabled =
                    !is_disabled && (self.group.aria_disabled || item.aria_disabled);
                let interactive = !is_disabled && !is_aria_disabled;
                let mut visual = self
                    .render_item
                    .as_ref()
                    .map(|r| {
                        r(SegmentedItemState::from_meta(
                            i,
                            &item,
                            selected == Some(i),
                            is_disabled,
                            is_aria_disabled,
                        ))
                    })
                    .unwrap_or_else(|| item.visual.take().unwrap_or_else(el));
                if visual.key_ref().is_none() && !self.group.key.is_empty() {
                    visual = visual.key(format!("{}-item-{i}", self.group.key));
                }
                if let Some(desc) = item.description {
                    visual = visual.description(desc);
                }
                visual = ChoiceItemMeta::apply_shortcut(visual, item.shortcut.as_deref());
                visual = item.acts.apply(visual, interactive);
                let label = nonblank(item.label).unwrap_or_default();
                let mut tab = TabItem::new(item.id, label)
                    .disabled(is_disabled)
                    .aria_disabled(is_aria_disabled)
                    .press_on_return(self.group.return_activates && item.return_activates)
                    .trigger(visual);
                if let Some(ctrl) = item.controls {
                    tab = tab.controls(ctrl);
                }
                tab
            })
            .collect();

        let activation = if !self.group.focus_follows {
            TabActivation::Manual
        } else {
            self.activation
        };
        let mut tabs = Tabs::new(self.group.key)
            .orientation(orientation)
            .axis(axis)
            .activation(activation)
            .selected_opt(selected)
            .wrap(self.group.wrap)
            .tablist(container)
            .tabs(tab_items);
        if let Some(label) = self.group.label {
            tabs = tabs.label(label);
        }
        if !self.group.disabled
            && let Some(on_select) = self.group.on_select
        {
            tabs = tabs.on_select_handler(on_select);
        }
        let mut built = tabs.build_tablist();
        if self.group.disabled {
            built = built.disabled(true);
        } else if self.group.aria_disabled {
            built = built.aria_disabled(true);
        }
        built
    }

    fn build_toggle(mut self) -> El {
        let axis = self.effective_axis();
        let resolved_sel = self.group.resolve_selection();
        let mut root = self.group.build_roving_root("group", true);
        let has_key_handler = !self.group.disabled
            && (self.group.on_select.is_some()
                || (!self.group.items.is_empty() && !self.group.key.is_empty()));
        let render_item = self.render_item;
        let resolved = self.group.resolve_items(
            resolved_sel,
            has_key_handler,
            |i, item, selected, disabled, aria_disabled| {
                render_item.as_ref().map(|r| {
                    r(SegmentedItemState::from_meta(
                        i,
                        item,
                        selected,
                        disabled,
                        aria_disabled,
                    ))
                })
            },
        );

        let active_stop = resolved
            .iter()
            .position(|r| r.selected && !r.disabled)
            .or_else(|| resolved.iter().position(|r| !r.disabled));
        if has_key_handler {
            root = self
                .group
                .attach_roving_handler(root, &resolved, axis, false, active_stop);
        }

        let count = resolved.len();
        let built_items: Vec<El> = resolved
            .into_iter()
            .enumerate()
            .map(|(i, mut r)| {
                let visual = if r.assign_key {
                    r.visual.key(r.item_key)
                } else {
                    r.visual
                };
                let id = std::mem::take(&mut r.meta.id);
                let interactive = !r.disabled && !r.aria_disabled;
                let node = Toggle::new(r.selected, visual)
                    .disabled(r.disabled)
                    .aria_disabled(r.aria_disabled)
                    .press_on_return(self.group.return_activates && r.meta.return_activates)
                    .build()
                    .focus_selected(active_stop == Some(i))
                    .position_in_set(i + 1, count);
                let node = r.meta.apply_chrome(node, interactive);
                self.group.chain_select(node, i, id, !interactive)
            })
            .collect();

        root.children(built_items)
    }
}

#[cfg(test)]
#[path = "segmented_tests.rs"]
mod tests;
