//! Type-erased headless [`TabStrip`] builder with pointer drag-reorder, `Alt+Arrow` keyboard
//! reorder within pin/group partitions, and opt-in `close_tab_stop` focus wiring.
//!
//! Static [`crate::Tabs`] stays minimal; interactive strips that need close buttons, pinned tabs,
//! group barriers, or drag-to-reorder use [`TabStrip`].

use std::ops::Range;
use std::rc::Rc;

use rune::{
    DragHandler, El, Key, KeyHandler, Orientation, StateAccess, Tx, TxHandler, col, el, row,
};

use crate::{ItemHandler, Lens, RovingAxis, RovingFocus, RovingOutcome, TabActivation, pin_lens};

use super::drag::{TabDragCommit, TabDragState, tab_partition_for_groups};
use super::{aria_tab, aria_tab_list, select_tab_index};

/// Type-erased reorder callback invoked with `(state, from_index, to_index, tx)`.
pub type TabReorderHandler = Rc<dyn Fn(StateAccess<'_>, usize, usize, &mut Tx)>;

type TabStripRenderFn = Rc<dyn Fn(TabStripItemState<'_>) -> El>;

/// Decorates a tab's close button with `role="button"`, accessible `"Close {tab_label}"`, and
/// explicit keyboard Tab-stop behaviour controlled by `tab_stop`.
pub fn aria_tab_close(button: El, tab_label: &str, tab_stop: bool) -> El {
    button
        .role("button")
        .label(format!("Close {tab_label}"))
        .focusable(tab_stop)
}

/// Snapshot passed to [`TabStrip::render_tab`] and [`TabStrip::render_close`] for each tab.
#[derive(Clone, Copy, Debug)]
pub struct TabStripItemState<'a> {
    /// 0-based position in the strip.
    pub index: usize,
    /// Stable tab identifier.
    pub id: &'a str,
    /// Accessible label.
    pub label: &'a str,
    /// Whether this tab is currently active/selected.
    pub selected: bool,
    /// Whether this tab is disabled.
    pub disabled: bool,
    /// Whether this tab is in the leading pinned partition.
    pub pinned: bool,
    /// Whether this tab exposes a close button.
    pub closable: bool,
    /// Whether this tab is actively being dragged.
    pub dragging: bool,
    /// Whether this tab's slot is the current drag drop target.
    pub drop_target: bool,
    /// Whether the close button is a keyboard Tab stop (`close_tab_stop`).
    pub close_tab_stop: bool,
}

/// One tab definition inside a headless [`TabStrip`].
pub struct TabStripItem {
    id: String,
    label: String,
    disabled: bool,
    pinned: bool,
    closable: bool,
    pitch: Option<f32>,
    controls: Option<String>,
    trigger: Option<El>,
    close_button: Option<El>,
}

impl TabStripItem {
    /// Creates an enabled, unpinned, non-closable tab item.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            disabled: false,
            pinned: false,
            closable: false,
            pitch: None,
            controls: None,
            trigger: None,
            close_button: None,
        }
    }

    /// Marks the tab disabled.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Marks the tab pinned (constrained to the leading pinned partition during reorder).
    pub fn pinned(mut self, pinned: bool) -> Self {
        self.pinned = pinned;
        self
    }

    /// Marks the tab closable (enables `render_close` / `close_button` wiring).
    pub fn closable(mut self, closable: bool) -> Self {
        self.closable = closable;
        self
    }

    /// Explicit span along the strip axis in points used by drag-reorder slot math.
    pub fn pitch(mut self, pitch: f32) -> Self {
        self.pitch = Some(pitch.max(1.0));
        self
    }

    /// Sets `aria-controls` pointing to the associated tabpanel element key.
    pub fn controls(mut self, key: impl Into<String>) -> Self {
        self.controls = Some(key.into());
        self
    }

    /// Supplies a bespoke trigger element for this tab.
    pub fn trigger(mut self, trigger: El) -> Self {
        self.trigger = Some(trigger);
        self
    }

    /// Supplies a bespoke close-button element for this tab (implies `closable(true)`).
    pub fn close_button(mut self, button: El) -> Self {
        self.closable = true;
        self.close_button = Some(button);
        self
    }
}

struct NavEntry {
    id: String,
    key: String,
    label: String,
    disabled: bool,
    pinned: bool,
}

/// Zero-chrome, type-erased headless tab strip with roving focus, pointer drag-to-reorder,
/// optional `Alt+Arrow` keyboard reorder within pin/group partitions, and opt-in `close_tab_stop`.
pub struct TabStrip {
    key: String,
    label: String,
    orientation: Orientation,
    activation: TabActivation,
    selected: Option<usize>,
    wrap: bool,
    close_tab_stop: bool,
    keyboard_reorder: bool,
    default_pitch: f32,
    cancel_cross: Option<f32>,
    group_ranges: Vec<Range<usize>>,
    items: Vec<TabStripItem>,
    tablist: Option<El>,
    render_tab: Option<TabStripRenderFn>,
    render_close: Option<TabStripRenderFn>,
    drag_state: Option<Lens<TabDragState>>,
    drag_snapshot: Option<(Option<usize>, Option<usize>)>,
    on_select: Option<ItemHandler>,
    on_close: Option<ItemHandler>,
    on_reorder: Option<TabReorderHandler>,
}

impl TabStrip {
    /// Creates a horizontal headless tab strip keyed `key`.
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            label: "Tabs".into(),
            orientation: Orientation::Horizontal,
            activation: TabActivation::Automatic,
            selected: None,
            wrap: true,
            close_tab_stop: false,
            keyboard_reorder: true,
            default_pitch: 120.0,
            cancel_cross: None,
            group_ranges: Vec::new(),
            items: Vec::new(),
            tablist: None,
            render_tab: None,
            render_close: None,
            drag_state: None,
            drag_snapshot: None,
            on_select: None,
            on_close: None,
            on_reorder: None,
        }
    }

    /// Sets the accessible label on the `tablist` container.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    /// Sets horizontal or vertical strip orientation.
    pub fn orientation(mut self, orientation: Orientation) -> Self {
        self.orientation = orientation;
        self
    }

    /// Sets automatic (arrow selects) vs manual (`Space`/`Enter` selects) activation.
    pub fn activation(mut self, activation: TabActivation) -> Self {
        self.activation = activation;
        self
    }

    /// Selects tab `index`.
    pub fn selected(mut self, index: usize) -> Self {
        self.selected = Some(index);
        self
    }

    /// Selects `index` when `Some`.
    pub fn selected_opt(mut self, index: Option<usize>) -> Self {
        self.selected = index;
        self
    }

    /// Controls whether arrow navigation wraps across the ends of the strip (`true` by default).
    pub fn wrap(mut self, wrap: bool) -> Self {
        self.wrap = wrap;
        self
    }

    /// Controls whether tab close buttons participate in the keyboard `Tab` order (`false` by
    /// default so `Tab` moves directly from the active tab to its panel).
    pub fn close_tab_stop(mut self, tab_stop: bool) -> Self {
        self.close_tab_stop = tab_stop;
        self
    }

    /// Enables or disables `Alt+Arrow` keyboard reorder within pin/group bounds (`true` by default
    /// when an `on_reorder` handler is attached).
    pub fn keyboard_reorder(mut self, enabled: bool) -> Self {
        self.keyboard_reorder = enabled;
        self
    }

    /// Default tab span in points along the strip axis for items without an explicit [`TabStripItem::pitch`].
    pub fn default_pitch(mut self, pitch: f32) -> Self {
        self.default_pitch = if pitch.is_finite() { pitch.max(1.0) } else { 120.0 };
        self
    }

    /// Optional cross-axis tear-out / cancel threshold in points for pointer drags.
    pub fn cancel_outside_cross(mut self, max_cross: f32) -> Self {
        self.cancel_cross =
            Some(if max_cross.is_finite() { max_cross.max(0.0) } else { 0.0 });
        self
    }

    /// Sets non-pinned tab group ranges whose boundaries act as reorder barriers.
    pub fn group_ranges(mut self, ranges: impl IntoIterator<Item = Range<usize>>) -> Self {
        self.group_ranges = ranges.into_iter().collect();
        self
    }

    /// Appends one tab item.
    pub fn tab(mut self, item: TabStripItem) -> Self {
        self.items.push(item);
        self
    }

    /// Appends multiple tab items.
    pub fn tabs(mut self, items: impl IntoIterator<Item = TabStripItem>) -> Self {
        self.items.extend(items);
        self
    }

    /// Supplies a custom `tablist` container element.
    pub fn tablist(mut self, container: El) -> Self {
        self.tablist = Some(container);
        self
    }

    /// Supplies a per-tab visual renderer receiving [`TabStripItemState`].
    pub fn render_tab(mut self, render: impl Fn(TabStripItemState<'_>) -> El + 'static) -> Self {
        self.render_tab = Some(Rc::new(render));
        self
    }

    /// Supplies a per-tab close button renderer receiving [`TabStripItemState`].
    pub fn render_close(mut self, render: impl Fn(TabStripItemState<'_>) -> El + 'static) -> Self {
        self.render_close = Some(Rc::new(render));
        self
    }

    /// Binds an app-owned [`TabDragState`] using a typed projection `lens`.
    pub fn drag_state<S: 'static>(
        self,
        snapshot: &TabDragState,
        lens: impl Fn(&mut S) -> &mut TabDragState + 'static,
    ) -> Self {
        let erased: Lens<TabDragState> =
            Rc::new(pin_lens(move |s: StateAccess<'_>| lens(s.downcast::<S>())));
        self.drag_state_lens(snapshot, erased)
    }

    /// Type-erased counterpart to [`Self::drag_state`].
    pub fn drag_state_lens(mut self, snapshot: &TabDragState, lens: Lens<TabDragState>) -> Self {
        self.drag_snapshot = Some((snapshot.dragged_index(), snapshot.target_index()));
        self.drag_state = Some(lens);
        self
    }

    /// Registers a typed tab-selection callback.
    pub fn on_select<S: 'static>(self, f: impl Fn(&mut S, usize, &str) + 'static) -> Self {
        self.on_select_tx(move |s: &mut S, i, id, _| f(s, i, id))
    }

    /// Registers a typed tab-selection callback receiving [`Tx`].
    pub fn on_select_tx<S: 'static>(
        self,
        f: impl Fn(&mut S, usize, &str, &mut Tx) + 'static,
    ) -> Self {
        self.on_select_handler(Rc::new(move |s, i, id, tx| f(s.downcast::<S>(), i, id, tx)))
    }

    /// Registers a pre-erased [`ItemHandler`] selection callback.
    pub fn on_select_handler(mut self, handler: ItemHandler) -> Self {
        self.on_select = Some(handler);
        self
    }

    /// Registers a typed tab-close callback.
    pub fn on_close<S: 'static>(self, f: impl Fn(&mut S, usize, &str) + 'static) -> Self {
        self.on_close_tx(move |s: &mut S, i, id, _| f(s, i, id))
    }

    /// Registers a typed tab-close callback receiving [`Tx`].
    pub fn on_close_tx<S: 'static>(
        self,
        f: impl Fn(&mut S, usize, &str, &mut Tx) + 'static,
    ) -> Self {
        self.on_close_handler(Rc::new(move |s, i, id, tx| f(s.downcast::<S>(), i, id, tx)))
    }

    /// Registers a pre-erased [`ItemHandler`] close callback.
    pub fn on_close_handler(mut self, handler: ItemHandler) -> Self {
        self.on_close = Some(handler);
        self
    }

    /// Registers a typed reorder callback invoked with `(state, from_index, to_index)`.
    pub fn on_reorder<S: 'static>(self, f: impl Fn(&mut S, usize, usize) + 'static) -> Self {
        self.on_reorder_tx(move |s: &mut S, from, to, _| f(s, from, to))
    }

    /// Registers a typed reorder callback receiving [`Tx`].
    pub fn on_reorder_tx<S: 'static>(
        self,
        f: impl Fn(&mut S, usize, usize, &mut Tx) + 'static,
    ) -> Self {
        self.on_reorder_handler(Rc::new(move |s, from, to, tx| {
            f(s.downcast::<S>(), from, to, tx)
        }))
    }

    /// Registers a pre-erased [`TabReorderHandler`] reorder callback.
    pub fn on_reorder_handler(mut self, handler: TabReorderHandler) -> Self {
        self.on_reorder = Some(handler);
        self
    }

    /// Builds the accessible, zero-chrome `tablist` element.
    pub fn build(self) -> El {
        let count = self.items.len();
        let pinned_count = self.items.iter().take_while(|it| it.pinned).count();
        let selected = select_tab_index(count, self.selected, |i| self.items[i].disabled);
        let pitches: Rc<[f32]> = self
            .items
            .iter()
            .map(|it| it.pitch.unwrap_or(self.default_pitch))
            .collect();
        let group_ranges: Rc<[Range<usize>]> = self.group_ranges.into();
        let (dragged_idx, target_idx) = self.drag_snapshot.unwrap_or((None, None));

        let mut list = self.tablist.unwrap_or_else(|| match self.orientation {
            Orientation::Horizontal => row(),
            Orientation::Vertical => col(),
        });
        if list.key_ref().is_none() && !self.key.is_empty() {
            list = list.key(format!("{}-tablist", self.key));
        }
        list = aria_tab_list(list, self.label, Some(self.orientation));

        let mut nav_meta = Vec::with_capacity(count);
        let mut children = Vec::with_capacity(count);

        for (i, mut item) in self.items.into_iter().enumerate() {
            let is_selected = selected == Some(i);
            let snapshot = TabStripItemState {
                index: i,
                id: &item.id,
                label: &item.label,
                selected: is_selected,
                disabled: item.disabled,
                pinned: item.pinned,
                closable: item.closable,
                dragging: dragged_idx == Some(i),
                drop_target: target_idx == Some(i),
                close_tab_stop: self.close_tab_stop,
            };

            let mut tab_el = if let Some(render) = &self.render_tab {
                render(snapshot)
            } else {
                item.trigger.take().unwrap_or_else(el)
            };
            let tab_key = match tab_el.key_ref() {
                Some(k) => k.to_owned(),
                None => {
                    let k = format!("{}-tab-{i}", self.key);
                    tab_el = tab_el.key(k.clone());
                    k
                }
            };
            tab_el = tab_el.label(item.label.clone());
            if let Some(ctrl) = item.controls.take() {
                tab_el = tab_el.controls(ctrl);
            }

            if item.disabled {
                tab_el = tab_el.aria_disabled(true);
            } else {
                if let Some(on_select) = &self.on_select {
                    let cb = on_select.clone();
                    let id = item.id.clone();
                    let drag_lens = self.drag_state.clone();
                    tab_el = tab_el.on_press_handler(TxHandler::from_erased(move |mut s, tx| {
                        if let Some(lens) = &drag_lens
                            && lens(s.reborrow()).take_swallow_click()
                        {
                            return;
                        }
                        cb(s, i, &id, tx);
                    }));
                }

                if let (Some(drag_lens), Some(on_reorder)) = (&self.drag_state, &self.on_reorder) {
                    let lens = drag_lens.clone();
                    let cb = on_reorder.clone();
                    let pitches = pitches.clone();
                    let bounds = tab_partition_for_groups(
                        i,
                        count,
                        pinned_count,
                        item.pinned,
                        &group_ranges,
                    );
                    let orientation = self.orientation;
                    let cancel_cross = self.cancel_cross;
                    let pinned = item.pinned;
                    tab_el = tab_el.on_drag_handler(DragHandler::from_erased(
                        move |mut s, drag, tx| {
                            let commit = lens(s.reborrow()).step_drag(
                                drag,
                                i,
                                pinned,
                                &pitches,
                                bounds.clone(),
                                orientation,
                                cancel_cross,
                            );
                            if let TabDragCommit::Reorder { from, to } = commit {
                                cb(s, from, to, tx);
                            }
                        },
                    ));
                }
            }

            // Close button attached inside the tab container with explicit `close_tab_stop`.
            if item.closable {
                let close_el = item
                    .close_button
                    .take()
                    .or_else(|| self.render_close.as_ref().map(|r| r(snapshot)));
                if let Some(mut btn) = close_el {
                    if btn.key_ref().is_none() {
                        btn = btn.key(format!("{}-close-{i}", self.key));
                    }
                    if let Some(on_close) = &self.on_close
                        && !item.disabled
                    {
                        let cb = on_close.clone();
                        let id = item.id.clone();
                        btn = btn.on_press_handler(TxHandler::from_erased(move |s, tx| {
                            cb(s, i, &id, tx);
                        }));
                    }
                    btn = aria_tab_close(btn, &item.label, self.close_tab_stop && !item.disabled);
                    tab_el = tab_el.child(btn);
                }
            }

            let tab_focusable = !item.disabled && is_selected;
            tab_el = aria_tab(tab_el, i, count, is_selected, tab_focusable);

            nav_meta.push(NavEntry {
                id: item.id,
                key: tab_key,
                label: item.label,
                disabled: item.disabled,
                pinned: item.pinned,
            });
            children.push(tab_el);
        }

        if self.on_select.is_some() || (self.keyboard_reorder && self.on_reorder.is_some()) {
            let meta: Rc<[NavEntry]> = nav_meta.into();
            let orientation = self.orientation;
            let axis = match orientation {
                Orientation::Horizontal => RovingAxis::Horizontal,
                Orientation::Vertical => RovingAxis::Vertical,
            };
            let wrap = self.wrap;
            let activation = self.activation;
            let on_select = self.on_select.clone();
            let on_reorder = self.on_reorder.clone();
            let keyboard_reorder = self.keyboard_reorder;
            let ranges = group_ranges;

            list = list.on_key_handler(KeyHandler::from_erased(move |s, ev, tx| -> bool {
                let focused_idx = tx
                    .focused()
                    .and_then(|k| meta.iter().position(|m| m.key == k))
                    .or(selected);

                // Alt+Arrow keyboard reorder within pin/group partition bounds.
                if keyboard_reorder
                    && let Some(cb) = &on_reorder
                    && ev.mods.alt
                    && !ev.mods.shift
                    && !ev.mods.cmd
                    && !ev.mods.ctrl
                    && !ev.mods.logo
                    && let Some(idx) = focused_idx
                    && !meta[idx].disabled
                {
                    let delta: Option<isize> = match (orientation, &ev.key) {
                        (Orientation::Horizontal, Key::Left)
                        | (Orientation::Vertical, Key::Up) => Some(-1),
                        (Orientation::Horizontal, Key::Right)
                        | (Orientation::Vertical, Key::Down) => Some(1),
                        _ => None,
                    };
                    if let Some(d) = delta {
                        let bounds = tab_partition_for_groups(
                            idx,
                            meta.len(),
                            pinned_count,
                            meta[idx].pinned,
                            &ranges,
                        );
                        if bounds.end > bounds.start {
                            let dst = (idx as isize + d)
                                .clamp(bounds.start as isize, (bounds.end - 1) as isize)
                                as usize;
                            if dst != idx {
                                cb(s, idx, dst, tx);
                                tx.focus(meta[dst].key.clone(), true);
                            }
                            return true;
                        }
                    }
                }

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
                    RovingOutcome::Ignored | RovingOutcome::Escape => false,
                }
            }));
        }

        list.children(children)
    }
}