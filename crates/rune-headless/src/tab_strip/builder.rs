//! Type-erased headless [`TabStrip`] builder with pointer drag-reorder, `Alt+Arrow` keyboard
//! reorder within pin/group partitions, and opt-in `close_tab_stop` focus wiring.
//!
//! Static [`crate::Tabs`] stays minimal; interactive strips that need close buttons, pinned tabs,
//! group barriers, or drag-to-reorder use [`TabStrip`].

use std::ops::Range;
use std::rc::Rc;

use rune::{Direction, DragHandler, El, Key, KeyHandler, Orientation, StateAccess, Tx, TxHandler, el, row};

use crate::popover::{apply_opt, builder_setters, handler_pair_setters};
use crate::tabs::{
    NavMeta, TabRovingConfig, ensure_tab_key, focused_nav_index, orientation_to_axis,
    prepare_tablist, step_tab_roving,
};
use crate::{ItemHandler, Lens, TabActivation, pin_lens};

use super::drag::{TabDragCommit, TabDragState, tab_partition_for_groups};
use super::{aria_tab, select_tab_index};

/// Type-erased reorder callback invoked with `(state, from_index, to_index, tx)`.
pub type TabReorderHandler = Rc<dyn Fn(StateAccess<'_>, usize, usize, &mut Tx)>;

type TabStripRenderFn = Rc<dyn Fn(TabStripItemState<'_>) -> El>;
type TabStripWrapperFn = Rc<dyn Fn(TabStripItemState<'_>, El, Option<El>) -> El>;

/// Decorates a tab's close button with `role="button"`, accessible `"Close {tab_label}"`
/// (preserving any explicit non-blank [`El::label`] already set on `button`), and explicit
/// keyboard Tab-stop behaviour controlled by `tab_stop`.
pub fn aria_tab_close(button: El, tab_label: &str, tab_stop: bool) -> El {
    let button = if button.label_ref().is_some_and(|l| !l.trim().is_empty()) {
        button
    } else {
        button.label(["Close ", tab_label].concat())
    };
    button.role("button").focusable(tab_stop)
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
    pub(super) pitch: Option<f32>,
    controls: Option<String>,
    close_label: Option<String>,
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
            close_label: None,
            trigger: None,
            close_button: None,
        }
    }

    /// Overrides the accessible label on this tab's close button when the button element does not
    /// already carry an explicit non-blank label. Blank values fall back to `"Close {label}"`.
    pub fn close_label(mut self, label: impl Into<String>) -> Self {
        self.close_label = crate::nonblank(label);
        self
    }

    builder_setters!((set(bool): disabled, pinned, closable) (some_into(String): controls) (some(El): trigger));

    /// Explicit span along the strip axis in points used by drag-reorder slot math.
    ///
    /// Non-finite values are cleared (falling back to [`TabStrip::default_pitch`]); finite values
    /// below `1.0` clamp to `1.0`.
    pub fn pitch(mut self, pitch: f32) -> Self {
        self.pitch = pitch.is_finite().then(|| pitch.max(1.0));
        self
    }

    /// Supplies a bespoke close-button element for this tab (implies `closable(true)`).
    pub fn close_button(mut self, button: El) -> Self {
        self.closable = true;
        self.close_button = Some(button);
        self
    }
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
    sibling_close: bool,
    drag_threshold: Option<f32>,
    default_pitch: f32,
    cancel_cross: Option<f32>,
    group_ranges: Vec<Range<usize>>,
    items: Vec<TabStripItem>,
    tablist: Option<El>,
    render_tab: Option<TabStripRenderFn>,
    render_close: Option<TabStripRenderFn>,
    render_tab_wrapper: Option<TabStripWrapperFn>,
    drag_state: Option<Lens<TabDragState>>,
    drag_snapshot: Option<(Option<usize>, Option<usize>)>,
    on_select: Option<ItemHandler>,
    on_close: Option<ItemHandler>,
    on_reorder: Option<TabReorderHandler>,
}

impl TabStrip {
    /// Creates a horizontal headless tab strip keyed `key`.
    #[inline]
    pub fn new(key: impl Into<String>) -> Self {
        Self::new_inner(key.into())
    }

    fn new_inner(key: String) -> Self {
        Self {
            key,
            label: "Tabs".into(),
            orientation: Orientation::Horizontal,
            activation: TabActivation::Automatic,
            selected: None,
            wrap: true,
            close_tab_stop: false,
            keyboard_reorder: true,
            sibling_close: false,
            drag_threshold: None,
            default_pitch: 120.0,
            cancel_cross: None,
            group_ranges: Vec::new(),
            items: Vec::new(),
            tablist: None,
            render_tab: None,
            render_close: None,
            render_tab_wrapper: None,
            drag_state: None,
            drag_snapshot: None,
            on_select: None,
            on_close: None,
            on_reorder: None,
        }
    }

    builder_setters!(
        (into(String): label)
        (set: orientation => orientation: Orientation, activation => activation: TabActivation, selected_opt => selected: Option<usize>)
        (set(bool): wrap, close_tab_stop, keyboard_reorder, sibling_close)
        (some(El): tablist)
        (push: tab, tabs => items: TabStripItem)
        (some:
            on_select_handler => on_select: ItemHandler,
            on_close_handler => on_close: ItemHandler,
            on_reorder_handler => on_reorder: TabReorderHandler
        )
        (rc:
            render_tab: impl Fn(TabStripItemState<'_>) -> El + 'static,
            render_close: impl Fn(TabStripItemState<'_>) -> El + 'static
        )
    );

    /// Selects tab `index`.
    pub fn selected(mut self, index: usize) -> Self {
        self.selected = Some(index);
        self
    }

    /// Wraps each tab and its optional close button as siblings, receiving
    /// `(state, tab_el, close_btn)`. Whenever set, the close button is always passed as the
    /// separate third argument and never nested inside `role="tab"` (even without calling
    /// [`Self::sibling_close`]).
    pub fn render_tab_wrapper(
        mut self,
        render: impl Fn(TabStripItemState<'_>, El, Option<El>) -> El + 'static,
    ) -> Self {
        self.render_tab_wrapper = Some(Rc::new(render));
        self
    }

    /// Pointer travel in points required before a tab drag starts (default
    /// [`super::TAB_DRAG_SLOP`]). Negative and non-finite values clamp to `0.0`.
    pub fn drag_threshold(mut self, points: f32) -> Self {
        self.drag_threshold = Some(if points.is_finite() && points > 0.0 { points } else { 0.0 });
        self
    }

    /// Default tab span in points along the strip axis for items without an explicit [`TabStripItem::pitch`].
    pub fn default_pitch(mut self, pitch: f32) -> Self {
        self.default_pitch = if pitch.is_finite() {
            pitch.max(1.0)
        } else {
            120.0
        };
        self
    }

    /// Optional cross-axis tear-out / cancel threshold in points for pointer drags.
    pub fn cancel_outside_cross(mut self, max_cross: f32) -> Self {
        self.cancel_cross = Some(if max_cross.is_finite() {
            max_cross.max(0.0)
        } else {
            0.0
        });
        self
    }

    /// Sets non-pinned tab group ranges whose boundaries act as reorder barriers.
    pub fn group_ranges(mut self, ranges: impl IntoIterator<Item = Range<usize>>) -> Self {
        self.group_ranges = ranges.into_iter().collect();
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

    handler_pair_setters!(downcast:
        on_select, on_select_tx => on_select_handler(i: usize, id: &str);
        on_close, on_close_tx => on_close_handler(i: usize, id: &str);
        on_reorder, on_reorder_tx => on_reorder_handler(from: usize, to: usize);
    );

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

        let mut list = prepare_tablist(self.tablist, &self.key, self.orientation, self.activation, Some(self.label));
        let track_reorder = self.keyboard_reorder && self.on_reorder.is_some();
        let mut nav_meta = Vec::with_capacity(count);
        let mut explicit_keys = Vec::with_capacity(if track_reorder { count } else { 0 });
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

            let raw_tab = self
                .render_tab
                .as_ref()
                .map_or_else(|| item.trigger.take().unwrap_or_else(el), |r| r(snapshot));
            if track_reorder {
                explicit_keys.push(raw_tab.key_ref().is_some());
            }
            let (mut tab_el, tab_key) = ensure_tab_key(raw_tab, &self.key, i);
            tab_el = tab_el.label(item.label.clone());
            apply_opt!(tab_el; item.controls.take() => controls);

            if item.disabled {
                tab_el = tab_el.aria_disabled(true);
            } else {
                if let Some(on_select) = &self.on_select {
                    let cb = on_select.clone();
                    let id = item.id.clone();
                    let drag_lens = self.drag_state.clone();
                    tab_el = tab_el.chain_on_press(TxHandler::from_erased(move |mut s, tx| {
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
                    let drag_threshold = self.drag_threshold;
                    if let Some(slop) = drag_threshold {
                        tab_el = tab_el.click_slop(slop).drag_threshold(slop);
                    }
                    tab_el = tab_el
                        .chain_on_drag_handler(DragHandler::from_erased(move |mut s, drag, tx| {
                            let commit = {
                                let state = lens(s.reborrow());
                                if let Some(slop) = drag_threshold {
                                    state.set_drag_threshold(slop);
                                }
                                state.step_drag(
                                    drag,
                                    i,
                                    pinned,
                                    &pitches,
                                    bounds.clone(),
                                    orientation,
                                    cancel_cross,
                                )
                            };
                            if let TabDragCommit::Reorder { from, to } = commit {
                                cb(s, from, to, tx);
                            }
                        }));
                }
            }

            let mut close_btn: Option<El> = None;
            if item.closable {
                let close_el = item
                    .close_button
                    .take()
                    .or_else(|| self.render_close.as_ref().map(|r| r(snapshot)));
                if let Some(mut btn) = close_el {
                    if btn.key_ref().is_none() {
                        btn = btn.key(format!("{}-close-{i}", self.key));
                    }
                    if btn.label_ref().is_none_or(|l| l.trim().is_empty())
                        && let Some(cl) = item.close_label.take()
                    {
                        btn = btn.label(cl);
                    }
                    if let Some(on_close) = &self.on_close
                        && !item.disabled
                    {
                        let cb = on_close.clone();
                        let id = item.id.clone();
                        btn = btn.chain_on_press(TxHandler::from_erased(move |s, tx| {
                            cb(s, i, &id, tx);
                        }));
                    }
                    btn = aria_tab_close(btn, &item.label, self.close_tab_stop && !item.disabled);
                    if item.disabled {
                        btn = btn.disabled(true);
                    }
                    close_btn = Some(btn);
                }
            }

            let tab_focusable = !item.disabled;
            let entry = if let Some(render_wrap) = &self.render_tab_wrapper {
                tab_el = aria_tab(tab_el, i, count, is_selected, tab_focusable);
                let mut wrap = render_wrap(snapshot, tab_el, close_btn);
                if wrap.key_ref().is_none() {
                    wrap = wrap.key(format!("{}-wrap-{i}", self.key));
                }
                wrap
            } else if self.sibling_close {
                tab_el = aria_tab(tab_el, i, count, is_selected, tab_focusable);
                if let Some(btn) = close_btn {
                    row()
                        .key(format!("{}-wrap-{i}", self.key))
                        .role("none")
                        .child(tab_el)
                        .child(btn)
                } else {
                    tab_el
                }
            } else {
                if let Some(btn) = close_btn {
                    tab_el = tab_el.child(btn);
                }
                aria_tab(tab_el, i, count, is_selected, tab_focusable)
            };

            nav_meta.push(NavMeta {
                id: item.id,
                key: tab_key,
                label: item.label,
                disabled: item.disabled,
                pinned: item.pinned,
            });
            children.push(entry);
        }

        if self.on_select.is_some() || track_reorder {
            let meta: Rc<[NavMeta]> = nav_meta.into();
            let explicit_keys: Box<[bool]> = explicit_keys.into_boxed_slice();
            let base_key = self.key;
            let orientation = self.orientation;
            let cfg = TabRovingConfig {
                axis: orientation_to_axis(orientation),
                wrap: self.wrap,
                activation: self.activation,
                consume_cross_axis: false,
            };
            let on_select = self.on_select.clone();
            let on_reorder = self.on_reorder.clone();
            let ranges = group_ranges;

            list = list.chain_on_key_handler(KeyHandler::from_erased(move |s, ev, tx| -> bool {
                // Only fall back to `selected` when focus sits on the tablist container itself;
                // leave keys on non-tab descendants (such as a focusable close button) alone.
                let focused_idx = match focused_nav_index(&meta, tx) {
                    Some(idx) => Some(idx),
                    None if tx.key_on_focused() => selected,
                    None => return false,
                };

                // Alt+Arrow and Alt+Shift+Arrow keyboard reorder within pin/group partition bounds.
                if track_reorder
                    && let Some(cb) = &on_reorder
                    && ev.mods.alt
                    && !ev.mods.cmd
                    && !ev.mods.ctrl
                    && !ev.mods.logo
                    && let Some(idx) = focused_idx
                    && !meta[idx].disabled
                {
                    let rtl = tx.key_direction() == Direction::Rtl;
                    let delta: Option<isize> = match (orientation, &ev.key) {
                        (Orientation::Horizontal, Key::Left) => Some(if rtl { 1 } else { -1 }),
                        (Orientation::Horizontal, Key::Right) => Some(if rtl { -1 } else { 1 }),
                        (Orientation::Vertical, Key::Up) => Some(-1),
                        (Orientation::Vertical, Key::Down) => Some(1),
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
                                let caller_set_focus = tx.blur
                                    || tx.cold().is_some_and(|cold| cold.focus_to.is_some());
                                if !caller_set_focus {
                                    // Keep explicit/stable keys on the moved tab; only shift default
                                    // positional `{key}-tab-{index}` keys to `dst`.
                                    let focus_key = if explicit_keys[idx] {
                                        meta[idx].key.clone()
                                    } else {
                                        format!("{base_key}-tab-{dst}")
                                    };
                                    tx.focus(focus_key, true);
                                }
                            }
                            return true;
                        }
                    }
                }

                step_tab_roving(&meta, focused_idx, cfg, on_select.as_ref(), s, ev, tx)
            }));
        }

        list.children(children)
    }
}
