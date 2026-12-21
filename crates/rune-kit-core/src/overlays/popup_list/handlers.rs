//! Event handlers, hover gating, virtual-row wiring, and passive outside-press observation for
//! [`super::PopupList`].

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::{Rc, Weak};

use rune::{
    AnyPressHandler, BoolHandler, El, PointerButton, PointerEvent, ScrollPos, StateAccess,
    StateRef, Tx, TxHandler, el,
};
use rune_core::FxHashMap;

use super::row::{PopupItemKind, PopupRows, default_item_height};
use crate::headless::scrim_handler;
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

type ErasedActiveFn = Rc<dyn Fn(StateAccess<'_>, usize, &mut Tx)>;
type ErasedHoverChangeFn = Rc<dyn Fn(StateAccess<'_>, Option<usize>, &mut Tx)>;
type ErasedChooseFn = Rc<dyn Fn(StateAccess<'_>, &str, &mut Tx)>;
type ErasedRowHeightFn = Rc<dyn Fn(StateRef<'_>, usize) -> Option<f32>>;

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

const _: Option<&dyn PopupBind> = None;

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

fn erase_active<S: 'static>(f: &ActiveFn<S>) -> ErasedActiveFn {
    let f = Rc::clone(f);
    Rc::new(move |s: StateAccess<'_>, idx: usize, tx: &mut Tx| f(s.downcast::<S>(), idx, tx))
}

fn erase_hover<S: 'static>(f: &HoverChangeFn<S>) -> ErasedHoverChangeFn {
    let f = Rc::clone(f);
    Rc::new(move |s: StateAccess<'_>, idx: Option<usize>, tx: &mut Tx| f(s.downcast::<S>(), idx, tx))
}

fn erase_choose<S: 'static>(f: &ChooseFn<S>) -> ErasedChooseFn {
    let f = Rc::clone(f);
    Rc::new(move |s: StateAccess<'_>, id: &str, tx: &mut Tx| f(s.downcast::<S>(), id, tx))
}

fn erase_row_heights<S: 'static>(f: &RowHeightFn<S>) -> ErasedRowHeightFn {
    let f = Rc::clone(f);
    Rc::new(move |s: StateRef<'_>, idx: usize| f(s.downcast::<S>(), idx))
}

fn assert_state<S: 'static>(s: StateRef<'_>) {
    s.downcast::<S>();
}

fn has_state<S: 'static>(s: StateRef<'_>) -> bool {
    s.cast::<S>().is_some()
}

fn noop_press<S: 'static>() -> TxHandler {
    TxHandler::new(|_: &mut S, _| {})
}

#[derive(Clone, Copy)]
struct StateCheck {
    assert: fn(StateRef<'_>),
    has: fn(StateRef<'_>) -> bool,
    noop_press: fn() -> TxHandler,
}

impl StateCheck {
    fn of<S: 'static>() -> Self {
        Self { assert: assert_state::<S>, has: has_state::<S>, noop_press: noop_press::<S> }
    }

    fn assert_state(self, s: StateRef<'_>) {
        (self.assert)(s);
    }

    fn has_state(self, s: StateRef<'_>) -> bool {
        (self.has)(s)
    }

    fn noop_press(self) -> TxHandler {
        (self.noop_press)()
    }
}

#[derive(Clone)]
struct ErasedPopupBind {
    on_active: Option<ErasedActiveFn>,
    on_hover_change: Option<ErasedHoverChangeFn>,
    on_choose: Option<ErasedChooseFn>,
    gate: HoverGate,
    state: StateCheck,
}

impl ErasedPopupBind {
    fn assert_state(&self, s: StateRef<'_>) {
        self.state.assert_state(s);
    }
}

struct VirtualRowsSpec<'a> {
    count: usize,
    row_h: f32,
    items: &'a Rc<dyn PopupRows>,
    key: RowKey,
    build: RowBuild,
    row_heights: Option<ErasedRowHeightFn>,
    row_heights_version: Option<u64>,
}

fn default_non_option_height(items: &dyn PopupRows, i: usize, row_h: f32) -> Option<f32> {
    let kind = items.kind(i);
    (kind != PopupItemKind::Option).then(|| default_item_height(kind, row_h))
}

#[inline(never)]
fn bind_disabled_item_inner(
    item: El,
    on_hover_change: ErasedHoverChangeFn,
    gate: &HoverGate,
    state: StateCheck,
) -> El {
    let gate = gate.clone();
    // Use `on_hover_change_handler` rather than `on_hover_handler` so disabled rows do not
    // claim `primary_target` and blur outside inputs on press while still reporting `None`
    // when moving off an active hovered row.
    item.on_hover_change_handler(BoolHandler::from_erased(move |s, inside, tx| {
        state.assert_state(s.as_state_ref());
        if !inside || !gate.take() || gate.hovered.replace(None).is_none() {
            tx.live_only();
            return;
        }
        on_hover_change(s, None, tx);
    }))
}

#[inline(never)]
fn bind_item_inner(
    mut item: El,
    index: usize,
    on_active: Option<ErasedActiveFn>,
    on_hover_change: Option<ErasedHoverChangeFn>,
    on_choose: Option<TxHandler>,
    gate: &HoverGate,
    state: StateCheck,
) -> El {
    if on_active.is_some() || on_hover_change.is_some() {
        let gate = gate.clone();
        item = item.on_hover_handler(TxHandler::from_erased(move |mut s: StateAccess<'_>, tx: &mut Tx| {
            state.assert_state(s.as_state_ref());
            if !gate.take() {
                tx.live_only();
                return;
            }
            if let Some(f) = &on_active {
                f(s.reborrow(), index, tx);
            }
            if let Some(f) = &on_hover_change {
                gate.hovered.set(Some(index));
                f(s, Some(index), tx);
            }
        }));
    }
    item.on_press(on_choose.unwrap_or_else(|| state.noop_press()))
}

#[inline(never)]
fn bind_viewport_inner(
    mut viewport: El,
    has_active: bool,
    on_hover_change: Option<ErasedHoverChangeFn>,
    on_scroll_offset: Option<&ScrollOffsetFn>,
    gate: &HoverGate,
    state: StateCheck,
) -> El {
    // Leave scroll offset observation completely unset when neither hover gating nor a
    // caller `on_scroll_offset` callback is configured so `PoseOnly` stays armed.
    if has_active || on_hover_change.is_some() {
        let (move_gate, scroll_gate, leave_gate) = (gate.clone(), gate.clone(), gate.clone());
        viewport = viewport
            .on_pointer_move_any(move |p, tx| {
                move_gate.record_move(p);
                tx.live_only();
            })
            .chain_scroll_offset(move |_| scroll_gate.on_scroll())
            .on_hover_change_handler(BoolHandler::from_erased(move |s, inside, tx| {
                state.assert_state(s.as_state_ref());
                if inside {
                    tx.live_only();
                    return;
                }
                leave_gate.clear();
                match &on_hover_change {
                    Some(f) => f(s, None, tx),
                    None => tx.live_only(),
                }
            }));
    }
    if let Some(cb) = on_scroll_offset {
        let cb = Rc::clone(cb);
        viewport = viewport.chain_scroll_offset(move |pos| cb(pos));
    }
    viewport
}

#[inline(never)]
fn virtual_rows_inner(list: El, bind: ErasedPopupBind, spec: VirtualRowsSpec<'_>) -> El {
    let VirtualRowsSpec { count, row_h, items, key, build, row_heights, row_heights_version } = spec;
    let state = bind.state;
    let row_heights_build = row_heights.clone();
    let mut rows = list.virtual_rows_erased(
        count,
        row_h,
        move |s, i| {
            state.assert_state(s);
            Cow::Owned(key(i))
        },
        move |s: StateRef<'_>, i| {
            bind.assert_state(s);
            let callback_h = || row_heights_build.as_ref().map(|f| f(s, i));
            build(i, &callback_h, &bind)
        },
    );
    let has_known = items.has_known_heights();
    if let Some(heights) = row_heights {
        if has_known {
            let items = Rc::clone(items);
            rows = rows.virtual_row_heights_erased(move |s: StateRef<'_>, i| {
                state.assert_state(s);
                items
                    .known_height(i)
                    .or_else(|| heights(s, i))
                    .or_else(|| default_non_option_height(items.as_ref(), i, row_h))
            });
        } else {
            rows = rows.virtual_row_heights_erased(move |s: StateRef<'_>, i| heights(s, i));
        }
        if let Some(version) = row_heights_version {
            rows = rows.virtual_row_heights_version(version);
        }
    } else if has_known {
        let items = Rc::clone(items);
        rows = rows.virtual_row_heights_erased(move |_, i| {
            items
                .known_height(i)
                .or_else(|| default_non_option_height(items.as_ref(), i, row_h))
        });
    }
    rows
}

impl PopupBind for ErasedPopupBind {
    fn bind_disabled_item(&self, item: El) -> El {
        match &self.on_hover_change {
            Some(f) => bind_disabled_item_inner(item, Rc::clone(f), &self.gate, self.state),
            None => item,
        }
    }

    fn bind_item(&self, item: El, index: usize, id: String) -> El {
        let on_choose = self
            .on_choose
            .clone()
            .map(|f| TxHandler::from_erased(move |s: StateAccess<'_>, tx: &mut Tx| f(s, &id, tx)));
        bind_item_inner(
            item,
            index,
            self.on_active.clone(),
            self.on_hover_change.clone(),
            on_choose,
            &self.gate,
            self.state,
        )
    }

    fn bind_viewport(&self, viewport: El) -> El {
        bind_viewport_inner(
            viewport,
            self.on_active.is_some(),
            self.on_hover_change.clone(),
            None,
            &self.gate,
            self.state,
        )
    }

    fn scrim(&self, _key: String) -> Option<El> {
        None
    }

    fn bind_content(&self, content: El) -> El {
        content.on_press(self.state.noop_press())
    }

    fn has_row_heights(&self) -> bool {
        false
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
        virtual_rows_inner(
            list,
            self.clone(),
            VirtualRowsSpec {
                count,
                row_h,
                items,
                key,
                build,
                row_heights: None,
                row_heights_version: None,
            },
        )
    }
}

impl<S: 'static> PopupBind for PopupHandlers<S> {
    fn bind_disabled_item(&self, item: El) -> El {
        match &self.on_hover_change {
            Some(f) => bind_disabled_item_inner(item, erase_hover(f), &self.gate, StateCheck::of::<S>()),
            None => item,
        }
    }

    fn bind_item(&self, item: El, index: usize, id: String) -> El {
        let on_choose = self
            .on_choose
            .clone()
            .map(|f| TxHandler::new(move |s: &mut S, tx: &mut Tx| f(s, &id, tx)));
        bind_item_inner(
            item,
            index,
            self.on_active.as_ref().map(erase_active),
            self.on_hover_change.as_ref().map(erase_hover),
            on_choose,
            &self.gate,
            StateCheck::of::<S>(),
        )
    }

    fn bind_viewport(&self, viewport: El) -> El {
        bind_viewport_inner(
            viewport,
            self.on_active.is_some(),
            self.on_hover_change.as_ref().map(erase_hover),
            self.on_scroll_offset.as_ref(),
            &self.gate,
            StateCheck::of::<S>(),
        )
    }

    fn scrim(&self, key: String) -> Option<El> {
        let close = self.on_close.clone()?;
        Some(scrim_handler(key, TxHandler::new(move |s: &mut S, _| close(s))))
    }

    fn bind_content(&self, content: El) -> El {
        content.on_press(StateCheck::of::<S>().noop_press())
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
        let bind = ErasedPopupBind {
            on_active: self.on_active.as_ref().map(erase_active),
            on_hover_change: self.on_hover_change.as_ref().map(erase_hover),
            on_choose: self.on_choose.as_ref().map(erase_choose),
            gate: self.gate.clone(),
            state: StateCheck::of::<S>(),
        };
        virtual_rows_inner(
            list,
            bind,
            VirtualRowsSpec {
                count,
                row_h,
                items,
                key,
                build,
                row_heights: self.row_heights.as_ref().map(erase_row_heights),
                row_heights_version: self.row_heights_version,
            },
        )
    }
}

fn is_outside(p: PointerEvent) -> bool {
    p.x < 0.0 || p.y < 0.0 || p.x > p.w || p.y > p.h
}

fn fire_outside_press(
    mut s: StateAccess<'_>,
    btn: PointerButton,
    p: PointerEvent,
    tx: &mut Tx,
    on_outside_press: Option<&AnyPressHandler>,
    on_close: Option<&TxHandler>,
) {
    if let Some(outside) = on_outside_press {
        outside.call(s.reborrow(), btn, p, tx);
    }
    if let Some(close) = on_close {
        close.call(s, tx);
    }
}

#[inline(never)]
fn outside_press_observer_inner(
    on_outside_press: Option<AnyPressHandler>,
    on_close: Option<TxHandler>,
    excluded: Vec<String>,
    state: StateCheck,
) -> El {
    let host = el()
        .key("dismiss-observer")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .a11y_hidden();
    if excluded.is_empty() {
        return host.on_any_press_handler(AnyPressHandler::from_erased(move |s, btn, p, tx| {
            state.assert_state(s.as_state_ref());
            if is_outside(p) {
                fire_outside_press(s, btn, p, tx, on_outside_press.as_ref(), on_close.as_ref());
            }
        }));
    }
    let excluded: Rc<[String]> = excluded.into();
    host.on_any_press_handler(AnyPressHandler::from_erased(move |s, btn, p, tx| {
        state.assert_state(s.as_state_ref());
        tx.live_only();
        if is_outside(p) {
            let excluded = Rc::clone(&excluded);
            let on_outside_press = on_outside_press.clone();
            let on_close = on_close.clone();
            tx.elements_at_erased(p.window_x, p.window_y, move |s, stack, tx| {
                if !state.has_state(s.as_state_ref()) {
                    return;
                }
                if picked_matches_excluded(&stack, &excluded) {
                    tx.live_only();
                    return;
                }
                fire_outside_press(s, btn, p, tx, on_outside_press.as_ref(), on_close.as_ref());
            });
        }
    }))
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
    let on_outside_press =
        on_outside_press.map(|f| AnyPressHandler::new(move |s: &mut S, btn, p, tx| f(s, btn, p, tx)));
    let on_close = on_close.map(|f| TxHandler::new(move |s: &mut S, _| f(s)));
    Some(outside_press_observer_inner(on_outside_press, on_close, excluded, StateCheck::of::<S>()))
}
