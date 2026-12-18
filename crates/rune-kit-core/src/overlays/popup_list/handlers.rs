//! Event handlers, hover gating, virtual-row wiring, and passive outside-press observation for
//! [`super::PopupList`].

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::{Rc, Weak};

use rune::{El, PointerButton, PointerEvent, ScrollPos, Tx, TxHandler, el};
use rune_core::FxHashMap;

use super::row::{PopupItemKind, PopupRows, default_item_height};
use crate::overlays::overlay::scrim;
use crate::overlays::popover::picked_matches_excluded;

pub(super) type RowKey = Rc<dyn Fn(usize) -> String>;
pub(super) type RowBuild = Rc<dyn Fn(usize, &dyn Fn() -> Option<Option<f32>>, &dyn PopupBind) -> El>;

pub(super) type ActiveFn<S> = Rc<dyn Fn(&mut S, usize, &mut Tx)>;
pub(super) type HoverChangeFn<S> = Rc<dyn Fn(&mut S, Option<usize>, &mut Tx)>;
pub(super) type ChooseFn<S> = Rc<dyn Fn(&mut S, &str, &mut Tx)>;
pub(super) type CloseFn<S> = Rc<dyn Fn(&mut S)>;
pub(super) type OutsidePressFn<S> = Rc<dyn Fn(&mut S, PointerButton, PointerEvent, &mut Tx)>;
pub(super) type RowHeightFn<S> = Rc<dyn Fn(&S, usize) -> Option<f32>>;
pub(super) type ScrollOffsetFn = Rc<dyn Fn(ScrollPos)>;

const MAX_TRACKED_HOVER_SLOTS: usize = 64;

type HoveredSlot = Rc<Cell<Option<usize>>>;

struct HoverStore {
    slots: FxHashMap<String, Weak<Cell<Option<usize>>>>,
    prune_at: usize,
}

impl Default for HoverStore {
    fn default() -> Self {
        Self { slots: FxHashMap::default(), prune_at: MAX_TRACKED_HOVER_SLOTS }
    }
}

impl HoverStore {
    fn sweep_dead(&mut self) {
        self.slots.retain(|_, slot| slot.strong_count() > 0);
        self.prune_at = self.slots.len().saturating_mul(2).max(MAX_TRACKED_HOVER_SLOTS);
    }
}

fn rest_hover_store(store: &mut HoverStore, _commit_gen: u64) {
    store.sweep_dead();
    if store.slots.is_empty() {
        store.slots.shrink_to_fit();
    } else {
        let cap = store.slots.len().saturating_mul(2).max(8);
        if store.slots.capacity() > crate::budget::hash_usable_cap(cap) {
            store.slots.shrink_to(cap);
        }
    }
}

fn hovered_slot(key: &str) -> HoveredSlot {
    let store = rune::runtime_slot(HoverStore::default, Some(rest_hover_store));
    let mut store = store.borrow_mut();
    if let Some(existing) = store.slots.get(key).and_then(Weak::upgrade) {
        return existing;
    }
    if store.slots.len() >= store.prune_at {
        store.sweep_dead();
    }
    let created = Rc::new(Cell::new(None));
    store.slots.insert(key.to_owned(), Rc::downgrade(&created));
    created
}

/// Suppresses row hover callbacks when scroll or layout moves rows under a stationary pointer,
/// and tracks the currently reported hovered row across rebuilds so non-selectable rows do not
/// emit redundant `None` clears when nothing is hovered.
#[derive(Clone, Default)]
struct HoverGate {
    moved: Rc<Cell<bool>>,
    last_pos: Rc<Cell<Option<(f32, f32)>>>,
    hovered: HoveredSlot,
}

impl HoverGate {
    fn record_move(&self, p: PointerEvent) {
        let pos = (p.window_x, p.window_y);
        if self.last_pos.replace(Some(pos)) != Some(pos) {
            self.moved.set(true);
        }
    }
    fn on_scroll(&self) {
        self.moved.set(false);
    }
    fn clear(&self) {
        self.moved.set(false);
        self.last_pos.set(None);
        self.hovered.set(None);
    }
    fn take(&self) -> bool {
        self.moved.replace(false)
    }
}

pub(crate) trait PopupBind {
    fn bind_disabled_item(&self, item: El) -> El;
    fn bind_item(&self, item: El, index: usize, id: String) -> El;
    fn bind_viewport(&self, viewport: El) -> El;
    fn scrim(&self, key: String) -> Option<El>;
    fn bind_content(&self, content: El) -> El;
    fn has_row_heights(&self) -> bool;
    /// `list` as a virtual list of `count` rows keyed by `key` and built by `build` with these
    /// handlers, as each mounts.
    fn virtual_rows(
        &self,
        list: El,
        count: usize,
        row_h: f32,
        items: &Rc<dyn PopupRows>,
        key: RowKey,
        build: RowBuild,
    ) -> El;
}

pub(crate) struct PopupHandlers<S> {
    pub(crate) on_active: Option<ActiveFn<S>>,
    pub(crate) on_hover_change: Option<HoverChangeFn<S>>,
    pub(crate) on_choose: Option<ChooseFn<S>>,
    pub(crate) on_close: Option<CloseFn<S>>,
    pub(super) row_heights: Option<RowHeightFn<S>>,
    pub(super) row_heights_version: Option<u64>,
    pub(super) on_scroll_offset: Option<ScrollOffsetFn>,
    gate: HoverGate,
}

impl<S> Default for PopupHandlers<S> {
    fn default() -> Self {
        Self {
            on_active: None,
            on_hover_change: None,
            on_choose: None,
            on_close: None,
            row_heights: None,
            row_heights_version: None,
            on_scroll_offset: None,
            gate: HoverGate::default(),
        }
    }
}

impl<S> PopupHandlers<S> {
    pub(super) fn attach_hover_slot(&mut self, key: &str) {
        if self.on_hover_change.is_some() {
            self.gate.hovered = hovered_slot(key);
        }
    }
}

impl<S: 'static> PopupBind for PopupHandlers<S> {
    fn bind_disabled_item(&self, mut item: El) -> El {
        if let Some(on_hover_change) = &self.on_hover_change {
            let (on_hover_change, gate) = (on_hover_change.clone(), self.gate.clone());
            // Use `on_hover_change` rather than `on_hover_handler` so disabled rows do not
            // claim `primary_target` and blur outside inputs on press while still reporting
            // `None` when moving off an active hovered row.
            item = item.on_hover_change(move |s: &mut S, inside: bool, tx: &mut Tx| {
                if !inside || !gate.take() || gate.hovered.replace(None).is_none() {
                    tx.live_only();
                    return;
                }
                on_hover_change(s, None, tx);
            });
        }
        item
    }

    fn bind_item(&self, mut item: El, index: usize, id: String) -> El {
        if self.on_active.is_some() || self.on_hover_change.is_some() {
            let (on_active, on_hover_change, gate) =
                (self.on_active.clone(), self.on_hover_change.clone(), self.gate.clone());
            item = item.on_hover_handler(TxHandler::new(move |s: &mut S, tx: &mut Tx| {
                if !gate.take() {
                    tx.live_only();
                    return;
                }
                if let Some(f) = &on_active {
                    f(s, index, tx);
                }
                if let Some(f) = &on_hover_change {
                    gate.hovered.set(Some(index));
                    f(s, Some(index), tx);
                }
            }));
        }
        if let Some(on_choose) = &self.on_choose {
            let on_choose = on_choose.clone();
            item.on_press(move |s: &mut S, tx: &mut Tx| on_choose(s, &id, tx))
        } else {
            item.on_press(|_: &mut S| {})
        }
    }

    fn bind_viewport(&self, mut viewport: El) -> El {
        // Leave scroll offset observation completely unset when neither hover gating nor a
        // caller `on_scroll_offset` callback is configured so `PoseOnly` stays armed.
        if self.on_active.is_some() || self.on_hover_change.is_some() {
            let (move_gate, scroll_gate, leave_gate) =
                (self.gate.clone(), self.gate.clone(), self.gate.clone());
            let on_hover_change = self.on_hover_change.clone();
            viewport = viewport
                .on_pointer_move_any(move |p, tx| {
                    move_gate.record_move(p);
                    tx.live_only();
                })
                .chain_scroll_offset(move |_| scroll_gate.on_scroll())
                .on_hover_change(move |s: &mut S, inside: bool, tx: &mut Tx| {
                    if inside {
                        tx.live_only();
                        return;
                    }
                    leave_gate.clear();
                    match &on_hover_change {
                        Some(f) => f(s, None, tx),
                        None => tx.live_only(),
                    }
                });
        }
        if let Some(cb) = &self.on_scroll_offset {
            let cb = Rc::clone(cb);
            viewport = viewport.chain_scroll_offset(move |pos| cb(pos));
        }
        viewport
    }

    fn scrim(&self, key: String) -> Option<El> {
        self.on_close.as_ref().map(|close| {
            let close = close.clone();
            scrim(key, move |s: &mut S| close(s))
        })
    }

    fn bind_content(&self, content: El) -> El {
        content.on_press(|_: &mut S| {})
    }

    fn has_row_heights(&self) -> bool {
        self.row_heights.is_some()
    }

    fn virtual_rows(
        &self,
        list: El,
        count: usize,
        row_h: f32,
        items: &Rc<dyn PopupRows>,
        key: RowKey,
        build: RowBuild,
    ) -> El {
        let bind = PopupHandlers::<S> {
            on_active: self.on_active.clone(),
            on_hover_change: self.on_hover_change.clone(),
            on_choose: self.on_choose.clone(),
            on_close: None,
            row_heights: None,
            row_heights_version: None,
            on_scroll_offset: None,
            gate: self.gate.clone(),
        };
        let row_heights_build = self.row_heights.clone();
        let mut rows = list.virtual_rows(
            count,
            row_h,
            move |_: &S, i| Cow::Owned(key(i)),
            move |s: &S, i| {
                let callback_h = || row_heights_build.as_ref().map(|f| f(s, i));
                build(i, &callback_h, &bind)
            },
        );
        let has_known = items.has_known_heights();
        if let Some(heights) = self.row_heights.clone() {
            if has_known {
                let items = items.clone();
                rows = rows.virtual_row_heights(move |s: &S, i| {
                    items
                        .known_height(i)
                        .or_else(|| heights(s, i))
                        .or_else(|| {
                            let kind = items.kind(i);
                            (kind != PopupItemKind::Option).then(|| default_item_height(kind, row_h))
                        })
                });
            } else {
                rows = rows.virtual_row_heights(move |s: &S, i| heights(s, i));
            }
            if let Some(version) = self.row_heights_version {
                rows = rows.virtual_row_heights_version(version);
            }
        } else if has_known {
            let items = items.clone();
            rows = rows.virtual_row_heights_erased(move |_, i| {
                items.known_height(i).or_else(|| {
                    let kind = items.kind(i);
                    (kind != PopupItemKind::Option).then(|| default_item_height(kind, row_h))
                })
            });
        }
        rows
    }
}

/// Passive outside-press observer mounted on a hidden pinned child covering `{key}-content`'s
/// full layout box (Rune borders take no layout space), leaving the returned surface element's
/// own `on_any_press` slot free for callers.
///
/// When `excluded` is empty, `on_outside_press` and `on_close` run synchronously inside
/// `on_any_press` so callers relying on same-handler ordering (such as flagging an underlying
/// canvas to swallow the dismissing click) observe the exact pre-commit state. When `excluded` is
/// non-empty, `Tx::elements_at` inspects ancestor key segments before firing callbacks.
pub(super) fn outside_press_observer<S: 'static>(
    on_outside_press: Option<OutsidePressFn<S>>,
    on_close: Option<CloseFn<S>>,
    excluded: Vec<String>,
) -> Option<El> {
    if on_outside_press.is_none() && on_close.is_none() {
        return None;
    }
    if excluded.is_empty() {
        Some(
            el().key("dismiss-observer")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .a11y_hidden()
                .on_any_press(move |s: &mut S, btn, p, tx| {
                    if p.x < 0.0 || p.y < 0.0 || p.x > p.w || p.y > p.h {
                        if let Some(outside) = &on_outside_press {
                            outside(s, btn, p, tx);
                        }
                        if let Some(close) = &on_close {
                            close(s);
                        }
                    }
                }),
        )
    } else {
        let excluded: Rc<[String]> = excluded.into();
        Some(
            el().key("dismiss-observer")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .a11y_hidden()
                .on_any_press(move |_s: &mut S, btn, p, tx| {
                    if p.x < 0.0 || p.y < 0.0 || p.x > p.w || p.y > p.h {
                        tx.live_only();
                        let excluded = Rc::clone(&excluded);
                        let on_outside_press = on_outside_press.clone();
                        let on_close = on_close.clone();
                        tx.elements_at(p.window_x, p.window_y, move |s: &mut S, stack, tx: &mut Tx| {
                            if picked_matches_excluded(&stack, &excluded) {
                                tx.live_only();
                                return;
                            }
                            if let Some(outside) = &on_outside_press {
                                outside(s, btn, p, tx);
                            }
                            if let Some(close) = &on_close {
                                close(s);
                            }
                        });
                    } else {
                        tx.live_only();
                    }
                }),
        )
    }
}
