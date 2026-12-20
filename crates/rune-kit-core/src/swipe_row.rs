//! Standalone [`SwipeRow`] wrapper for touch-driven leading/trailing swipe actions on rows
//! (including rows inside `El::virtual_rows`), paired with [`swipe_context_menu`] for mounting
//! the exact same action list into a root overlay layer for pointer and keyboard users.
//!
//! Designed with `@aakshintala` in `anomalyco/rune#4048`.

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use rune::{
    Anim, Color, Cx, Direction, Drag, DragHandler, El, Haptic, Icon, ImpactStrength, Key, KeyEvent,
    KeyHandler, Live, Phase, PointerEvent, PointerHandler, Spring, StateAccess, Tx, TxHandler, col,
    el, icon, row, text,
};
use rune_core::FxHashMap;

pub use rune_headless::swipe_row::{
    DEFAULT_ACTION_WIDTH, DEFAULT_FULL_SWIPE_FRACTION, DEFAULT_FULL_SWIPE_HYSTERESIS,
    DEFAULT_OVERSWIPE_LIMIT, DEFAULT_REVEAL_THRESHOLD, DEFAULT_SWIPE_VELOCITY, SwipeConfig,
    SwipeContextMenu, SwipeEffect, SwipeEvent, SwipePhase, SwipeRowBounds, SwipeSide, SwipeState,
    swipe_action_key, swipe_content_key, swipe_menu_key,
};

use crate::{Kit, Menu, MenuItem, nonblank};

#[cfg(test)]
#[path = "swipe_row_tests.rs"]
mod tests;

const KEPT_ROWS: usize = 256;
const ACTION_ICON_SIZE: f32 = 16.0;

type SwipeLens<Id> = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut SwipeState<Id>>>;
type AnyTxFn = Rc<dyn Fn(&mut dyn Any, &mut Tx)>;

/// Visual semantic tone for a [`SwipeAction`] button inside a revealed swipe tray.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SwipeActionTone {
    #[default]
    Neutral,
    Accent,
    Info,
    Success,
    Warning,
    Danger,
}

fn tone_colors(k: &Kit, tone: SwipeActionTone) -> (Color, Color) {
    match tone {
        SwipeActionTone::Neutral => (k.c.bg_button_neutral, k.c.text_base),
        SwipeActionTone::Accent => (k.c.bg_accent, k.c.submit_fg),
        SwipeActionTone::Info => (k.c.info.bg, k.c.info.fg),
        SwipeActionTone::Success => (k.c.success.bg, k.c.success.fg),
        SwipeActionTone::Warning => (k.c.warning.bg, k.c.warning.fg),
        SwipeActionTone::Danger => (k.c.danger.bg, k.c.danger.fg),
    }
}

/// One action offered in a [`SwipeRow`]'s revealed tray, on full-swipe commit (when first and
/// enabled on its side), as a custom accessibility action, and in [`swipe_context_menu`].
#[derive(Clone)]
pub struct SwipeAction {
    id: String,
    label: String,
    icon: Option<&'static Icon>,
    tone: SwipeActionTone,
    shortcut: Option<String>,
    disabled: bool,
    handler: Option<TxHandler>,
    any_handler: Option<AnyTxFn>,
}

impl SwipeAction {
    /// Creates a swipe action with a stable `id` and display `label`.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(), label: label.into(), icon: None, tone: SwipeActionTone::Neutral,
            shortcut: None, disabled: false, handler: None, any_handler: None,
        }
    }
    pub fn icon(mut self, icon: &'static Icon) -> Self { self.icon = Some(icon); self }
    pub fn tone(mut self, tone: SwipeActionTone) -> Self { self.tone = tone; self }
    pub fn danger(self) -> Self { self.tone(SwipeActionTone::Danger) }
    pub fn shortcut(mut self, s: impl Into<String>) -> Self { self.shortcut = nonblank(s); self }
    pub fn disabled(mut self, disabled: bool) -> Self { self.disabled = disabled; self }
    pub fn on_trigger<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_trigger_tx(move |s: &mut S, _| f(s))
    }
    pub fn on_trigger_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        let f = Rc::new(f);
        let f1 = Rc::clone(&f);
        self.handler = Some(TxHandler::try_new(move |s: &mut S, tx| f1(s, tx)));
        self.any_handler = Some(Rc::new(move |any: &mut dyn Any, tx| {
            if let Some(s) = any.downcast_mut::<S>() { f(s, tx); }
        }));
        self
    }
    /// Pre-erased variant of [`Self::on_trigger_tx`] (used on swipe tray, full swipe, and a11y).
    pub fn on_trigger_handler(mut self, handler: TxHandler) -> Self {
        self.handler = Some(handler);
        self.any_handler = None;
        self
    }
    pub fn id(&self) -> &str { &self.id }
    pub fn label(&self) -> &str { &self.label }
    pub fn icon_ref(&self) -> Option<&'static Icon> { self.icon }
    pub fn action_tone(&self) -> SwipeActionTone { self.tone }
    pub fn shortcut_ref(&self) -> Option<&str> { self.shortcut.as_deref() }
    pub fn is_disabled(&self) -> bool { self.disabled }
    pub fn is_enabled(&self) -> bool { !self.disabled }

    fn into_menu_item<S: 'static, Id: Clone + PartialEq + 'static>(
        self,
        lens: Rc<dyn for<'s> Fn(&'s mut S) -> &'s mut SwipeState<Id>>,
    ) -> MenuItem {
        let mut item = build_base_menu_item(self.id, self.label, self.tone, self.disabled, self.icon, self.shortcut);
        if !self.disabled {
            let any_handler = self.any_handler;
            item = item.on_select_tx(move |s: &mut S, tx: &mut Tx| {
                drop(lens(s).close_context_menu());
                if let Some(h) = &any_handler { h(s, tx); }
            });
        }
        item
    }
}

/// Shared leading + trailing action list passed identically to [`SwipeRow::actions`] and
/// [`swipe_context_menu`].
#[derive(Clone, Default)]
pub struct SwipeActions {
    pub leading: Vec<SwipeAction>,
    pub trailing: Vec<SwipeAction>,
}

impl SwipeActions {
    pub fn new() -> Self { Self::default() }
    pub fn leading(mut self, action: SwipeAction) -> Self { self.leading.push(action); self }
    pub fn trailing(mut self, action: SwipeAction) -> Self { self.trailing.push(action); self }
    pub fn is_empty(&self) -> bool { self.leading.is_empty() && self.trailing.is_empty() }
}

struct LiveSwipeSlot {
    offset: Live<[f32; 2]>,
    rect: Cell<[f32; 4]>,
    drag_active: Cell<bool>,
}

impl LiveSwipeSlot {
    fn new() -> Self {
        Self { offset: Live::new([0.0, 0.0]), rect: Cell::new([0.0; 4]), drag_active: Cell::new(false) }
    }
}

#[derive(Default)]
struct SwipeSlotMap(FxHashMap<String, Rc<LiveSwipeSlot>>);

fn rest_swipe_slots(map: &mut SwipeSlotMap, _commit_gen: u64) {
    map.0.retain(|_, v| Rc::strong_count(v) > 1 || v.drag_active.get());
    if map.0.is_empty() {
        map.0.shrink_to_fit();
    }
}

fn live_slot(key: &str) -> Rc<LiveSwipeSlot> {
    let slot = rune::runtime_slot(SwipeSlotMap::default, Some(rest_swipe_slots));
    let mut guard = slot.borrow_mut();
    let map = &mut guard.0;
    if let Some(existing) = map.get(key) {
        return Rc::clone(existing);
    }
    if map.len() >= KEPT_ROWS {
        map.retain(|_, v| Rc::strong_count(v) > 1 || v.drag_active.get());
        if map.len() >= KEPT_ROWS {
            map.retain(|_, v| v.drag_active.get());
        }
    }
    let created = Rc::new(LiveSwipeSlot::new());
    map.insert(key.to_owned(), Rc::clone(&created));
    created
}

fn is_context_menu_key(ev: &KeyEvent) -> bool {
    let plain = !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt;
    match ev.key {
        Key::ContextMenu => plain && !ev.mods.shift,
        Key::Function(10) => plain && ev.mods.shift,
        _ => false,
    }
}

fn first_enabled_handler(actions: &[SwipeAction]) -> Option<TxHandler> {
    actions.first().filter(|a| a.is_enabled()).and_then(|a| a.handler.clone())
}

fn first_is_enabled(actions: &[SwipeAction]) -> bool {
    actions.first().is_some_and(SwipeAction::is_enabled)
}

/// Standalone row wrapper adding touch-only horizontal swipe actions, full-swipe commit with
/// haptic feedback, custom accessibility actions, and pointer/keyboard context-menu triggers.
pub struct SwipeRow<'a, Id> {
    key: String,
    id: Id,
    state: &'a SwipeState<Id>,
    child: El,
    leading: Vec<SwipeAction>,
    trailing: Vec<SwipeAction>,
    leading_full_swipe: Option<bool>,
    trailing_full_swipe: Option<bool>,
    action_width: Option<f32>,
    direction: Direction,
    reduced_motion: bool,
    label: Option<String>,
    role: Option<&'static str>,
    surface_fill: Option<Color>,
    context_menu: bool,
    motion: Option<Spring>,
    lens: Option<SwipeLens<Id>>,
}

impl<'a, Id> SwipeRow<'a, Id> {
    /// Wraps `child` with swipe actions for row `id`, keyed `key` and reading `state`.
    pub fn new(key: impl Into<String>, id: Id, state: &'a SwipeState<Id>, child: El) -> Self {
        Self {
            key: key.into(), id, state, child, leading: Vec::new(), trailing: Vec::new(),
            leading_full_swipe: None, trailing_full_swipe: None, action_width: None,
            direction: Direction::Ltr, reduced_motion: false, label: None, role: None,
            surface_fill: None, context_menu: true, motion: None, lens: None,
        }
    }
    pub fn with_cx<S: 'static>(self, cx: &Cx<S>) -> Self { self.reduced_motion(cx.is_reduced_motion()) }
    pub fn actions(mut self, actions: SwipeActions) -> Self {
        self.leading.extend(actions.leading);
        self.trailing.extend(actions.trailing);
        self
    }
    pub fn leading(mut self, action: SwipeAction) -> Self { self.leading.push(action); self }
    pub fn leading_actions(mut self, actions: impl IntoIterator<Item = SwipeAction>) -> Self {
        self.leading.extend(actions);
        self
    }
    pub fn trailing(mut self, action: SwipeAction) -> Self { self.trailing.push(action); self }
    pub fn trailing_actions(mut self, actions: impl IntoIterator<Item = SwipeAction>) -> Self {
        self.trailing.extend(actions);
        self
    }
    pub fn leading_full_swipe(mut self, enabled: bool) -> Self { self.leading_full_swipe = Some(enabled); self }
    pub fn trailing_full_swipe(mut self, enabled: bool) -> Self { self.trailing_full_swipe = Some(enabled); self }
    pub fn action_width(mut self, width: f32) -> Self {
        if width.is_finite() && width > 0.0 { self.action_width = Some(width); }
        self
    }
    pub fn direction(mut self, dir: Direction) -> Self { self.direction = dir; self }
    pub fn reduced_motion(mut self, reduced: bool) -> Self { self.reduced_motion = reduced; self }
    pub fn label(mut self, label: impl Into<String>) -> Self { self.label = nonblank(label); self }
    pub fn role(mut self, role: &'static str) -> Self { self.role = Some(role); self }
    pub fn surface_fill(mut self, color: Color) -> Self { self.surface_fill = Some(color); self }
    /// Enables or disables secondary-press (right-click / touch long-press) and keyboard
    /// (`ContextMenu` / `Shift+F10`) context-menu triggers (default `true`), including on rows
    /// with no leading or trailing swipe actions.
    pub fn context_menu(mut self, enabled: bool) -> Self { self.context_menu = enabled; self }
    pub fn motion(mut self, spring: Spring) -> Self { self.motion = Some(spring); self }
}

impl<'a, Id: Clone + PartialEq + 'static> SwipeRow<'a, Id> {
    /// Binds this row to its app-owned [`SwipeState`] field.
    pub fn bind<S: 'static>(
        mut self,
        lens: impl for<'s> Fn(&'s mut S) -> &'s mut SwipeState<Id> + 'static,
    ) -> Self {
        self.lens = Some(Rc::new(move |state: StateAccess<'_>| state.cast::<S>().map(&lens)));
        self
    }

    /// Builds the swipeable row [`El`].
    pub fn build(self, k: &Kit) -> El {
        let metrics = compute_swipe_metrics(
            SwipeMetricsInput {
                direction: self.direction,
                reduced: self.reduced_motion || self.state.reduced_motion(),
                cfg: *self.state.config(),
                action_width: self.action_width,
                leading_full_swipe: self.leading_full_swipe,
                trailing_full_swipe: self.trailing_full_swipe,
            },
            &self.leading,
            &self.trailing,
        );
        let open_side = self.state.open_row().filter(|(id, _)| *id == &self.id).map(|(_, s)| s);
        let rest_offset =
            (!self.state.is_dragging(&self.id)).then(|| self.state.physical_offset_for(&self.id, metrics.rtl));
        let slot = live_slot(&self.key);
        let handlers = match self.lens {
            Some(lens) => make_row_handlers(
                lens,
                self.id,
                &slot,
                metrics,
                self.context_menu,
                (&self.leading, &self.trailing),
            ),
            None => SwipeRowHandlers::default(),
        };
        let spec = SwipeRowSpec {
            key: self.key,
            child: self.child,
            leading: self.leading,
            trailing: self.trailing,
            role: self.role,
            label: self.label,
            surface_fill: self.surface_fill,
            motion: self.motion,
            metrics,
            open_side,
            rest_offset,
        };
        build_swipe_row(spec, slot, handlers, k)
    }
}

#[derive(Clone, Copy)]
struct SwipeMetricsInput {
    direction: Direction,
    reduced: bool,
    cfg: SwipeConfig,
    action_width: Option<f32>,
    leading_full_swipe: Option<bool>,
    trailing_full_swipe: Option<bool>,
}

#[derive(Clone, Copy)]
struct SwipeMetrics {
    rtl: bool,
    reduced: bool,
    action_w: f32,
    leading_w: f32,
    trailing_w: f32,
    allow_lead_full: bool,
    allow_trail_full: bool,
    has_actions: bool,
}

#[derive(Default)]
struct SwipeRowHandlers {
    close_row: Option<TxHandler>,
    drag: Option<DragHandler>,
    secondary_press: Option<PointerHandler>,
    key: Option<KeyHandler>,
}

struct SwipeRowSpec {
    key: String,
    child: El,
    leading: Vec<SwipeAction>,
    trailing: Vec<SwipeAction>,
    role: Option<&'static str>,
    label: Option<String>,
    surface_fill: Option<Color>,
    motion: Option<Spring>,
    metrics: SwipeMetrics,
    open_side: Option<SwipeSide>,
    rest_offset: Option<f32>,
}

struct TrayOpts<'a> {
    row_key: &'a str,
    name: &'a str,
    width: f32,
    pin_left: bool,
    visible: bool,
}

struct PreparedDrag {
    row_rtl: bool,
    bounds: SwipeRowBounds,
    logical_dx: f32,
    now: f64,
}

struct SwipeCommitHandlers {
    leading: Option<TxHandler>,
    trailing: Option<TxHandler>,
}

#[inline(never)]
fn build_base_menu_item(
    id: String,
    label: String,
    tone: SwipeActionTone,
    disabled: bool,
    ic: Option<&'static Icon>,
    shortcut: Option<String>,
) -> MenuItem {
    let mut item = MenuItem::new(label)
        .key(id)
        .danger(tone == SwipeActionTone::Danger)
        .disabled(disabled);
    if let Some(ic) = ic { item = item.icon(ic); }
    if let Some(sc) = shortcut { item = item.shortcut(sc); }
    item
}

#[inline(never)]
fn compute_swipe_metrics(input: SwipeMetricsInput, leading: &[SwipeAction], trailing: &[SwipeAction]) -> SwipeMetrics {
    let raw_w = input.action_width.unwrap_or(input.cfg.action_width);
    let action_w = if raw_w.is_finite() && raw_w > 0.0 { raw_w } else { DEFAULT_ACTION_WIDTH };
    SwipeMetrics {
        rtl: input.direction == Direction::Rtl,
        reduced: input.reduced,
        action_w,
        leading_w: leading.len() as f32 * action_w,
        trailing_w: trailing.len() as f32 * action_w,
        allow_lead_full: input.leading_full_swipe.unwrap_or(input.cfg.leading_full_swipe) && first_is_enabled(leading),
        allow_trail_full: input.trailing_full_swipe.unwrap_or(input.cfg.trailing_full_swipe)
            && first_is_enabled(trailing),
        has_actions: !leading.is_empty() || !trailing.is_empty(),
    }
}

#[inline]
fn set_slot_offset(slot: &LiveSwipeSlot, x: f32, reduced: bool) {
    if reduced { slot.offset.snap([x, 0.0]); } else { slot.offset.set([x, 0.0]); }
}

#[inline(never)]
fn prepare_swipe_drag(d: &Drag, slot: &LiveSwipeSlot, metrics: &SwipeMetrics, tx: &Tx) -> PreparedDrag {
    let row_rtl = metrics.rtl || d.direction() == Direction::Rtl;
    let mw = slot.rect.get()[2];
    let row_w = if mw > 0.0 { mw } else { d.w.max(0.0) };
    let bounds = SwipeRowBounds {
        row_width: row_w,
        leading_width: metrics.leading_w.min(row_w),
        trailing_width: metrics.trailing_w.min(row_w),
        leading_full_swipe: metrics.allow_lead_full && row_w > 0.0,
        trailing_full_swipe: metrics.allow_trail_full && row_w > 0.0,
    };
    let logical_dx = if row_rtl { -d.dx } else { d.dx };
    PreparedDrag { row_rtl, bounds, logical_dx, now: tx.clock() }
}

#[inline(never)]
fn finish_drag_end(
    slot: &LiveSwipeSlot,
    rest_x: f32,
    reduced: bool,
    committed: Option<SwipeSide>,
    commits: &SwipeCommitHandlers,
    state: StateAccess<'_>,
    tx: &mut Tx,
) {
    slot.drag_active.set(false);
    set_slot_offset(slot, rest_x, reduced);
    if let Some(side) = committed {
        let h = match side { SwipeSide::Leading => &commits.leading, SwipeSide::Trailing => &commits.trailing };
        if let Some(h) = h { h.call(state, tx); }
    }
}

#[inline]
fn context_menu_point(rect: [f32; 4]) -> [f32; 2] {
    [rect[0] + (rect[2] * 0.5).min(48.0), rect[1] + rect[3] * 0.5]
}

fn make_row_handlers<Id: Clone + PartialEq + 'static>(
    lens: SwipeLens<Id>,
    id: Id,
    slot: &Rc<LiveSwipeSlot>,
    metrics: SwipeMetrics,
    context_menu: bool,
    actions: (&[SwipeAction], &[SwipeAction]),
) -> SwipeRowHandlers {
    let close_lens = Rc::clone(&lens);
    let close_id = id.clone();
    let close_row = Some(TxHandler::from_erased(move |state: StateAccess<'_>, _| {
        if let Some(swipe) = close_lens(state) {
            drop(swipe.close_row(close_id.clone()));
        }
    }));

    let drag = if metrics.has_actions {
        let commits = SwipeCommitHandlers {
            leading: first_enabled_handler(actions.0),
            trailing: first_enabled_handler(actions.1),
        };
        let (drag_lens, drag_id, drag_slot) = (Rc::clone(&lens), id.clone(), Rc::clone(slot));
        Some(DragHandler::from_erased(move |mut state: StateAccess<'_>, d: &mut Drag, tx: &mut Tx| {
            // Touch-only swipe per settled design; pointer uses the context menu.
            if !d.touch() { tx.live_only(); return; }
            let prep = prepare_swipe_drag(d, &drag_slot, &metrics, tx);
            match d.phase {
                Phase::Down => {
                    let Some(swipe) = drag_lens(state) else { return };
                    let fx = swipe.step(SwipeEvent::DragStart { id: drag_id.clone(), bounds: prep.bounds, now: prep.now });
                    drag_slot.drag_active.set(true);
                    drag_slot.offset.snap([swipe.physical_offset_for(&drag_id, prep.row_rtl), 0.0]);
                    if fx.is_empty() { tx.live_only(); }
                }
                Phase::Move => {
                    let Some(swipe) = drag_lens(state) else { return };
                    if !swipe.is_dragging(&drag_id) { tx.live_only(); return; }
                    let ev = SwipeEvent::DragMove {
                        id: drag_id.clone(),
                        logical_dx: prep.logical_dx,
                        bounds: prep.bounds,
                        now: prep.now,
                    };
                    for eff in swipe.step(ev) {
                        if matches!(eff, SwipeEffect::FullSwipeArmed { .. }) {
                            tx.haptic(Haptic::Impact(ImpactStrength::Medium));
                        }
                    }
                    drag_slot.offset.snap([swipe.physical_offset_for(&drag_id, prep.row_rtl), 0.0]);
                    tx.live_only();
                }
                Phase::Up if d.cancelled() => {
                    let Some(swipe) = drag_lens(state) else { return };
                    drop(swipe.step(SwipeEvent::DragCancel { id: drag_id.clone() }));
                    drag_slot.drag_active.set(false);
                    set_slot_offset(&drag_slot, swipe.physical_offset_for(&drag_id, prep.row_rtl), metrics.reduced);
                }
                Phase::Up => {
                    let mut committed = None;
                    let rest_x = {
                        let Some(swipe) = drag_lens(state.reborrow()) else { return };
                        let ev = SwipeEvent::DragEnd {
                            id: drag_id.clone(),
                            logical_dx: prep.logical_dx,
                            bounds: prep.bounds,
                            now: prep.now,
                        };
                        for eff in swipe.step(ev) {
                            match eff {
                                SwipeEffect::FullSwipeArmed { .. } => tx.haptic(Haptic::Impact(ImpactStrength::Medium)),
                                SwipeEffect::Committed { side, .. } => committed = Some(side),
                                _ => {}
                            }
                        }
                        swipe.physical_offset_for(&drag_id, prep.row_rtl)
                    };
                    finish_drag_end(&drag_slot, rest_x, metrics.reduced, committed, &commits, state, tx);
                }
            }
        }))
    } else {
        None
    };

    let secondary_press = if context_menu {
        let (sec_lens, sec_id) = (Rc::clone(&lens), id.clone());
        Some(PointerHandler::from_erased(move |state: StateAccess<'_>, ev: PointerEvent, _| {
            let pt = ev.window();
            if let Some(swipe) = sec_lens(state) {
                drop(swipe.open_context_menu(sec_id.clone(), [pt.x, pt.y]));
            }
        }))
    } else {
        None
    };

    let key = if metrics.has_actions || context_menu {
        let key_slot = Rc::clone(slot);
        Some(KeyHandler::from_erased(move |state: StateAccess<'_>, ev: &KeyEvent, _| {
            if context_menu && is_context_menu_key(ev) {
                let pt = context_menu_point(key_slot.rect.get());
                if let Some(swipe) = lens(state) {
                    drop(swipe.open_context_menu(id.clone(), pt));
                }
                return true;
            }
            if ev.key == Key::Escape
                && ev.mods == rune::Mods::NONE
                && let Some(swipe) = lens(state)
                && swipe.is_open(&id)
            {
                drop(swipe.close_row(id.clone()));
                return true;
            }
            false
        }))
    } else {
        None
    };

    SwipeRowHandlers { close_row, drag, secondary_press, key }
}

#[inline(never)]
fn build_swipe_row(spec: SwipeRowSpec, slot: Rc<LiveSwipeSlot>, handlers: SwipeRowHandlers, k: &Kit) -> El {
    let metrics = spec.metrics;
    let anim: Anim = if metrics.reduced { Anim::INSTANT } else { spec.motion.unwrap_or(k.motion.control).into() };
    if let Some(x) = spec.rest_offset {
        slot.drag_active.set(false);
        set_slot_offset(&slot, x, metrics.reduced);
    }

    let mut root_el = el().key(spec.key.clone()).w_full().min_w(0.0).clip_soft(0.0);
    if let Some(role) = spec.role { root_el = root_el.role(role); }
    if let Some(label) = spec.label { root_el = root_el.label(label); }

    let layout_slot = Rc::clone(&slot);
    root_el = root_el.on_layout_any(move |rect, _| layout_slot.rect.set(rect));

    for action in spec.leading.iter().chain(spec.trailing.iter()).filter(|a| a.is_enabled()) {
        let wrapped = wrap_action_handler(action.handler.clone(), handlers.close_row.clone());
        root_el = root_el.a11y_action_handler(action.id.clone(), action.label.clone(), wrapped);
    }

    if !spec.leading.is_empty() {
        let opts = TrayOpts {
            row_key: &spec.key,
            name: "leading",
            width: metrics.action_w,
            pin_left: !metrics.rtl,
            visible: spec.open_side == Some(SwipeSide::Leading),
        };
        root_el = root_el.child(build_tray(k, opts, &spec.leading, handlers.close_row.as_ref()));
    }
    if !spec.trailing.is_empty() {
        let opts = TrayOpts {
            row_key: &spec.key,
            name: "trailing",
            width: metrics.action_w,
            pin_left: metrics.rtl,
            visible: spec.open_side == Some(SwipeSide::Trailing),
        };
        root_el = root_el.child(build_tray(k, opts, &spec.trailing, handlers.close_row.as_ref()));
    }

    let mut content = el()
        .key(swipe_content_key(&spec.key))
        .w_full()
        .min_w(0.0)
        .fill(spec.surface_fill.unwrap_or(k.c.bg_base))
        .live_offset(slot.offset.smooth_with(anim))
        .child(spec.child);

    if let Some(drag_handler) = handlers.drag {
        // `touch_drag_axis(true)` constrains direct-hit touch drags to horizontal while
        // `claims_drag_axis(true)` + `drag_threshold(f32::INFINITY)` claims horizontal touch
        // drags over pressable descendants without ever claiming mouse drags.
        content = content
            .touch_drag_axis(true)
            .claims_drag_axis(true)
            .drag_threshold(f32::INFINITY)
            .on_drag_handler(drag_handler);
    }
    if let Some(sec_handler) = handlers.secondary_press {
        content = content.on_secondary_press_local_handler(sec_handler);
    }
    if let Some(key_handler) = handlers.key {
        root_el = root_el.on_key_handler(key_handler);
    }

    root_el.child(content)
}

#[inline(never)]
fn wrap_action_handler(handler: Option<TxHandler>, close_row: Option<TxHandler>) -> TxHandler {
    TxHandler::from_erased(move |mut state: StateAccess<'_>, tx: &mut Tx| {
        if let Some(close) = &close_row { close.call(state.reborrow(), tx); }
        if let Some(h) = &handler { h.call(state, tx); }
    })
}

#[inline(never)]
fn build_tray(k: &Kit, opts: TrayOpts<'_>, actions: &[SwipeAction], close_row: Option<&TxHandler>) -> El {
    let mut tray = row().key(format!("{}-{}-tray", opts.row_key, opts.name)).h_full();
    tray = if opts.pin_left {
        tray.pin(Some(0.0), Some(0.0), None, Some(0.0))
    } else {
        tray.pin(None, Some(0.0), Some(0.0), Some(0.0))
    };
    for action in actions {
        let (bg, fg) = tone_colors(k, action.tone);
        let mut inner = col().center().gap(2.0).px(6.0);
        if let Some(ic) = action.icon {
            inner = inner.child(icon(ic, k.text_size(ACTION_ICON_SIZE)).color(fg).a11y_hidden());
        }
        inner = inner.child(text(action.label.clone()).font(k.ty.small_medium).color(fg).truncate());
        let mut btn = el()
            .key(swipe_action_key(opts.row_key, &action.id))
            .w(opts.width)
            .h_full()
            .center()
            .fill(bg)
            .role("button")
            .label(action.label.clone())
            .focusable(opts.visible && action.is_enabled())
            .disabled(action.disabled)
            .child(inner);
        if opts.visible && action.is_enabled() {
            btn = btn.on_press(wrap_action_handler(action.handler.clone(), close_row.cloned()));
        }
        tray = tray.child(btn);
    }
    if !opts.visible { tray = tray.a11y_hidden(); }
    tray
}

#[inline(never)]
fn finish_context_menu(
    mut menu: Menu,
    leading: Vec<MenuItem>,
    trailing: Vec<MenuItem>,
    k: &Kit,
    layer: &mut Vec<El>,
) {
    let has_both = !leading.is_empty() && !trailing.is_empty();
    for item in leading { menu = menu.item(item); }
    if has_both { menu = menu.separator(); }
    for item in trailing { menu = menu.item(item); }
    menu.build_overlay(k, layer);
}

/// Companion root-level helper mounting a styled [`Menu`] into `layer` whenever `state` holds an
/// open context-menu anchor (from secondary press, touch long-press, `ContextMenu`, or `Shift+F10`).
pub fn swipe_context_menu<Id, S>(
    key: impl Into<String>,
    state: &SwipeState<Id>,
    lens: impl for<'s> Fn(&'s mut S) -> &'s mut SwipeState<Id> + 'static,
    actions_for: impl FnOnce(&Id) -> SwipeActions,
    k: &Kit,
    layer: &mut Vec<El>,
) where
    Id: Clone + PartialEq + 'static,
    S: 'static,
{
    let Some(anchor) = state.context_menu() else { return };
    let actions = actions_for(&anchor.id);
    if actions.is_empty() { return; }
    let lens_rc: Rc<dyn for<'s> Fn(&'s mut S) -> &'s mut SwipeState<Id>> = Rc::new(lens);
    let close_lens = Rc::clone(&lens_rc);
    let menu = Menu::new(swipe_menu_key(&key.into()))
        .open(true)
        .at(anchor.point[0], anchor.point[1])
        .on_close(move |s: &mut S| drop(close_lens(s).close_context_menu()));
    let leading = actions.leading.into_iter().map(|act| act.into_menu_item(Rc::clone(&lens_rc))).collect();
    let trailing = actions.trailing.into_iter().map(|act| act.into_menu_item(Rc::clone(&lens_rc))).collect();
    finish_context_menu(menu, leading, trailing, k, layer);
}
