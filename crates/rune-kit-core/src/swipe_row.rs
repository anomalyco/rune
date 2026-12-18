//! Standalone [`SwipeRow`] wrapper for touch-driven leading/trailing swipe actions on rows
//! (including rows inside `El::virtual_rows`), paired with [`swipe_context_menu`] for mounting
//! the exact same action list into a root overlay layer for pointer and keyboard users.
//!
//! Designed with `@aakshintala` in `anomalyco/rune#4048`.

use std::any::Any;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use rune::{
    Anim, Color, Cx, Direction, Drag, DragHandler, El, Haptic, Icon, ImpactStrength, Key, KeyEvent,
    KeyHandler, Live, Phase, PointerEvent, PointerHandler, Spring, StateAccess, Tx, TxHandler, col,
    el, icon, row, text,
};

pub use rune_headless::swipe_row::{
    DEFAULT_ACTION_WIDTH, DEFAULT_FLICK_COMMIT_MIN_DISTANCE, DEFAULT_FULL_SWIPE_FRACTION,
    DEFAULT_FULL_SWIPE_HYSTERESIS, DEFAULT_OVERSWIPE_LIMIT, DEFAULT_REVEAL_THRESHOLD,
    DEFAULT_SWIPE_VELOCITY, SwipeConfig, SwipeContextMenu, SwipeEffect, SwipeEvent, SwipePhase,
    SwipeRowBounds, SwipeSide, SwipeState, swipe_action_key, swipe_content_key, swipe_menu_key,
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
        let mut item = MenuItem::new(self.label)
            .key(self.id)
            .danger(self.tone == SwipeActionTone::Danger)
            .disabled(self.disabled);
        if let Some(ic) = self.icon { item = item.icon(ic); }
        if let Some(sc) = self.shortcut { item = item.shortcut(sc); }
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
struct SwipeSlotMap(HashMap<String, Rc<LiveSwipeSlot>>);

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
        let rtl = self.direction == Direction::Rtl;
        let reduced = self.reduced_motion || self.state.reduced_motion();
        let cfg = *self.state.config();
        let raw_w = self.action_width.unwrap_or(cfg.action_width);
        let action_w = if raw_w.is_finite() && raw_w > 0.0 { raw_w } else { DEFAULT_ACTION_WIDTH };
        let leading_w = self.leading.len() as f32 * action_w;
        let trailing_w = self.trailing.len() as f32 * action_w;
        let allow_lead_full = self.leading_full_swipe.unwrap_or(cfg.leading_full_swipe) && first_is_enabled(&self.leading);
        let allow_trail_full = self.trailing_full_swipe.unwrap_or(cfg.trailing_full_swipe) && first_is_enabled(&self.trailing);
        let has_actions = !self.leading.is_empty() || !self.trailing.is_empty();
        let open_side = self.state.open_row().filter(|(id, _)| *id == &self.id).map(|(_, s)| s);
        let anim: Anim = if reduced { Anim::INSTANT } else { self.motion.unwrap_or(k.motion.control).into() };
        let slot = live_slot(&self.key);

        if !self.state.is_dragging(&self.id) {
            slot.drag_active.set(false);
            let x = self.state.physical_offset_for(&self.id, rtl);
            if reduced { slot.offset.snap([x, 0.0]); } else { slot.offset.set([x, 0.0]); }
        }

        let leading_commit = first_enabled_handler(&self.leading);
        let trailing_commit = first_enabled_handler(&self.trailing);
        let mut root_el = el().key(self.key.clone()).w_full().min_w(0.0).clip_soft(0.0);
        if let Some(role) = self.role { root_el = root_el.role(role); }
        if let Some(label) = self.label { root_el = root_el.label(label); }

        let layout_slot = Rc::clone(&slot);
        root_el = root_el.on_layout_any(move |rect, _| layout_slot.rect.set(rect));

        for action in self.leading.iter().chain(self.trailing.iter()).filter(|a| a.is_enabled()) {
            let wrapped = wrap_action_handler(action.handler.clone(), self.lens.clone(), self.id.clone());
            root_el = root_el.a11y_action_handler(action.id.clone(), action.label.clone(), wrapped);
        }

        if !self.leading.is_empty() {
            root_el = root_el.child(build_tray(
                k, &self.key, "leading", &self.leading, action_w, !rtl,
                open_side == Some(SwipeSide::Leading), self.lens.clone(), self.id.clone(),
            ));
        }
        if !self.trailing.is_empty() {
            root_el = root_el.child(build_tray(
                k, &self.key, "trailing", &self.trailing, action_w, rtl,
                open_side == Some(SwipeSide::Trailing), self.lens.clone(), self.id.clone(),
            ));
        }

        let mut content = el()
            .key(swipe_content_key(&self.key))
            .w_full()
            .min_w(0.0)
            .fill(self.surface_fill.unwrap_or(k.c.bg_base))
            .live_offset(slot.offset.smooth_with(anim))
            .child(self.child);

        if let Some(lens) = &self.lens {
            if has_actions {
                let (drag_lens, drag_id, drag_slot) = (Rc::clone(lens), self.id.clone(), Rc::clone(&slot));
                let drag_handler = DragHandler::from_erased(move |mut state: StateAccess<'_>, d: &mut Drag, tx: &mut Tx| {
                    // Touch-only swipe per settled design; pointer uses the context menu.
                    if !d.touch() { tx.live_only(); return; }
                    let row_rtl = rtl || d.direction() == Direction::Rtl;
                    let mw = drag_slot.rect.get()[2];
                    let row_w = if mw > 0.0 { mw } else { d.w.max(0.0) };
                    let bounds = SwipeRowBounds {
                        row_width: row_w,
                        leading_width: leading_w.min(row_w),
                        trailing_width: trailing_w.min(row_w),
                        leading_full_swipe: allow_lead_full && row_w > 0.0,
                        trailing_full_swipe: allow_trail_full && row_w > 0.0,
                    };
                    let logical_dx = if row_rtl { -d.dx } else { d.dx };
                    let now = if d.time().is_finite() { d.time() } else { tx.clock() };
                    match d.phase {
                        Phase::Down => {
                            let Some(swipe) = drag_lens(state) else { return };
                            let fx = swipe.step(SwipeEvent::DragStart { id: drag_id.clone(), bounds, now });
                            drag_slot.drag_active.set(true);
                            drag_slot.offset.snap([swipe.physical_offset_for(&drag_id, row_rtl), 0.0]);
                            if fx.is_empty() { tx.live_only(); }
                        }
                        Phase::Move => {
                            let Some(swipe) = drag_lens(state) else { return };
                            if !swipe.is_dragging(&drag_id) { tx.live_only(); return; }
                            for eff in swipe.step(SwipeEvent::DragMove { id: drag_id.clone(), logical_dx, bounds, now }) {
                                if matches!(eff, SwipeEffect::FullSwipeArmed { .. }) {
                                    tx.haptic(Haptic::Impact(ImpactStrength::Medium));
                                }
                            }
                            drag_slot.offset.snap([swipe.physical_offset_for(&drag_id, row_rtl), 0.0]);
                            tx.live_only();
                        }
                        Phase::Up if d.cancelled() => {
                            let Some(swipe) = drag_lens(state) else { return };
                            drop(swipe.step(SwipeEvent::DragCancel { id: drag_id.clone() }));
                            drag_slot.drag_active.set(false);
                            let x = swipe.physical_offset_for(&drag_id, row_rtl);
                            if reduced { drag_slot.offset.snap([x, 0.0]); } else { drag_slot.offset.set([x, 0.0]); }
                        }
                        Phase::Up => {
                            let mut committed = None;
                            let rest_x = {
                                let Some(swipe) = drag_lens(state.reborrow()) else { return };
                                for eff in swipe.step(SwipeEvent::DragEnd { id: drag_id.clone(), logical_dx, bounds, now }) {
                                    match eff {
                                        SwipeEffect::FullSwipeArmed { .. } => tx.haptic(Haptic::Impact(ImpactStrength::Medium)),
                                        SwipeEffect::Committed { side, .. } => committed = Some(side),
                                        _ => {}
                                    }
                                }
                                swipe.physical_offset_for(&drag_id, row_rtl)
                            };
                            drag_slot.drag_active.set(false);
                            if reduced { drag_slot.offset.snap([rest_x, 0.0]); } else { drag_slot.offset.set([rest_x, 0.0]); }
                            if let Some(side) = committed {
                                let h = match side { SwipeSide::Leading => &leading_commit, SwipeSide::Trailing => &trailing_commit };
                                if let Some(h) = h { h.call(state, tx); }
                            }
                        }
                    }
                });

                // `touch_drag_axis(true)` constrains direct-hit touch drags to horizontal while
                // `claims_drag_axis(true)` + `drag_threshold(f32::INFINITY)` claims horizontal touch
                // drags over pressable descendants without ever claiming mouse drags.
                content = content
                    .touch_drag_axis(true)
                    .claims_drag_axis(true)
                    .drag_threshold(f32::INFINITY)
                    .on_drag_handler(drag_handler);
            }

            let context_menu = self.context_menu;
            if context_menu {
                let (sec_lens, sec_id) = (Rc::clone(lens), self.id.clone());
                content = content.on_secondary_press_local_handler(PointerHandler::from_erased(
                    move |state: StateAccess<'_>, ev: PointerEvent, _| {
                        let pt = ev.window();
                        if let Some(swipe) = sec_lens(state) {
                            drop(swipe.open_context_menu(sec_id.clone(), [pt.x, pt.y]));
                        }
                    },
                ));
            }
            if has_actions || context_menu {
                let (key_lens, key_id, key_slot) = (Rc::clone(lens), self.id.clone(), Rc::clone(&slot));
                root_el = root_el.on_key_handler(KeyHandler::from_erased(
                    move |state: StateAccess<'_>, ev: &KeyEvent, _| {
                        if context_menu && is_context_menu_key(ev) {
                            let r = key_slot.rect.get();
                            let pt = [r[0] + (r[2] * 0.5).min(48.0), r[1] + r[3] * 0.5];
                            if let Some(swipe) = key_lens(state) {
                                drop(swipe.open_context_menu(key_id.clone(), pt));
                            }
                            return true;
                        }
                        if ev.key == Key::Escape
                            && ev.mods == rune::Mods::NONE
                            && let Some(swipe) = key_lens(state)
                            && swipe.is_open(&key_id)
                        {
                            drop(swipe.close_row(key_id.clone()));
                            return true;
                        }
                        false
                    },
                ));
            }
        }

        root_el.child(content)
    }
}

fn wrap_action_handler<Id: Clone + PartialEq + 'static>(
    handler: Option<TxHandler>,
    lens: Option<SwipeLens<Id>>,
    id: Id,
) -> TxHandler {
    TxHandler::from_erased(move |mut state: StateAccess<'_>, tx: &mut Tx| {
        if let Some(l) = &lens && let Some(swipe) = l(state.reborrow()) {
            drop(swipe.close_row(id.clone()));
        }
        if let Some(h) = &handler { h.call(state, tx); }
    })
}

#[allow(clippy::too_many_arguments)]
fn build_tray<Id: Clone + PartialEq + 'static>(
    k: &Kit,
    row_key: &str,
    name: &str,
    actions: &[SwipeAction],
    width: f32,
    pin_left: bool,
    visible: bool,
    lens: Option<SwipeLens<Id>>,
    id: Id,
) -> El {
    let mut tray = row().key(format!("{row_key}-{name}-tray")).h_full();
    tray = if pin_left {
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
            .key(swipe_action_key(row_key, &action.id))
            .w(width)
            .h_full()
            .center()
            .fill(bg)
            .role("button")
            .label(action.label.clone())
            .focusable(visible && action.is_enabled())
            .disabled(action.disabled)
            .child(inner);
        if visible && action.is_enabled() {
            btn = btn.on_press(wrap_action_handler(action.handler.clone(), lens.clone(), id.clone()));
        }
        tray = tray.child(btn);
    }
    if !visible { tray = tray.a11y_hidden(); }
    tray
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
    let has_both = !actions.leading.is_empty() && !actions.trailing.is_empty();
    let mut menu = Menu::new(swipe_menu_key(&key.into()))
        .open(true)
        .at(anchor.point[0], anchor.point[1])
        .on_close(move |s: &mut S| drop(close_lens(s).close_context_menu()));
    for act in actions.leading { menu = menu.item(act.into_menu_item(Rc::clone(&lens_rc))); }
    if has_both { menu = menu.separator(); }
    for act in actions.trailing { menu = menu.item(act.into_menu_item(Rc::clone(&lens_rc))); }
    menu.build_overlay(k, layer);
}