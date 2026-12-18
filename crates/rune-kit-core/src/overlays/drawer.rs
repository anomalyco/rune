//! Slide-over side [`Drawer`] overlay (`SwipeEdge::Left` / `SwipeEdge::Right`) with live
//! swipe-to-open from closed, live swipe-to-dismiss while open, and velocity-preserving spring
//! settle via `Live::set_with_velocity`.
//!
//! Pure state lives in [`DrawerState`] (re-exported from `rune-headless`). Attach
//! [`Drawer::attach_edge_swipe`] to a custom app shell root element for touch edge-swipe-to-open
//! (`El::on_edge_drag` by default, with optional pointer edge-drag via
//! [`Drawer::pointer_edge_drag`]), then call [`Drawer::build`] to mount the drawer into your
//! overlay layer.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune::{
    Anim, Cx, Drag, DragHandler, El, FlingRule, Live, Phase, ScrollSpec, Spring, StateAccess, SwipeEdge, Transition,
    Tx, TxHandler, col, el, row, text,
};

pub use rune_headless::drawer::{
    DrawerConfig, DrawerEffect, DrawerEvent, DrawerPhase, DrawerState, drawer_edge_strip_key, drawer_key,
    drawer_layer_key,
};

use crate::{ControlSize, IconButton, IconButtonVariant, Kit, nonblank};

const DEFAULT_PADDING: f32 = 16.0;
const KEPT_DRAWERS: usize = 64;

type DrawerLens = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut DrawerState>>;

struct LiveDrawer {
    offset: Live<[f32; 2]>,
    scrim_opacity: Live<f32>,
    drag_active: Cell<bool>,
    last_commit: Cell<u64>,
}

impl LiveDrawer {
    fn new(commit: u64) -> Self {
        Self {
            offset: Live::new([0.0, 0.0]),
            scrim_opacity: Live::new(0.0),
            drag_active: Cell::new(false),
            last_commit: Cell::new(commit),
        }
    }

    fn snap(&self, x: f32, scrim: f32) {
        self.offset.snap([x, 0.0]);
        self.scrim_opacity.snap(scrim);
    }

    fn set_with_velocity(&self, reduced: bool, x: f32, scrim: f32, vx: f32) {
        if reduced {
            self.snap(x, scrim);
            return;
        }
        if vx.is_finite() && vx.abs() > 1e-2 {
            self.offset.set_with_velocity([x, 0.0], [vx, 0.0]);
        } else {
            self.offset.set([x, 0.0]);
        }
        self.scrim_opacity.set(scrim);
    }
}

#[derive(Default)]
struct DrawerMap(HashMap<String, Rc<LiveDrawer>>);

fn rest_drawer_map(map: &mut DrawerMap, commit_gen: u64) {
    map.0.retain(|_, v| (commit_gen > 0 && v.last_commit.get() == commit_gen) || v.drag_active.get());
    if map.0.is_empty() {
        map.0.shrink_to_fit();
    } else {
        let cap = map.0.len().saturating_mul(2).max(8);
        if map.0.capacity() > crate::budget::hash_usable_cap(cap) {
            map.0.shrink_to(cap);
        }
    }
}

fn drawer_map() -> Rc<RefCell<DrawerMap>> {
    rune::runtime_slot(DrawerMap::default, Some(rest_drawer_map))
}

fn live_slot(key: &str) -> Rc<LiveDrawer> {
    let commit = rune::runtime_commit_generation();
    let slot = drawer_map();
    let mut guard = slot.borrow_mut();
    let map = &mut guard.0;
    if let Some(hit) = map.get(key) {
        hit.last_commit.set(commit);
        return Rc::clone(hit);
    }
    if map.len() >= KEPT_DRAWERS {
        map.retain(|_, v| Rc::strong_count(v) > 1 || v.drag_active.get());
        if map.len() >= KEPT_DRAWERS {
            map.retain(|_, v| v.drag_active.get());
        }
    }
    let created = Rc::new(LiveDrawer::new(commit));
    map.insert(key.to_owned(), Rc::clone(&created));
    created
}

/// Slide-over side drawer builder.
pub struct Drawer {
    key: String,
    state: DrawerState,
    edge: Option<SwipeEdge>,
    width: Option<f32>,
    max_fraction: Option<f32>,
    edge_width: Option<f32>,
    dismissible: Option<bool>,
    outside_dismiss: bool,
    fling: Option<FlingRule>,
    pointer_edge_drag: bool,
    padding: f32,
    title: Option<String>,
    label: Option<String>,
    close_button: bool,
    close_label: Option<String>,
    body: Vec<El>,
    footer: Option<El>,
    motion: Option<Spring>,
    reduced_motion: bool,
    focus_return: Option<String>,
    lens: Option<DrawerLens>,
    on_open: Option<TxHandler>,
    on_close: Option<TxHandler>,
}

impl Drawer {
    pub fn new(key: impl Into<String>, state: &DrawerState) -> Self {
        Self {
            key: key.into(),
            state: state.clone(),
            edge: None,
            width: None,
            max_fraction: None,
            edge_width: None,
            dismissible: None,
            outside_dismiss: true,
            fling: None,
            pointer_edge_drag: false,
            padding: DEFAULT_PADDING,
            title: None,
            label: None,
            close_button: false,
            close_label: None,
            body: Vec::new(),
            footer: None,
            motion: None,
            reduced_motion: false,
            focus_return: None,
            lens: None,
            on_open: None,
            on_close: None,
        }
    }

    pub fn edge(mut self, edge: SwipeEdge) -> Self {
        self.edge = Some(edge);
        self
    }
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }
    pub fn max_fraction(mut self, frac: f32) -> Self {
        self.max_fraction = Some(frac);
        self
    }
    pub fn edge_width(mut self, width: f32) -> Self {
        self.edge_width = Some(width);
        self
    }
    pub fn dismissible(mut self, dismissible: bool) -> Self {
        self.dismissible = Some(dismissible);
        self
    }
    pub fn outside_dismiss(mut self, enabled: bool) -> Self {
        self.outside_dismiss = enabled;
        self
    }
    pub fn fling(mut self, rule: FlingRule) -> Self {
        self.fling = Some(rule);
        self
    }
    /// Opts into a transparent pointer (mouse/pen) edge-drag strip in addition to touch
    /// `El::on_edge_drag` when attaching via [`Self::attach_edge_swipe`]. Defaults to `false`.
    pub fn pointer_edge_drag(mut self, enabled: bool) -> Self {
        self.pointer_edge_drag = enabled;
        self
    }
    pub fn padding(mut self, padding: f32) -> Self {
        if padding.is_finite() {
            self.padding = padding.max(0.0);
        }
        self
    }
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = nonblank(title);
        self
    }
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }
    pub fn close_button(mut self, shown: bool) -> Self {
        self.close_button = shown;
        self
    }
    pub fn close_label(mut self, label: impl Into<String>) -> Self {
        self.close_label = nonblank(label);
        self
    }
    pub fn child(mut self, child: El) -> Self {
        self.body.push(child);
        self
    }
    pub fn children(mut self, children: impl IntoIterator<Item = El>) -> Self {
        self.body.extend(children);
        self
    }
    pub fn footer(mut self, footer: El) -> Self {
        self.footer = Some(footer);
        self
    }
    pub fn motion(mut self, spring: Spring) -> Self {
        self.motion = Some(spring);
        self
    }
    pub fn reduced_motion(mut self, reduced: bool) -> Self {
        self.reduced_motion = reduced;
        self
    }
    pub fn focus_return(mut self, key: impl Into<String>) -> Self {
        self.focus_return = nonblank(key);
        self
    }

    pub fn bind<S: 'static>(mut self, lens: impl for<'s> Fn(&'s mut S) -> &'s mut DrawerState + 'static) -> Self {
        self.lens = Some(Rc::new(move |state: StateAccess<'_>| state.cast::<S>().map(|s| lens(s))));
        self
    }

    pub fn on_open<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_open_tx(move |s: &mut S, _| f(s))
    }
    pub fn on_open_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_open = Some(TxHandler::try_new(f));
        self
    }
    pub fn on_close<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_close_tx(move |s: &mut S, _| f(s))
    }
    pub fn on_close_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_close = Some(TxHandler::try_new(f));
        self
    }

    fn effective_config(&self) -> DrawerConfig {
        let mut cfg = *self.state.config();
        if let Some(edge) = self.edge {
            cfg.edge = edge;
        }
        if let Some(width) = self.width {
            cfg.width = width;
        }
        if let Some(frac) = self.max_fraction {
            cfg.max_fraction = frac;
        }
        if let Some(ew) = self.edge_width {
            cfg.edge_width = ew;
        }
        if let Some(d) = self.dismissible {
            cfg.dismissible = d;
        }
        if let Some(f) = self.fling {
            cfg.fling = f;
        }
        cfg
    }

    fn make_drag_handler(
        &self,
        opening: bool,
        cfg: DrawerConfig,
        panel_w: f32,
        reduced: bool,
        slot: &Rc<LiveDrawer>,
    ) -> Option<DragHandler> {
        let (lens, on_open, on_close, slot) =
            (self.lens.clone()?, self.on_open.clone(), self.on_close.clone(), Rc::clone(slot));
        Some(DragHandler::from_erased(move |mut state: StateAccess<'_>, d: &mut Drag, tx: &mut Tx| {
            let now = tx.clock();
            match d.phase {
                Phase::Down => {
                    let Some(drawer) = lens(state) else { return };
                    if opening && drawer.is_open() {
                        return;
                    }
                    if !opening && !drawer.is_open() {
                        return;
                    }
                    drawer.set_config(cfg);
                    drop(drawer.step(DrawerEvent::DragStart { opening, now }));
                    slot.drag_active.set(true);
                    slot.snap(drawer.visual_offset_x(panel_w), drawer.scrim_opacity());
                    // When opening from closed, let one view rebuild mount the drawer into `layer`.
                    if !opening {
                        tx.live_only();
                    }
                }
                Phase::Move => {
                    let Some(drawer) = lens(state) else { return };
                    if !drawer.is_dragging() {
                        tx.live_only();
                        return;
                    }
                    drop(drawer.step(DrawerEvent::DragMove { dx: d.dx, panel_width: panel_w, now }));
                    slot.snap(drawer.visual_offset_x(panel_w), drawer.scrim_opacity());
                    tx.live_only();
                }
                Phase::Up if d.cancelled() => {
                    let (target_x, target_scrim) = {
                        let Some(drawer) = lens(state) else { return };
                        drop(drawer.step(DrawerEvent::DragCancel));
                        let x = if drawer.is_open() { 0.0 } else { drawer.closed_offset_x(panel_w) };
                        (x, if drawer.is_open() { 1.0 } else { 0.0 })
                    };
                    slot.drag_active.set(false);
                    slot.set_with_velocity(reduced, target_x, target_scrim, 0.0);
                }
                Phase::Up => {
                    let raw_vx = d.velocity()[0];
                    let vel_opt = (raw_vx.is_finite() && raw_vx.abs() > 1e-2).then_some(raw_vx);
                    let (mut opened, mut dismissed) = (false, false);
                    let (target_x, target_scrim, release_vx) = {
                        let Some(drawer) = lens(state.reborrow()) else { return };
                        for eff in drawer.step(DrawerEvent::DragEnd {
                            dx: d.dx,
                            panel_width: panel_w,
                            now,
                            velocity_x: vel_opt,
                        }) {
                            match eff {
                                DrawerEffect::Opened => opened = true,
                                DrawerEffect::Dismissed => dismissed = true,
                                DrawerEffect::SnappedOpen | DrawerEffect::SnappedClosed => {}
                            }
                        }
                        let x = if drawer.is_open() { 0.0 } else { drawer.closed_offset_x(panel_w) };
                        (x, if drawer.is_open() { 1.0 } else { 0.0 }, drawer.last_release_velocity())
                    };
                    slot.drag_active.set(false);
                    slot.set_with_velocity(reduced, target_x, target_scrim, release_vx);
                    if opened && let Some(cb) = &on_open {
                        cb.call(state, tx);
                    } else if dismissed && let Some(cb) = &on_close {
                        cb.call(state, tx);
                    }
                }
            }
        }))
    }

    /// Attaches edge-swipe-to-open onto `root` (touch `El::on_edge_drag` by default, plus an
    /// optional pointer edge strip when [`Self::pointer_edge_drag`] is enabled). Keeps the handler
    /// mounted while `Closed` and `DraggingOpen` so in-flight open swipes are never cancelled.
    pub fn attach_edge_swipe<S: 'static>(&self, mut root: El, cx: &Cx<S>) -> El {
        if self.state.is_open() {
            return root;
        }
        let cfg = self.effective_config();
        let panel_w = cfg.panel_width(cx.window_size().0);
        let reduced = self.reduced_motion || self.state.reduced_motion() || cx.is_reduced_motion();
        let slot = live_slot(&self.key);
        let Some(handler) = self.make_drag_handler(true, cfg, panel_w, reduced, &slot) else {
            return root;
        };
        let edge = cfg.effective_edge();
        let edge_w = cfg.sanitized_edge_width();
        root = root.on_edge_drag_handler(edge, edge_w, handler.clone());
        if self.pointer_edge_drag {
            let strip = match edge {
                SwipeEdge::Right => el().pin(None, Some(0.0), Some(0.0), Some(0.0)),
                _ => el().pin(Some(0.0), Some(0.0), None, Some(0.0)),
            }
            .key(drawer_edge_strip_key(&self.key))
            .w(edge_w)
            .h_full()
            .unmirrored()
            .claims_drag_axis(true)
            .on_drag_handler(handler);
            root = root.child(strip);
        }
        root
    }

    /// Mounts the drawer into `layer` while open or being swiped open.
    pub fn build<S: 'static>(self, k: &Kit, cx: &Cx<S>, layer: &mut Vec<El>) {
        let cfg = self.effective_config();
        let edge = cfg.effective_edge();
        let (vw, _) = cx.window_size();
        let safe = cx.safe_area();
        let panel_w = cfg.panel_width(vw);
        let reduced = self.reduced_motion || self.state.reduced_motion() || cx.is_reduced_motion();
        let slot = live_slot(&self.key);
        let closed_x = self.state.closed_offset_x(panel_w);

        if !self.state.is_visible() {
            if slot.drag_active.replace(false)
                || reduced
                || slot.offset.get() != [closed_x, 0.0]
                || slot.scrim_opacity.get() != 0.0
            {
                slot.snap(closed_x, 0.0);
            }
            return;
        }

        if !self.state.is_dragging()
            && (slot.drag_active.replace(false)
                || reduced
                || slot.offset.get() != [0.0, 0.0]
                || slot.scrim_opacity.get() != 1.0)
        {
            slot.set_with_velocity(reduced, 0.0, 1.0, 0.0);
        }

        let anim: Anim = if reduced { Anim::INSTANT } else { self.motion.unwrap_or(k.motion.disclosure).into() };
        let dismiss_handler = if cfg.dismissible && self.state.is_open() {
            self.make_drag_handler(false, cfg, panel_w, reduced, &slot)
        } else {
            None
        };
        let close_handler = if cfg.dismissible && self.state.is_open() {
            let (lens, on_close, slot_c) = (self.lens.clone(), self.on_close.clone(), Rc::clone(&slot));
            (lens.is_some() || on_close.is_some()).then(|| {
                TxHandler::from_erased(move |mut state: StateAccess<'_>, tx: &mut Tx| {
                    let mut notify = true;
                    if let Some(l) = &lens
                        && let Some(d) = l(state.reborrow())
                    {
                        notify = d.close().into_iter().any(|e| matches!(e, DrawerEffect::Dismissed));
                    }
                    slot_c.drag_active.set(false);
                    slot_c.set_with_velocity(reduced, closed_x, 0.0, 0.0);
                    if notify && let Some(cb) = &on_close {
                        cb.call(state, tx);
                    }
                })
            })
        } else {
            None
        };

        let is_right = matches!(edge, SwipeEdge::Right);
        let pad_left = self.padding + if is_right { 0.0 } else { safe[3].max(0.0) };
        let pad_right = self.padding + if is_right { safe[1].max(0.0) } else { 0.0 };
        let pad_top = self.padding + safe[0].max(0.0);
        let pad_bottom = self.padding + safe[2].max(0.0);
        let border =
            if is_right { [0.0, 0.0, 0.0, k.divider_thickness()] } else { [0.0, k.divider_thickness(), 0.0, 0.0] };

        let mut panel = col()
            .w(panel_w)
            .h_full()
            .min_w(0.0)
            .fill(k.c.layer_01)
            .border_sides(border, k.c.border_base)
            .child(crate::headless::dialog_focus_shield());

        if self.title.is_some() || (self.close_button && close_handler.is_some()) {
            let mut header =
                row().key("header").w_full().pl(pad_left).pr(pad_right).pt(pad_top).pb(8.0).gap(8.0).items_center();
            if let Some(t) = &self.title {
                header = header.child(
                    text(t.clone()).font(k.ty.ui_medium.lh(k.text_size(20.0))).color(k.c.text_base).grow(1.0).shrink(),
                );
            }
            if self.close_button
                && let Some(close) = close_handler.clone()
            {
                let lbl = self.close_label.clone().unwrap_or_else(|| rune::labels::label(rune::Label::Close));
                header = header.child(
                    IconButton::new(k.glyph.close)
                        .variant(IconButtonVariant::Ghost)
                        .control_size(ControlSize::Regular)
                        .label(lbl)
                        .build(k)
                        .key("close")
                        .on_press(close),
                );
            }
            panel = panel.child(header);
        }

        let body_pt =
            if self.title.is_some() || (self.close_button && close_handler.is_some()) { 4.0 } else { pad_top };
        panel = panel.child(
            col()
                .key("body")
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .pl(pad_left)
                .pr(pad_right)
                .pt(body_pt)
                .pb(if self.footer.is_some() { self.padding } else { pad_bottom })
                .children(self.body),
        );
        if let Some(footer) = self.footer {
            panel = panel.child(
                row()
                    .key("footer")
                    .w_full()
                    .pl(pad_left)
                    .pr(pad_right)
                    .pt(12.0)
                    .pb(pad_bottom)
                    .border_sides([k.divider_thickness(), 0.0, 0.0, 0.0], k.c.border_base)
                    .child(footer),
            );
        }

        let mut drawer_el = k
            .elevate(panel, &k.elevation.overlay)
            .key(drawer_key(&self.key))
            .role("dialog")
            .unmirrored()
            .live_offset(slot.offset.smooth_with(anim));
        drawer_el = if is_right {
            drawer_el.pin(None, Some(0.0), Some(0.0), Some(0.0))
        } else {
            drawer_el.pin(Some(0.0), Some(0.0), None, Some(0.0))
        };
        if let Some(name) = self.title.or(self.label) {
            drawer_el = drawer_el.label(name);
        }
        if let Some(ret) = self.focus_return {
            drawer_el = drawer_el.focus_return(ret);
        }
        if let Some(drag) = dismiss_handler {
            drawer_el = drawer_el.touch_drag_axis(true).claims_drag_axis(true).on_drag_handler(drag);
        }
        drawer_el = if reduced {
            drawer_el.transition(Transition::none()).instant_changes()
        } else {
            drawer_el.transition(Transition::offset(closed_x, 0.0)).transition_motion(anim, anim)
        };
        if self.state.is_open() {
            drawer_el = match (close_handler, cfg.dismissible) {
                (Some(close), true) => drawer_el.modal_handler(self.outside_dismiss, close),
                _ => drawer_el.modal_trap(),
            };
        }

        let mut backdrop = el()
            .key(rune_headless::scrim_key(&self.key))
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(k.c.scrim)
            .live_opacity(slot.scrim_opacity.smooth_with(anim))
            .a11y_hidden();
        backdrop = if reduced {
            backdrop.transition(Transition::none())
        } else {
            backdrop.transition(Transition::opacity()).transition_motion(anim, anim)
        };
        layer.push(backdrop);
        layer.push(
            el().key(drawer_layer_key(&self.key)).absolute(0.0, 0.0).w_full().h_full().clip_soft(0.0).child(drawer_el),
        );
    }
}
