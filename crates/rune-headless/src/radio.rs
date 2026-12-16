//! Composable headless [`RadioGroup`] and [`RadioItem`] primitives with WAI-ARIA `radiogroup` /
//! `radio` roles, `aria-checked`, disabled-item skipping, roving keyboard navigation (arrows,
//! `Home`, `End`, RTL inversion), `Space` / `Enter` activation, and caller-supplied visuals.

use std::rc::Rc;

use rune::{El, Key, KeyHandler, Mods, Orientation, TxHandler, col, el, row};

use super::controls::swallow_aria_disabled_activate;
use super::roving::{RovingAxis, RovingFocus, RovingOutcome};
use crate::{Acts, ItemHandler, format_shortcut, nonblank};

type RenderRadio = Box<dyn Fn(RadioItemState<'_>) -> El>;

#[derive(Default)]
pub(crate) enum RadioSelection {
    #[default]
    FromItems,
    Index(usize),
    Exact(Option<usize>),
    Id(Option<String>),
}

impl RadioSelection {
    fn resolve(&self, items: &[ChoiceItemMeta]) -> Option<usize> {
        let count = items.len();
        match self {
            Self::FromItems => (0..count).find(|&i| items[i].selected),
            Self::Index(idx) => (*idx < count).then_some(*idx),
            Self::Exact(opt) => opt.filter(|&i| i < count),
            Self::Id(opt) => opt
                .as_deref()
                .and_then(|id| (0..count).find(|&i| items[i].id == id)),
        }
    }

    fn is_selected(&self, index: usize, item_flag: bool, resolved: Option<usize>) -> bool {
        match self {
            Self::FromItems => item_flag,
            Self::Index(_) | Self::Exact(_) | Self::Id(_) => resolved == Some(index),
        }
    }
}

struct NavMeta {
    id: String,
    key: String,
    label: String,
    disabled: bool,
    aria_disabled: bool,
}

pub(crate) struct ChoiceItemMeta {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) description: Option<String>,
    pub(crate) controls: Option<String>,
    pub(crate) shortcut: Option<String>,
    pub(crate) selected: bool,
    pub(crate) disabled: bool,
    pub(crate) aria_disabled: bool,
    pub(crate) return_activates: bool,
    pub(crate) visual: Option<El>,
    pub(crate) acts: Acts,
}

impl ChoiceItemMeta {
    #[inline]
    pub(crate) fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self::new_inner(id.into(), label.into())
    }

    fn new_inner(id: String, label: String) -> Self {
        Self {
            id,
            label,
            description: None,
            controls: None,
            shortcut: None,
            selected: false,
            disabled: false,
            aria_disabled: false,
            return_activates: true,
            visual: None,
            acts: Acts::default(),
        }
    }

    pub(crate) fn apply_shortcut(mut node: El, shortcut: Option<&str>) -> El {
        if let Some(sc) = shortcut.map(format_shortcut).filter(|s| !s.is_empty()) {
            node = node.shortcut_hint(sc);
        }
        node
    }

    pub(crate) fn apply_chrome(self, mut node: El, enabled: bool) -> El {
        if let Some(label) = nonblank(self.label) {
            node = node.label(label);
        }
        if let Some(desc) = self.description {
            node = node.description(desc);
        }
        node = Self::apply_shortcut(node, self.shortcut.as_deref());
        if let Some(ctrl) = self.controls.and_then(nonblank) {
            node = node.controls(ctrl);
        }
        self.acts.apply(node, enabled)
    }
}

pub(crate) struct ResolvedChoiceItem {
    pub(crate) meta: ChoiceItemMeta,
    pub(crate) visual: El,
    pub(crate) item_key: String,
    pub(crate) assign_key: bool,
    pub(crate) selected: bool,
    pub(crate) disabled: bool,
    pub(crate) aria_disabled: bool,
}

pub(crate) struct ChoiceGroupMeta {
    pub(crate) key: String,
    pub(crate) label: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) orientation: Option<Orientation>,
    pub(crate) axis: Option<RovingAxis>,
    pub(crate) selection: RadioSelection,
    pub(crate) wrap: bool,
    pub(crate) disabled: bool,
    pub(crate) aria_disabled: bool,
    pub(crate) focus_follows: bool,
    pub(crate) return_activates: bool,
    pub(crate) items: Vec<ChoiceItemMeta>,
    pub(crate) container: Option<El>,
    pub(crate) on_select: Option<ItemHandler>,
}

impl ChoiceGroupMeta {
    #[inline]
    pub(crate) fn new(key: impl Into<String>) -> Self {
        Self::new_inner(key.into())
    }

    fn new_inner(key: String) -> Self {
        Self {
            key,
            label: None,
            description: None,
            orientation: None,
            axis: None,
            selection: RadioSelection::FromItems,
            wrap: true,
            disabled: false,
            aria_disabled: false,
            focus_follows: true,
            return_activates: true,
            items: Vec::new(),
            container: None,
            on_select: None,
        }
    }

    pub(crate) fn default_container(
        orientation: Option<Orientation>,
        default_horizontal: bool,
    ) -> El {
        match orientation {
            Some(Orientation::Horizontal) => row(),
            Some(Orientation::Vertical) => col(),
            None if default_horizontal => row(),
            None => col(),
        }
    }

    pub(crate) fn resolve_selection(&self) -> Option<usize> {
        self.selection.resolve(&self.items)
    }

    pub(crate) fn build_roving_root(&mut self, role: &'static str, default_horizontal: bool) -> El {
        let mut root = self
            .container
            .take()
            .unwrap_or_else(|| Self::default_container(self.orientation, default_horizontal));
        if root.key_ref().is_none() && !self.key.is_empty() {
            root = root.key(self.key.clone());
        }
        root = root.role(role).focus_group();
        if !self.focus_follows {
            root = root.no_focus_follows();
        }
        root = if self.disabled {
            root.disabled(true)
        } else if self.aria_disabled {
            root.aria_disabled(true)
        } else {
            root.disabled(false)
        };
        if let Some(orientation) = self.orientation {
            root = root.orientation(orientation);
        }
        if let Some(label) = self.label.take() {
            root = root.label(label);
        }
        if let Some(desc) = self.description.take() {
            root = root.description(desc);
        }
        root
    }

    pub(crate) fn resolve_items(
        &mut self,
        resolved_sel: Option<usize>,
        has_key_handler: bool,
        mut render: impl FnMut(usize, &ChoiceItemMeta, bool, bool, bool) -> Option<El>,
    ) -> Vec<ResolvedChoiceItem> {
        let items = std::mem::take(&mut self.items);
        let mut resolved = Vec::with_capacity(items.len());
        for (i, mut meta) in items.into_iter().enumerate() {
            let disabled = self.disabled || meta.disabled;
            let aria_disabled = !disabled && (self.aria_disabled || meta.aria_disabled);
            let selected = self.selection.is_selected(i, meta.selected, resolved_sel);
            let visual = render(i, &meta, selected, disabled, aria_disabled)
                .unwrap_or_else(|| meta.visual.take().unwrap_or_else(el));
            let (item_key, has_explicit_key) = match visual.key_ref() {
                Some(k) => (k.to_owned(), true),
                None if !self.key.is_empty() => (format!("{}-item-{i}", self.key), false),
                None => (format!("item-{i}"), false),
            };
            let assign_key = !has_explicit_key && (!self.key.is_empty() || has_key_handler);
            resolved.push(ResolvedChoiceItem {
                meta,
                visual,
                item_key,
                assign_key,
                selected,
                disabled,
                aria_disabled,
            });
        }
        resolved
    }

    pub(crate) fn attach_roving_handler(
        &self,
        root: El,
        resolved: &[ResolvedChoiceItem],
        axis: RovingAxis,
        select_on_move: bool,
        fallback_active: Option<usize>,
    ) -> El {
        let meta: Rc<[NavMeta]> = resolved
            .iter()
            .map(|r| NavMeta {
                id: r.meta.id.clone(),
                key: r.item_key.clone(),
                label: r.meta.label.clone(),
                disabled: r.disabled,
                aria_disabled: r.aria_disabled,
            })
            .collect();
        let wrap = self.wrap;
        let return_activates = self.return_activates;
        let on_select = self.on_select.clone();
        root.on_key_handler(KeyHandler::from_erased(move |s, ev, tx| -> bool {
            if (ev.key == Key::Enter && !return_activates)
                || matches!(ev.key, Key::PageUp | Key::PageDown)
            {
                return false;
            }
            let focused_idx = tx
                .focused()
                .and_then(|k| meta.iter().position(|m| m.key == k))
                .or(fallback_active);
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
                    if select_on_move
                        && !meta[idx].aria_disabled
                        && let Some(cb) = &on_select
                    {
                        cb(s, idx, &meta[idx].id, tx);
                    }
                    true
                }
                RovingOutcome::Activate(idx) => {
                    if meta[idx].aria_disabled {
                        tx.live_only();
                        true
                    } else if let Some(cb) = &on_select {
                        cb(s, idx, &meta[idx].id, tx);
                        true
                    } else {
                        false
                    }
                }
                RovingOutcome::Escape | RovingOutcome::Ignored => {
                    // Prevent Rune's generic `focus_group()` handler from mapping cross-axis arrows
                    // when the caller constrained this group to a single axis.
                    ev.mods == Mods::default()
                        && match axis {
                            RovingAxis::Horizontal => matches!(ev.key, Key::Up | Key::Down),
                            RovingAxis::Vertical => matches!(ev.key, Key::Left | Key::Right),
                            RovingAxis::Both => false,
                        }
                }
            }
        }))
    }

    pub(crate) fn chain_select(&self, node: El, index: usize, id: String, disabled: bool) -> El {
        if !disabled && let Some(on_select) = &self.on_select {
            let cb = on_select.clone();
            node.chain_on_press(TxHandler::from_erased(move |s, tx| cb(s, index, &id, tx)))
        } else {
            node
        }
    }
}

macro_rules! impl_choice_item_setters {
    ($ty:ty, $sel_setter:ident, $sel_getter:ident, $noun:literal) => {
        impl $ty {
            #[doc = concat!("Creates a ", $noun, " with stable `id` and accessible `label`.")]
            pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
                Self { meta: $crate::radio::ChoiceItemMeta::new(id, label) }
            }

            /// Optional accessible description (`aria-description`). Preserves `""` so callers can
            /// suppress [`El::help`](rune::El::help) description fallback.
            pub fn description(mut self, desc: impl Into<String>) -> Self {
                self.meta.description = Some(desc.into());
                self
            }

            #[doc = concat!("Sets `aria-controls` to the key of the element controlled by this ", $noun, ".")]
            pub fn controls(mut self, key: impl Into<String>) -> Self {
                self.meta.controls = Some(key.into());
                self
            }

            /// Shortcut hint exposed to assistive technology (accepts display text or accelerator syntax).
            pub fn shortcut(mut self, shortcut: impl Into<String>) -> Self {
                self.meta.shortcut = $crate::nonblank(shortcut);
                self
            }

            #[doc = concat!("Marks this ", $noun, " selected / checked when no group-level selection setter is called.")]
            pub fn $sel_setter(mut self, selected: bool) -> Self {
                self.meta.selected = selected;
                self
            }

            #[doc = concat!("Disables the ", $noun, ": removes it from focus/roving order and drops press handlers.")]
            pub fn disabled(mut self, disabled: bool) -> Self {
                self.meta.disabled = disabled;
                self
            }

            #[doc = concat!("Marks this ", $noun, " `aria-disabled` while keeping it focusable and dropping activation handlers.")]
            pub fn aria_disabled(mut self, disabled: bool) -> Self {
                self.meta.aria_disabled = disabled;
                self
            }

            #[doc = concat!("Whether `Enter` activates this ", $noun, " while focused in addition to `Space` (default `true`).")]
            pub fn press_on_return(mut self, enabled: bool) -> Self {
                self.meta.return_activates = enabled;
                self
            }

            #[doc = concat!("Custom visual [`El`](rune::El) for this ", $noun, ". An explicit [`El::key`](rune::El::key) already set on `visual` is preserved.")]
            pub fn visual(mut self, visual: rune::El) -> Self {
                self.meta.visual = Some(visual);
                self
            }

            #[doc = concat!("Per-", $noun, " activation handler invoked when enabled.")]
            pub fn on_select<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
                self.meta.acts.press(f);
                self
            }

            /// [`Self::on_select`] receiving [`Tx`](rune::Tx).
            pub fn on_select_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut rune::Tx) + 'static) -> Self {
                self.meta.acts.press_tx(f);
                self
            }

            /// State-independent activation handler receiving [`Tx`](rune::Tx).
            pub fn on_select_tx_any(mut self, f: impl Fn(&mut rune::Tx) + 'static) -> Self {
                self.meta.acts.press_tx_any(f);
                self
            }

            /// Installs a pre-erased [`TxHandler`](rune::TxHandler) activation handler (dropped when disabled).
            pub fn on_select_handler(mut self, handler: rune::TxHandler) -> Self {
                self.meta.acts.press_handler(handler);
                self
            }

            /// Replaces any queued activation handlers with those collected in `acts`.
            pub fn with_acts(mut self, acts: $crate::Acts) -> Self {
                self.meta.acts = acts;
                self
            }

            /// Returns this item's stable identifier.
            pub fn id(&self) -> &str {
                &self.meta.id
            }

            /// Returns this item's accessible label.
            pub fn label(&self) -> &str {
                &self.meta.label
            }

            /// Returns whether this item is marked selected / checked.
            pub fn $sel_getter(&self) -> bool {
                self.meta.selected
            }

            /// Returns whether this item is marked disabled.
            pub fn is_disabled(&self) -> bool {
                self.meta.disabled
            }
        }
    };
}
pub(crate) use impl_choice_item_setters;

macro_rules! impl_choice_group_setters {
    ($ty:ty, $item:ty, $state:ident) => {
        impl $ty {
            /// Accessible name (`aria-label`) for the group container.
            pub fn label(mut self, label: impl Into<String>) -> Self {
                self.group.label = $crate::nonblank(label);
                self
            }

            /// Accessible description (`aria-description`) for the group container.
            pub fn description(mut self, desc: impl Into<String>) -> Self {
                self.group.description = Some(desc.into());
                self
            }

            /// Explicit `aria-orientation` for the group container.
            pub fn orientation(mut self, orientation: rune::Orientation) -> Self {
                self.group.orientation = Some(orientation);
                self
            }

            /// Arrow-key navigation axis for roving keyboard focus.
            pub fn axis(mut self, axis: $crate::RovingAxis) -> Self {
                self.group.axis = Some(axis);
                self
            }

            /// Selects the item at zero-based `index` when in bounds.
            pub fn selected(mut self, index: usize) -> Self {
                self.group.selection = $crate::radio::RadioSelection::Index(index);
                self
            }

            /// Optional zero-based index of the selected item (`None` leaves all items unselected).
            pub fn selected_opt(mut self, index: Option<usize>) -> Self {
                self.group.selection = $crate::radio::RadioSelection::Exact(index);
                self
            }

            /// Selects the first item whose `id` matches `id` (`None` leaves all items unselected).
            pub fn selected_id(mut self, id: Option<&str>) -> Self {
                self.group.selection = $crate::radio::RadioSelection::Id(id.map(str::to_owned));
                self
            }

            /// Whether arrow navigation wraps around the ends (default `true`).
            pub fn wrap(mut self, wrap: bool) -> Self {
                self.group.wrap = wrap;
                self
            }

            /// Disables the entire group and every item inside it, suppressing focus and activation.
            pub fn disabled(mut self, disabled: bool) -> Self {
                self.group.disabled = disabled;
                self
            }

            /// Marks the group `aria-disabled` while keeping items focusable and dropping activation handlers.
            pub fn aria_disabled(mut self, disabled: bool) -> Self {
                self.group.aria_disabled = disabled;
                self
            }

            /// Disables selection-follows-focus so arrows move focus without activating items.
            pub fn no_focus_follows(mut self) -> Self {
                self.group.focus_follows = false;
                self
            }

            /// Whether `Enter` activates the focused item in addition to `Space` (default `true`).
            pub fn press_on_return(mut self, enabled: bool) -> Self {
                self.group.return_activates = enabled;
                self
            }

            /// Appends one item.
            pub fn item(mut self, item: $item) -> Self {
                self.group.items.push(item.meta);
                self
            }

            /// Appends multiple items.
            pub fn items(mut self, items: impl IntoIterator<Item = $item>) -> Self {
                self.group
                    .items
                    .extend(items.into_iter().map(|item| item.meta));
                self
            }

            /// Supplies a custom outer container [`El`](rune::El). An explicit
            /// [`El::key`](rune::El::key) already set on `container` is preserved; otherwise
            /// `key` is assigned when non-empty.
            pub fn container(mut self, container: rune::El) -> Self {
                self.group.container = Some(container);
                self
            }

            /// Render-prop slot invoked for every item with its item state.
            pub fn render_item(
                mut self,
                render: impl Fn($state<'_>) -> rune::El + 'static,
            ) -> Self {
                self.render_item = Some(Box::new(render));
                self
            }

            /// Called when the user activates an enabled item.
            pub fn on_select<S: 'static>(self, f: impl Fn(&mut S, usize, &str) + 'static) -> Self {
                self.on_select_tx(move |s: &mut S, i, id, _: &mut rune::Tx| f(s, i, id))
            }

            /// [`Self::on_select`] receiving [`Tx`](rune::Tx).
            pub fn on_select_tx<S: 'static>(
                self,
                f: impl Fn(&mut S, usize, &str, &mut rune::Tx) + 'static,
            ) -> Self {
                self.on_select_handler(std::rc::Rc::new(move |s, i, id, tx| {
                    if let Some(s) = s.cast::<S>() {
                        f(s, i, id, tx);
                    }
                }))
            }

            /// Installs a pre-erased [`ItemHandler`](crate::ItemHandler) for item activation,
            /// chaining after any per-item press handler.
            pub fn on_select_handler(mut self, handler: $crate::ItemHandler) -> Self {
                self.group.on_select = Some(handler);
                self
            }
        }
    };
}
pub(crate) use impl_choice_group_setters;

/// State passed to [`RadioGroup::render_item`] for each radio option.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RadioItemState<'a> {
    /// Zero-based index of the radio item.
    pub index: usize,
    /// Stable identifier of the radio item.
    pub id: &'a str,
    /// Accessible label of the radio item.
    pub label: &'a str,
    /// Optional accessible description of the radio item.
    pub description: Option<&'a str>,
    /// Whether this radio item is currently checked (`aria-checked="true"`).
    pub checked: bool,
    /// Whether this radio item is disabled (individually or via its parent [`RadioGroup`]).
    pub disabled: bool,
    /// Whether this radio item is `aria-disabled` (focusable, non-interactive).
    pub aria_disabled: bool,
}

struct RadioWire {
    checked: bool,
    disabled: bool,
    aria_disabled: bool,
    return_activates: bool,
    position: Option<(usize, usize)>,
    assign_key: Option<String>,
}

/// Headless radio option (`role="radio"`, `aria-checked`) usable either standalone via
/// [`RadioItem::build`] or inside a [`RadioGroup`].
pub struct RadioItem {
    meta: ChoiceItemMeta,
}

impl_choice_item_setters!(RadioItem, checked, is_checked, "radio item");

impl RadioItem {
    fn apply_to(self, visual: El, wire: RadioWire) -> El {
        let interactive = !wire.disabled && !wire.aria_disabled;
        let mut e = match wire.assign_key {
            Some(key) => visual.key(key),
            None => visual,
        };
        e = e.role("radio").checked(wire.checked).focus_selected(wire.checked);
        e = if wire.disabled {
            e.focusable(false).disabled(true)
        } else if wire.aria_disabled {
            swallow_aria_disabled_activate(
                e.focusable(true).aria_disabled(true),
                wire.return_activates,
            )
        } else {
            e.focusable(true).disabled(false)
        };
        if let Some((pos, size)) = wire.position {
            e = e.position_in_set(pos, size);
        }
        if interactive && wire.return_activates {
            e = e.press_on_return();
        }
        self.meta.apply_chrome(e, interactive)
    }

    /// Builds a standalone `role="radio"` [`El`] around [`Self::visual`] (or an empty `el()`).
    pub fn build(mut self) -> El {
        let visual = self.meta.visual.take().unwrap_or_else(el);
        let wire = RadioWire {
            checked: self.meta.selected,
            disabled: self.meta.disabled,
            aria_disabled: !self.meta.disabled && self.meta.aria_disabled,
            return_activates: self.meta.return_activates,
            position: None,
            assign_key: None,
        };
        self.apply_to(visual, wire)
    }
}

/// Composable headless radio group builder (`role="radiogroup"`, `role="radio"`, `aria-checked`)
/// with roving arrow / `Home` / `End` keyboard navigation, RTL inversion, disabled-item skipping,
/// and zero default visual chrome.
///
/// Follows the WAI-ARIA Radio Group pattern:
/// - All four arrow keys navigate and move selection by default ([`RovingAxis::Both`]); call
///   [`Self::axis`] to constrain navigation to a single axis.
/// - `orientation` (`aria-orientation`) is left unset unless explicitly specified via
///   [`Self::orientation`].
/// - Moving with arrows, `Home`, or `End` skips disabled items, wraps at group bounds by default,
///   and selects the newly focused item immediately.
/// - `Space` (and `Enter` unless [`Self::press_on_return`] is set to `false`) selects the focused
///   radio item.
pub struct RadioGroup {
    group: ChoiceGroupMeta,
    items_container: Option<El>,
    render_item: Option<RenderRadio>,
}

impl_choice_group_setters!(RadioGroup, RadioItem, RadioItemState);

impl RadioGroup {
    /// Creates a headless radio group keyed `key` with bidirectional wrapping roving focus
    /// ([`RovingAxis::Both`]).
    pub fn new(key: impl Into<String>) -> Self {
        Self::from_group(ChoiceGroupMeta::new(key))
    }

    pub(crate) fn from_group(group: ChoiceGroupMeta) -> Self {
        Self {
            group,
            items_container: None,
            render_item: None,
        }
    }

    /// Optional inner container [`El`] that wraps the radio items inside the outer `radiogroup`
    /// container (for example when header label and description elements precede an `items` stack).
    pub fn items_container(mut self, container: El) -> Self {
        self.items_container = Some(container);
        self
    }

    /// Builds the decorated `radiogroup` [`El`] containing all radio items.
    pub fn build(mut self) -> El {
        let resolved_sel = self.group.resolve_selection();
        let mut root = self.group.build_roving_root("radiogroup", false);
        let has_key_handler = !self.group.disabled && self.group.on_select.is_some();
        let render_item = self.render_item;
        let resolved = self.group.resolve_items(
            resolved_sel,
            has_key_handler,
            |i, item, checked, disabled, aria_disabled| {
                render_item.as_ref().map(|render| {
                    render(RadioItemState {
                        index: i,
                        id: &item.id,
                        label: &item.label,
                        description: item.description.as_deref(),
                        checked,
                        disabled,
                        aria_disabled,
                    })
                })
            },
        );
        if has_key_handler {
            let axis = self.group.axis.unwrap_or(RovingAxis::Both);
            root = self.group.attach_roving_handler(
                root,
                &resolved,
                axis,
                self.group.focus_follows,
                resolved_sel,
            );
        }

        let count = resolved.len();
        let built_items: Vec<El> = resolved
            .into_iter()
            .enumerate()
            .map(|(i, mut r)| {
                let id = std::mem::take(&mut r.meta.id);
                let item_return = self.group.return_activates && r.meta.return_activates;
                let node = RadioItem { meta: r.meta }.apply_to(
                    r.visual,
                    RadioWire {
                        checked: r.selected,
                        disabled: r.disabled,
                        aria_disabled: r.aria_disabled,
                        return_activates: item_return,
                        position: Some((i + 1, count)),
                        assign_key: r.assign_key.then_some(r.item_key),
                    },
                );
                self.group.chain_select(node, i, id, r.disabled || r.aria_disabled)
            })
            .collect();

        match self.items_container {
            Some(inner) => root.child(inner.children(built_items)),
            None => root.children(built_items),
        }
    }
}

#[cfg(test)]
#[path = "radio_tests.rs"]
mod tests;
