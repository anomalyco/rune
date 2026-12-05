//! Composable headless [`RadioGroup`] and [`RadioItem`] primitives with WAI-ARIA `radiogroup` /
//! `radio` roles, `aria-checked`, disabled-item skipping, roving keyboard navigation (arrows,
//! `Home`, `End`, RTL inversion), `Space` / `Enter` activation, and caller-supplied visuals.

use std::any::Any;
use std::rc::Rc;

use rune::{El, Key, KeyEvent, Mods, Orientation, Tx, col, el, row};

use super::roving::{RovingAxis, RovingFocus, RovingOutcome};
use crate::{Acts, format_shortcut, nonblank};

pub(crate) type AnyState = dyn Any + 'static;
pub(crate) type SelectCb = Rc<dyn Fn(&mut AnyState, usize, &str, &mut Tx)>;
pub(crate) type BindKey =
    Box<dyn FnOnce(El, Rc<dyn Fn(&mut AnyState, &KeyEvent, &mut Tx) -> bool>) -> El>;
pub(crate) type BindPress = Rc<dyn Fn(El, Rc<dyn Fn(&mut AnyState, &mut Tx)>) -> El>;
type RenderRadio = Box<dyn Fn(RadioItemState<'_>) -> El>;

#[derive(Default)]
pub(crate) enum RadioSelection {
    /// Reads selection from each item's own `checked` / `selected` flag.
    #[default]
    FromItems,
    /// Selects the item at this zero-based index when in bounds.
    Index(usize),
    /// Preserves the caller's exact optional index (`None` leaves every item unselected).
    Exact(Option<usize>),
    /// Selects the first item whose `id` matches, if any.
    Id(Option<String>),
}

impl RadioSelection {
    pub(crate) fn resolve_by<'a>(
        &self,
        count: usize,
        id_at: impl Fn(usize) -> &'a str,
        checked_at: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        match self {
            Self::FromItems => (0..count).find(|&i| checked_at(i)),
            Self::Index(idx) => (*idx < count).then_some(*idx),
            Self::Exact(opt) => opt.filter(|&i| i < count),
            Self::Id(opt) => opt.as_deref().and_then(|id| (0..count).find(|&i| id_at(i) == id)),
        }
    }

    pub(crate) fn is_selected(&self, index: usize, item_flag: bool, resolved: Option<usize>) -> bool {
        match self {
            Self::FromItems => item_flag,
            Self::Index(_) | Self::Exact(_) | Self::Id(_) => resolved == Some(index),
        }
    }
}

pub(crate) struct NavMeta {
    pub(crate) id: String,
    pub(crate) key: String,
    pub(crate) label: String,
    pub(crate) disabled: bool,
}

pub(crate) struct RovingGroupConfig {
    pub(crate) axis: RovingAxis,
    pub(crate) wrap: bool,
    pub(crate) return_activates: bool,
    pub(crate) select_on_move: bool,
    pub(crate) fallback_active: Option<usize>,
}

pub(crate) fn make_roving_handler(
    meta: Rc<[NavMeta]>,
    cfg: RovingGroupConfig,
    on_select: Option<SelectCb>,
) -> Rc<dyn Fn(&mut AnyState, &KeyEvent, &mut Tx) -> bool> {
    Rc::new(move |s: &mut AnyState, ev: &KeyEvent, tx: &mut Tx| -> bool {
        if ev.key == Key::Enter && !cfg.return_activates {
            return false;
        }
        if matches!(ev.key, Key::PageUp | Key::PageDown) {
            return false;
        }
        let focused_idx = tx
            .focused()
            .and_then(|k| meta.iter().position(|m| m.key == k))
            .or(cfg.fallback_active);
        let mut roving = RovingFocus::new()
            .axis(cfg.axis)
            .wrap(cfg.wrap)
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
                if cfg.select_on_move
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
                // Prevent Rune's generic `focus_group()` handler from mapping cross-axis arrows
                // when the caller constrained this group to a single axis.
                ev.mods == Mods::default()
                    && match cfg.axis {
                        RovingAxis::Horizontal => matches!(ev.key, Key::Up | Key::Down),
                        RovingAxis::Vertical => matches!(ev.key, Key::Left | Key::Right),
                        RovingAxis::Both => false,
                    }
            }
        }
    })
}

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
}

struct RadioWire {
    checked: bool,
    disabled: bool,
    return_activates: bool,
    position: Option<(usize, usize)>,
    assign_key: Option<String>,
}

/// Headless radio option (`role="radio"`, `aria-checked`) usable either standalone via
/// [`RadioItem::build`] or inside a [`RadioGroup`].
pub struct RadioItem {
    id: String,
    label: String,
    description: Option<String>,
    controls: Option<String>,
    shortcut: Option<String>,
    checked: bool,
    disabled: bool,
    return_activates: bool,
    visual: Option<El>,
    acts: Acts,
}

impl RadioItem {
    /// Creates a radio item with stable `id` and accessible `label`.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            description: None,
            controls: None,
            shortcut: None,
            checked: false,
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

    /// Sets `aria-controls` to the key of the element controlled by this radio option.
    pub fn controls(mut self, key: impl Into<String>) -> Self {
        self.controls = Some(key.into());
        self
    }

    /// Shortcut hint exposed to assistive technology (accepts display text or accelerator syntax).
    pub fn shortcut(mut self, shortcut: impl Into<String>) -> Self {
        self.shortcut = nonblank(shortcut);
        self
    }

    /// Marks this radio item checked (`aria-checked="true"`). Used by standalone
    /// [`RadioItem::build`] and by [`RadioGroup`] when no group-level selection setter is called.
    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    /// Disables the radio item: removes it from focus/roving order and drops press handlers.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Whether `Enter` selects this radio item while focused in addition to `Space`
    /// (default `true`).
    pub fn press_on_return(mut self, enabled: bool) -> Self {
        self.return_activates = enabled;
        self
    }

    /// Custom visual [`El`] for this radio item (used standalone or when
    /// [`RadioGroup::render_item`] is unset). An explicit [`El::key`] already set on `visual` is
    /// preserved.
    pub fn visual(mut self, visual: El) -> Self {
        self.visual = Some(visual);
        self
    }

    /// Per-item selection handler invoked on click, `Space`, and `Enter` when enabled.
    pub fn on_select<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.acts.press(f);
        self
    }

    /// [`Self::on_select`] receiving [`Tx`].
    pub fn on_select_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.acts.press_tx(f);
        self
    }

    /// State-independent selection handler receiving [`Tx`].
    pub fn on_select_tx_any(mut self, f: impl Fn(&mut Tx) + 'static) -> Self {
        self.acts.press_tx_any(f);
        self
    }

    /// Replaces any queued selection handlers with those collected in `acts`.
    pub fn with_acts(mut self, acts: Acts) -> Self {
        self.acts = acts;
        self
    }

    /// Returns this item's stable identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns this item's accessible label.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Returns whether this item is marked checked.
    pub fn is_checked(&self) -> bool {
        self.checked
    }

    /// Returns whether this item is marked disabled.
    pub fn is_disabled(&self) -> bool {
        self.disabled
    }

    fn apply_to(self, visual: El, wire: RadioWire) -> El {
        let enabled = !wire.disabled;
        let mut e = match wire.assign_key {
            Some(key) => visual.key(key),
            None => visual,
        };
        e = e
            .role("radio")
            .checked(wire.checked)
            .focus_selected(wire.checked)
            .focusable(enabled)
            .disabled(wire.disabled);
        if let Some((pos, size)) = wire.position {
            e = e.position_in_set(pos, size);
        }
        if !self.label.trim().is_empty() {
            e = e.label(self.label);
        }
        if let Some(desc) = self.description {
            e = e.description(desc);
        }
        if let Some(sc) = self.shortcut.as_deref().map(format_shortcut).filter(|s| !s.is_empty()) {
            e = e.shortcut_hint(sc);
        }
        if let Some(ctrl) = self.controls.and_then(nonblank) {
            e = e.controls(ctrl);
        }
        if enabled && wire.return_activates {
            e = e.press_on_return();
        }
        self.acts.apply(e, enabled)
    }

    /// Builds a standalone `role="radio"` [`El`] around [`Self::visual`] (or an empty `el()`).
    pub fn build(mut self) -> El {
        let visual = self.visual.take().unwrap_or_else(el);
        let wire = RadioWire {
            checked: self.checked,
            disabled: self.disabled,
            return_activates: self.return_activates,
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
    key: String,
    label: Option<String>,
    description: Option<String>,
    orientation: Option<Orientation>,
    axis: RovingAxis,
    selection: RadioSelection,
    wrap: bool,
    disabled: bool,
    return_activates: bool,
    items: Vec<RadioItem>,
    container: Option<El>,
    items_container: Option<El>,
    render_item: Option<RenderRadio>,
    on_select: Option<SelectCb>,
    bind_key: Option<BindKey>,
    bind_press: Option<BindPress>,
}

impl RadioGroup {
    /// Creates a headless radio group keyed `key` with bidirectional wrapping roving focus
    /// ([`RovingAxis::Both`]).
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            label: None,
            description: None,
            orientation: None,
            axis: RovingAxis::Both,
            selection: RadioSelection::FromItems,
            wrap: true,
            disabled: false,
            return_activates: true,
            items: Vec::new(),
            container: None,
            items_container: None,
            render_item: None,
            on_select: None,
            bind_key: None,
            bind_press: None,
        }
    }

    /// Accessible name (`aria-label`) for the `radiogroup`.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Accessible description (`aria-description`) for the `radiogroup`.
    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.description = Some(desc.into());
        self
    }

    /// Explicit `aria-orientation` for the `radiogroup` (omitted unless set). Also chooses the
    /// default container layout (`row()` for horizontal, `col()` for vertical) when
    /// [`Self::container`] is unset.
    pub fn orientation(mut self, orientation: Orientation) -> Self {
        self.orientation = Some(orientation);
        self
    }

    /// Arrow-key navigation axis when [`Self::on_select`] is attached (default
    /// [`RovingAxis::Both`] per the WAI-ARIA Radio Group pattern).
    pub fn axis(mut self, axis: RovingAxis) -> Self {
        self.axis = axis;
        self
    }

    /// Selects the radio item at zero-based `index` when in bounds.
    pub fn selected(mut self, index: usize) -> Self {
        self.selection = RadioSelection::Index(index);
        self
    }

    /// Optional zero-based index of the checked radio item (`None` leaves all items unchecked).
    pub fn selected_opt(mut self, index: Option<usize>) -> Self {
        self.selection = RadioSelection::Exact(index);
        self
    }

    /// Selects the first radio item whose `id` matches `id` (`None` leaves all items unchecked).
    pub fn selected_id(mut self, id: Option<&str>) -> Self {
        self.selection = RadioSelection::Id(id.map(str::to_owned));
        self
    }

    pub(crate) fn with_selection(mut self, selection: RadioSelection) -> Self {
        self.selection = selection;
        self
    }

    /// Whether arrow navigation wraps around the ends (default `true`).
    pub fn wrap(mut self, wrap: bool) -> Self {
        self.wrap = wrap;
        self
    }

    /// Disables the entire radio group and every item inside it, suppressing focus and selection.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Whether `Enter` selects the focused radio item in addition to `Space` (default `true`).
    pub fn press_on_return(mut self, enabled: bool) -> Self {
        self.return_activates = enabled;
        self
    }

    /// Appends one [`RadioItem`].
    pub fn item(mut self, item: RadioItem) -> Self {
        self.items.push(item);
        self
    }

    /// Appends multiple [`RadioItem`]s.
    pub fn items(mut self, items: impl IntoIterator<Item = RadioItem>) -> Self {
        self.items.extend(items);
        self
    }

    /// Supplies a custom outer `radiogroup` container [`El`]. An explicit [`El::key`] already set
    /// on `container` is preserved; otherwise `key` is assigned when non-empty.
    pub fn container(mut self, container: El) -> Self {
        self.container = Some(container);
        self
    }

    /// Optional inner container [`El`] that wraps the radio items inside the outer `radiogroup`
    /// container (for example when header label and description elements precede an `items` stack).
    pub fn items_container(mut self, container: El) -> Self {
        self.items_container = Some(container);
        self
    }

    /// Render-prop slot invoked for every radio item with its [`RadioItemState`].
    pub fn render_item(mut self, render: impl Fn(RadioItemState<'_>) -> El + 'static) -> Self {
        self.render_item = Some(Box::new(render));
        self
    }

    /// Called when the user selects an enabled radio item (by click, arrow, `Home`, `End`,
    /// `Space`, or `Enter`).
    pub fn on_select<S: 'static>(self, f: impl Fn(&mut S, usize, &str) + 'static) -> Self {
        self.on_select_tx(move |s: &mut S, i, id, _: &mut Tx| f(s, i, id))
    }

    /// [`Self::on_select`] receiving [`Tx`]. Chains after any per-item [`RadioItem::on_select`]
    /// handlers on pointer/keyboard press.
    pub fn on_select_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, usize, &str, &mut Tx) + 'static,
    ) -> Self {
        self.bind_key = Some(Box::new(|e: El, h| {
            e.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| h(s as &mut AnyState, ev, tx))
        }));
        self.bind_press = Some(Rc::new(|e: El, h| {
            e.chain_on_press_tx(move |s: &mut S, tx: &mut Tx| h(s as &mut AnyState, tx))
        }));
        self.on_select = Some(Rc::new(move |s: &mut AnyState, i: usize, id: &str, tx: &mut Tx| {
            if let Some(s) = s.downcast_mut::<S>() {
                f(s, i, id, tx);
            }
        }));
        self
    }

    /// Builds the decorated `radiogroup` [`El`] containing all radio items.
    pub fn build(self) -> El {
        let count = self.items.len();
        let resolved_sel =
            self.selection.resolve_by(count, |i| self.items[i].id.as_str(), |i| self.items[i].checked);

        let mut root = self.container.unwrap_or_else(|| match self.orientation {
            Some(Orientation::Horizontal) => row(),
            Some(Orientation::Vertical) | None => col(),
        });
        if root.key_ref().is_none() && !self.key.is_empty() {
            root = root.key(self.key.clone());
        }
        root = root.role("radiogroup").focus_group().disabled(self.disabled);
        if let Some(orientation) = self.orientation {
            root = root.orientation(orientation);
        }
        if let Some(label) = self.label {
            root = root.label(label);
        }
        if let Some(desc) = self.description {
            root = root.description(desc);
        }

        let has_key_handler = !self.disabled && self.bind_key.is_some();
        let mut resolved = Vec::with_capacity(count);
        for (i, mut item) in self.items.into_iter().enumerate() {
            let is_disabled = self.disabled || item.disabled;
            let is_checked = self.selection.is_selected(i, item.checked, resolved_sel);
            let visual = if let Some(render) = &self.render_item {
                render(RadioItemState {
                    index: i,
                    id: &item.id,
                    label: &item.label,
                    description: item.description.as_deref(),
                    checked: is_checked,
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
            resolved.push((item, visual, item_key, assign_key, is_checked, is_disabled));
        }

        if !self.disabled
            && let Some(bind_key) = self.bind_key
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
                    axis: self.axis,
                    wrap: self.wrap,
                    return_activates: self.return_activates,
                    select_on_move: true,
                    fallback_active: resolved_sel,
                },
                self.on_select.clone(),
            );
            root = bind_key(root, handler);
        }

        let mut built_items = Vec::with_capacity(count);
        for (i, (item, visual, item_key, assign_key, is_checked, is_disabled)) in
            resolved.into_iter().enumerate()
        {
            let id = item.id.clone();
            let item_return = self.return_activates && item.return_activates;
            let mut node = item.apply_to(
                visual,
                RadioWire {
                    checked: is_checked,
                    disabled: is_disabled,
                    return_activates: item_return,
                    position: Some((i + 1, count)),
                    assign_key: assign_key.then_some(item_key),
                },
            );
            if !is_disabled
                && let (Some(bind_press), Some(on_select)) = (&self.bind_press, &self.on_select)
            {
                let cb = on_select.clone();
                node = bind_press(
                    node,
                    Rc::new(move |s: &mut AnyState, tx: &mut Tx| cb(s, i, &id, tx)),
                );
            }
            built_items.push(node);
        }

        match self.items_container {
            Some(inner) => root.child(inner.children(built_items)),
            None => root.children(built_items),
        }
    }
}

#[cfg(test)]
#[path = "radio_tests.rs"]
mod tests;