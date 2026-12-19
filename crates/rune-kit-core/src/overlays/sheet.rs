//! Bottom [`Sheet`] overlay with medium and large detents, draggable grabber, drag-to-dismiss,
//! keyboard-inset and safe-area awareness, fading scrim, and explicit desktop-width presentation
//! defaulting to [`SheetDesktopPresentation::Dialog`].
//!
//! Designed with `@aakshintala` in `anomalyco/rune#4048`: pure detent/drag state lives in
//! [`SheetState`] (re-exported from `rune-headless`), while [`Sheet`] reads viewport size, safe
//! area, keyboard inset, and Reduce Motion from `&Cx<S>`.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::{
    Anim, Cursor, Cx, Drag, DragHandler, El, Haptic, ImpactStrength, Live, Phase, ScrollSpec,
    Spring, StateAccess, TextStyle, Transition, Tx, TxHandler, col, el, row, text,
};
use rune_core::FxHashMap;

pub use rune_headless::sheet::{
    SheetConfig, SheetDesktopPresentation, SheetDetent, SheetEffect, SheetEvent, SheetLayout,
    SheetMetrics, SheetPhase, SheetPresentation, SheetState, sheet_grabber_key, sheet_key,
    sheet_layer_key,
};

use super::overlay::{Placement, anchor_trigger, trigger_key};
use crate::{ControlSize, IconButton, IconButtonVariant, Kit, Popover, nonblank};

#[cfg(test)]
#[path = "sheet_tests.rs"]
mod tests;

const DEFAULT_DIALOG_WIDTH: f32 = 480.0;
const DEFAULT_PADDING: f32 = 16.0;
const DEFAULT_POPOVER_PADDING: f32 = 12.0;
const GRABBER_PILL_W: f32 = 36.0;
const GRABBER_PILL_H: f32 = 4.0;
const GRABBER_HIT_H: f32 = 24.0;
const MIN_SHEET_CORNER_RADIUS: f32 = 16.0;
const APRON_EXTRA_H: f32 = 72.0;
const KEPT_SHEETS: usize = 64;
const DEFAULT_GRABBER_LABEL: &str = "Resize sheet";

type SheetLens = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut SheetState>>;
type AnySheetLens = Rc<dyn for<'a> Fn(&'a mut dyn Any) -> Option<&'a mut SheetState>>;
type AnyTxFn = Rc<dyn Fn(&mut dyn Any, &mut Tx)>;
type DetentCallback = Rc<dyn Fn(StateAccess<'_>, SheetDetent, &mut Tx)>;

struct LiveSheet {
    offset: Live<[f32; 2]>,
    scrim_opacity: Live<f32>,
    drag_active: Cell<bool>,
    last_commit: Cell<u64>,
}

impl LiveSheet {
    fn new(commit: u64) -> Self {
        Self { offset: Live::new([0.0, 0.0]), scrim_opacity: Live::new(1.0), drag_active: Cell::new(false), last_commit: Cell::new(commit) }
    }
    fn snap_rest(&self) {
        self.offset.snap([0.0, 0.0]);
        self.scrim_opacity.snap(1.0);
    }
    fn set_rest_with_velocity(&self, reduced: bool, vy: f32) {
        if reduced { self.snap_rest(); return; }
        if vy.is_finite() && vy.abs() > 1e-2 { self.offset.set_with_velocity([0.0, 0.0], [0.0, vy]); } else { self.offset.set([0.0, 0.0]); }
        self.scrim_opacity.set(1.0);
    }
    fn set_rest(&self, reduced: bool) { self.set_rest_with_velocity(reduced, 0.0); }
}

#[derive(Default)]
struct SheetMap(FxHashMap<String, Rc<LiveSheet>>);

fn rest_sheet_map(map: &mut SheetMap, commit_gen: u64) {
    map.0.retain(|_, v| (commit_gen > 0 && v.last_commit.get() == commit_gen) || v.drag_active.get());
    if map.0.is_empty() {
        map.0.shrink_to_fit();
    } else {
        let cap = map.0.len().saturating_mul(2).max(8);
        if map.0.capacity() > crate::budget::hash_usable_cap(cap) { map.0.shrink_to(cap); }
    }
}

fn sheet_map() -> Rc<RefCell<SheetMap>> {
    rune::runtime_slot(SheetMap::default, Some(rest_sheet_map))
}

fn live_slot(key: &str) -> Rc<LiveSheet> {
    let commit = rune::runtime_commit_generation();
    let slot = sheet_map();
    let mut guard = slot.borrow_mut();
    let map = &mut guard.0;
    // Every build looks its sheet up: a hit borrows `key` and never allocates one.
    if let Some(hit) = map.get(key) {
        hit.last_commit.set(commit);
        return Rc::clone(hit);
    }
    if map.len() >= KEPT_SHEETS {
        map.retain(|_, v| Rc::strong_count(v) > 1 || v.drag_active.get());
        if map.len() >= KEPT_SHEETS { map.retain(|_, v| v.drag_active.get()); }
    }
    let created = Rc::new(LiveSheet::new(commit));
    map.insert(key.to_owned(), Rc::clone(&created));
    created
}

struct DirProbe {
    rtl: bool,
    box_key: String,
    start_key: String,
}

fn rect_x_bits(r: [f32; 4]) -> Option<u32> {
    let x = r[0];
    x.is_finite().then(|| if x == 0.0 { 0.0_f32.to_bits() } else { x.to_bits() })
}

/// Detects whether `key`'s sheet panel inherits `Direction::Rtl` by comparing an `El::unmirrored`
/// 4 pt container against its flowing `x = 0` child. Only called when horizontal safe-area insets
/// are asymmetric; `Cx::layout_with` settles within the same commit so frame 0 stays accurate.
fn probe_inherited_rtl<S>(cx: &Cx<S>, key: &str) -> DirProbe {
    let sheet_id = sheet_key(key);
    let box_key = [sheet_id.as_str(), "-dir-probe"].concat();
    let start_key = [sheet_id.as_str(), "-dir-start"].concat();
    let origin = cx.layout_with(&box_key, rect_x_bits).flatten().map(f32::from_bits);
    let start = cx.layout_with(&start_key, rect_x_bits).flatten().map(f32::from_bits);
    let rtl = matches!((origin, start), (Some(ox), Some(sx)) if sx > ox + 0.5);
    DirProbe { rtl, box_key, start_key }
}

/// Styled bottom sheet builder backed by an app-owned [`SheetState`].
pub struct Sheet<'a> {
    key: String,
    state: &'a SheetState,
    title: Option<String>,
    label: Option<String>,
    description: Option<String>,
    trigger: Option<El>,
    placement: Placement,
    body: Vec<El>,
    footer: Option<El>,
    grabber: bool,
    close_button: Option<bool>,
    close_label: Option<String>,
    grabber_label: Option<String>,
    desktop_presentation: Option<SheetDesktopPresentation>,
    desktop_breakpoint: Option<f32>,
    dialog_width: f32,
    popover_width: Option<f32>,
    padding: f32,
    outside_dismiss: bool,
    reduced_motion: bool,
    motion: Option<Spring>,
    lens: Option<SheetLens>,
    any_lens: Option<AnySheetLens>,
    on_close: Option<TxHandler>,
    any_close: Option<AnyTxFn>,
    on_detent: Option<DetentCallback>,
    focus_return: Option<String>,
}

impl<'a> Sheet<'a> {
    /// Creates a sheet keyed `key` reading `state`.
    pub fn new(key: impl Into<String>, state: &'a SheetState) -> Self {
        Self {
            key: key.into(), state, title: None, label: None, description: None, trigger: None,
            placement: Placement::Bottom, body: Vec::new(), footer: None, grabber: true,
            close_button: None, close_label: None, grabber_label: None,
            desktop_presentation: None, desktop_breakpoint: None, dialog_width: DEFAULT_DIALOG_WIDTH,
            popover_width: None, padding: DEFAULT_PADDING, outside_dismiss: true,
            reduced_motion: false, motion: None, lens: None, any_lens: None, on_close: None,
            any_close: None, on_detent: None, focus_return: None,
        }
    }
    pub fn title(mut self, title: impl Into<String>) -> Self { self.title = nonblank(title); self }
    pub fn label(mut self, label: impl Into<String>) -> Self { self.label = nonblank(label); self }
    pub fn description(mut self, d: impl Into<String>) -> Self { self.description = nonblank(d); self }
    pub fn trigger(mut self, trigger: El) -> Self { self.trigger = Some(trigger); self }
    pub fn placement(mut self, placement: Placement) -> Self { self.placement = placement; self }
    pub fn child(mut self, child: El) -> Self { self.body.push(child); self }
    pub fn children(mut self, children: impl IntoIterator<Item = El>) -> Self { self.body.extend(children); self }
    pub fn footer(mut self, footer: El) -> Self { self.footer = Some(footer); self }
    pub fn grabber(mut self, shown: bool) -> Self { self.grabber = shown; self }
    pub fn close_button(mut self, shown: bool) -> Self { self.close_button = Some(shown); self }
    pub fn close_label(mut self, l: impl Into<String>) -> Self { self.close_label = nonblank(l); self }
    pub fn grabber_label(mut self, l: impl Into<String>) -> Self { self.grabber_label = nonblank(l); self }
    /// Sets explicit desktop presentation (`Dialog` default, `Popover`, or `Sheet`).
    pub fn desktop_presentation(mut self, mode: SheetDesktopPresentation) -> Self {
        self.desktop_presentation = Some(mode);
        self
    }
    /// Sets desktop presentation breakpoint in logical points (default `640.0`).
    pub fn desktop_breakpoint(mut self, width: f32) -> Self {
        if width.is_finite() { self.desktop_breakpoint = Some(width.max(0.0)); }
        self
    }
    pub fn dialog_width(mut self, width: f32) -> Self {
        if width.is_finite() && width > 0.0 { self.dialog_width = width; }
        self
    }
    pub fn popover_width(mut self, width: f32) -> Self {
        if width.is_finite() && width > 0.0 { self.popover_width = Some(width); }
        self
    }
    pub fn padding(mut self, padding: f32) -> Self {
        if padding.is_finite() { self.padding = padding.max(0.0); }
        self
    }
    pub fn outside_dismiss(mut self, enabled: bool) -> Self { self.outside_dismiss = enabled; self }
    pub fn reduced_motion(mut self, reduced: bool) -> Self { self.reduced_motion = reduced; self }
    pub fn motion(mut self, spring: Spring) -> Self { self.motion = Some(spring); self }
    pub fn focus_return(mut self, key: impl Into<String>) -> Self { self.focus_return = nonblank(key); self }

    /// Binds this sheet to its app-owned [`SheetState`] field.
    pub fn bind<S: 'static>(
        mut self,
        lens: impl for<'s> Fn(&'s mut S) -> &'s mut SheetState + 'static,
    ) -> Self {
        let lens = Rc::new(lens);
        let l1 = Rc::clone(&lens);
        self.lens = Some(Rc::new(move |state: StateAccess<'_>| state.cast::<S>().map(|s| l1(s))));
        self.any_lens = Some(Rc::new(move |any: &mut dyn Any| any.downcast_mut::<S>().map(|s| lens(s))));
        self
    }
    /// Called when the sheet is dismissed.
    pub fn on_close<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_close_tx(move |s: &mut S, _| f(s))
    }
    /// Called with [`Tx`] when the sheet is dismissed.
    pub fn on_close_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        let f = Rc::new(f);
        let f1 = Rc::clone(&f);
        self.on_close = Some(TxHandler::try_new(move |s: &mut S, tx| f1(s, tx)));
        self.any_close = Some(Rc::new(move |any: &mut dyn Any, tx| {
            if let Some(s) = any.downcast_mut::<S>() { f(s, tx); }
        }));
        self
    }
    /// Pre-erased variant of [`Self::on_close_tx`] (applies to Sheet and Dialog presentations).
    pub fn on_close_handler(mut self, handler: TxHandler) -> Self {
        self.on_close = Some(handler);
        self.any_close = None;
        self
    }
    /// Called when the resting detent changes (via drag release or grabber activation).
    pub fn on_detent<S: 'static>(mut self, f: impl Fn(&mut S, SheetDetent, &mut Tx) + 'static) -> Self {
        self.on_detent = Some(Rc::new(move |state: StateAccess<'_>, d, tx| {
            if let Some(s) = state.cast::<S>() { f(s, d, tx); }
        }));
        self
    }
    /// Resolves which presentation this builder will emit for `viewport_width`.
    pub fn resolved_presentation(&self, viewport_width: f32) -> SheetPresentation {
        match self.effective_config().resolve_presentation(viewport_width) {
            SheetPresentation::Popover if self.trigger.is_none() => SheetPresentation::Dialog,
            other => other,
        }
    }

    /// Mounts the overlay into `layer` while open, reading viewport size, safe area,
    /// software-keyboard inset, and Reduce Motion from `cx`.
    pub fn build<S: 'static>(self, k: &Kit, cx: &Cx<S>, layer: &mut Vec<El>) {
        drop(self.build_with_trigger(k, cx, layer));
    }

    /// Mounts the overlay into `layer` while open and returns the anchored trigger element.
    /// Required when presenting as a desktop [`SheetDesktopPresentation::Popover`].
    pub fn build_with_trigger<S: 'static>(self, k: &Kit, cx: &Cx<S>, layer: &mut Vec<El>) -> El {
        let slot = live_slot(&self.key);
        let trig_key = trigger_key(&self.key);

        if !self.state.is_open() {
            slot.drag_active.set(false);
            slot.snap_rest();
            return match self.trigger {
                Some(t) => anchor_trigger(trig_key, Some(t)),
                None => el(),
            };
        }

        let viewport = cx.window_size();
        let reduced = self.reduced_motion || self.state.reduced_motion() || cx.is_reduced_motion();
        let cfg = self.effective_config();
        let presentation = self.resolved_presentation(viewport.0);

        match presentation {
            SheetPresentation::Sheet => {
                let metrics = SheetMetrics::new(viewport, cx.safe_area(), cx.keyboard_inset());
                let mut this = self;
                let has_trigger = this.trigger.is_some();
                let returned = match this.trigger.take() {
                    Some(t) => anchor_trigger(trig_key.clone(), Some(t)),
                    None => el(),
                };
                if has_trigger && this.focus_return.is_none() { this.focus_return = Some(trig_key); }
                let dir_probe = (metrics.safe_left != metrics.safe_right)
                    .then(|| probe_inherited_rtl(cx, &this.key));
                this.build_sheet(k, metrics, cfg, reduced, &slot, dir_probe, layer);
                returned
            }
            SheetPresentation::Dialog => {
                slot.drag_active.set(false);
                slot.snap_rest();
                let mut this = self;
                let has_trigger = this.trigger.is_some();
                let returned = match this.trigger.take() {
                    Some(t) => anchor_trigger(trig_key.clone(), Some(t)),
                    None => el(),
                };
                if has_trigger && this.focus_return.is_none() { this.focus_return = Some(trig_key); }
                this.build_dialog(k, cfg, reduced, layer);
                returned
            }
            SheetPresentation::Popover => {
                slot.drag_active.set(false);
                slot.snap_rest();
                self.build_popover::<S>(k, cfg, layer)
            }
        }
    }

    fn effective_config(&self) -> SheetConfig {
        let mut cfg = *self.state.config();
        if let Some(mode) = self.desktop_presentation { cfg.desktop_presentation = mode; }
        if let Some(bp) = self.desktop_breakpoint { cfg.desktop_breakpoint = bp; }
        cfg
    }

    fn make_close_handler(&self, slot: Option<&Rc<LiveSheet>>) -> Option<TxHandler> {
        if self.lens.is_none() && self.on_close.is_none() { return None; }
        let (lens, on_close, slot) = (self.lens.clone(), self.on_close.clone(), slot.cloned());
        Some(TxHandler::from_erased(move |mut state: StateAccess<'_>, tx: &mut Tx| {
            let mut notify = true;
            if let Some(l) = &lens && let Some(sheet) = l(state.reborrow()) {
                notify = sheet.close().into_iter().any(|e| matches!(e, SheetEffect::Dismissed));
            }
            if let Some(sl) = &slot {
                sl.drag_active.set(false);
                sl.snap_rest();
            }
            if notify && let Some(cb) = &on_close { cb.call(state, tx); }
        }))
    }

    fn make_detent_handler(&self, target: Option<SheetDetent>) -> Option<TxHandler> {
        let (lens, on_detent) = (self.lens.clone()?, self.on_detent.clone());
        Some(TxHandler::from_erased(move |mut state: StateAccess<'_>, tx: &mut Tx| {
            let changed = {
                let Some(sheet) = lens(state.reborrow()) else { return };
                let fx = match target { Some(d) => sheet.set_detent(d), None => sheet.toggle_detent() };
                fx.into_iter().find_map(|e| match e { SheetEffect::DetentChanged(d) => Some(d), _ => None })
            };
            if let Some(d) = changed {
                tx.haptic(Haptic::Selection);
                if let Some(cb) = &on_detent { cb(state, d, tx); }
            }
        }))
    }

    fn make_drag_handler(
        &self,
        metrics: SheetMetrics,
        cfg: SheetConfig,
        reduced: bool,
        slot: &Rc<LiveSheet>,
    ) -> Option<DragHandler> {
        let (lens, on_close, on_detent, slot) =
            (self.lens.clone()?, self.on_close.clone(), self.on_detent.clone(), Rc::clone(slot));
        Some(DragHandler::from_erased(move |mut state: StateAccess<'_>, d: &mut Drag, tx: &mut Tx| {
            let now = tx.clock();
            match d.phase {
                Phase::Down => {
                    let Some(sheet) = lens(state) else { return };
                    sheet.set_config(cfg);
                    drop(sheet.step(SheetEvent::DragStart { metrics, now }));
                    slot.drag_active.set(true);
                    slot.snap_rest();
                    tx.live_only();
                }
                Phase::Move => {
                    let Some(sheet) = lens(state) else { return };
                    if !sheet.is_dragging() { tx.live_only(); return; }
                    drop(sheet.step(SheetEvent::DragMove { dy: d.dy, metrics, now }));
                    slot.offset.snap([0.0, sheet.visual_drag_dy(metrics)]);
                    slot.scrim_opacity.snap(sheet.scrim_opacity(metrics));
                    tx.live_only();
                }
                Phase::Up if d.cancelled() => {
                    let Some(sheet) = lens(state) else { return };
                    drop(sheet.step(SheetEvent::DragCancel));
                    slot.drag_active.set(false);
                    slot.set_rest(reduced);
                }
                Phase::Up => {
                    let (mut dismissed, mut detent_changed) = (false, None);
                    let release_vy = {
                        let Some(sheet) = lens(state.reborrow()) else { return };
                        for eff in sheet.step(SheetEvent::DragEnd { dy: d.dy, metrics, now }) {
                            match eff {
                                SheetEffect::Dismissed => dismissed = true,
                                SheetEffect::DetentChanged(det) => detent_changed = Some(det),
                                SheetEffect::Snapped(_) | SheetEffect::Opened(_) => {}
                            }
                        }
                        sheet.last_release_velocity()
                    };
                    slot.drag_active.set(false);
                    if dismissed {
                        slot.snap_rest();
                        if let Some(cb) = &on_close { cb.call(state, tx); }
                    } else if let Some(det) = detent_changed {
                        slot.snap_rest();
                        tx.haptic(Haptic::Impact(ImpactStrength::Light));
                        if let Some(cb) = &on_detent { cb(state, det, tx); }
                    } else {
                        slot.set_rest_with_velocity(reduced, release_vy);
                    }
                }
            }
        }))
    }

    fn build_sheet(
        self,
        k: &Kit,
        metrics: SheetMetrics,
        cfg: SheetConfig,
        reduced: bool,
        slot: &Rc<LiveSheet>,
        dir_probe: Option<DirProbe>,
        layer: &mut Vec<El>,
    ) {
        let detent = cfg.clamp_detent(self.state.detent());
        let layout = metrics.layout(detent, &cfg);
        // Rune mirrors El::pl/El::pr under Direction::Rtl, while safe-area insets are physical.
        let (left_inset, right_inset) = if dir_probe.as_ref().is_some_and(|p| p.rtl) {
            (layout.content_right_padding, layout.content_left_padding)
        } else {
            (layout.content_left_padding, layout.content_right_padding)
        };
        let pad_left = self.padding + left_inset;
        let pad_right = self.padding + right_inset;
        let anim: Anim = if reduced { Anim::INSTANT } else { self.motion.unwrap_or(k.motion.disclosure).into() };
        let radius = k.radius.xl.max(MIN_SHEET_CORNER_RADIUS);

        if !self.state.is_dragging()
            && (slot.drag_active.replace(false) || reduced || slot.offset.get() != [0.0, 0.0] || slot.scrim_opacity.get() != 1.0)
        {
            slot.set_rest(reduced);
        }

        let close_handler = cfg.dismissible.then(|| self.make_close_handler(Some(slot))).flatten();
        let drag_handler = self.make_drag_handler(metrics, cfg, reduced, slot);
        let toggle_handler = self.make_detent_handler(None);
        let expand_handler = self.make_detent_handler(Some(SheetDetent::Large));
        let collapse_handler = self.make_detent_handler(Some(SheetDetent::Medium));

        let mut panel = col()
            .w_full()
            .h(layout.height)
            .min_h(0.0)
            .fill(k.c.layer_01)
            .corners([radius, radius, 0.0, 0.0])
            .border_sides([1.0, 1.0, 0.0, 1.0], k.c.border_base)
            .child(crate::headless::dialog_focus_shield());
        if let Some(probe) = dir_probe {
            panel = panel.child(
                el().key(probe.box_key)
                    .role("none")
                    .absolute(0.0, 0.0)
                    .size(4.0, 0.0)
                    .unmirrored()
                    .inert()
                    .a11y_hidden()
                    .focusable(false)
                    .child(
                        el().key(probe.start_key)
                            .role("none")
                            .absolute(0.0, 0.0)
                            .size(0.0, 0.0)
                            .inert()
                            .a11y_hidden()
                            .focusable(false),
                    ),
            );
        }

        if self.grabber {
            let label = self.grabber_label.clone().unwrap_or_else(|| DEFAULT_GRABBER_LABEL.to_owned());
            let mut handle = row()
                .key(sheet_grabber_key(&self.key))
                .w_full()
                .h(GRABBER_HIT_H)
                .center()
                .cursor(Cursor::Grab)
                .role("button")
                .label(label)
                .focusable(true)
                .touch_drag_axis(false)
                .child(
                    el().key("pill")
                        .size(GRABBER_PILL_W, GRABBER_PILL_H)
                        .radius(GRABBER_PILL_H * 0.5)
                        .fill(k.c.border_strong)
                        .a11y_hidden(),
                );
            if let Some(drag) = drag_handler.clone() { handle = handle.on_drag_handler(drag); }
            if let Some(toggle) = toggle_handler { handle = handle.on_press(toggle); }
            if cfg.has_both_detents() {
                if detent == SheetDetent::Medium && let Some(h) = expand_handler {
                    handle = handle.a11y_action_handler("expand", "Expand sheet", h);
                } else if detent == SheetDetent::Large && let Some(h) = collapse_handler {
                    handle = handle.a11y_action_handler("collapse", "Collapse sheet", h);
                }
            }
            if let Some(close) = close_handler.clone() {
                let lbl = self.close_label.clone().unwrap_or_else(|| rune::labels::label(rune::Label::Close));
                handle = handle.a11y_action_handler("dismiss", lbl, close);
            }
            panel = panel.child(handle);
        }

        let show_close = self.close_button.unwrap_or(false);
        if self.title.is_some() || self.description.is_some() || (show_close && close_handler.is_some()) {
            let mut title_col = col().grow(1.0).shrink().gap(4.0);
            if let Some(t) = &self.title {
                let font = if self.description.is_some() {
                    TextStyle { size: k.text_size(15.0), tracking: k.text_size(-0.13), ..k.ty.ui_medium }.lh(k.text_size(20.0))
                } else {
                    k.ty.ui_medium.lh(k.text_size(18.0))
                };
                title_col = title_col.child(text(t.clone()).font(font).color(k.c.text_base).wrap().w_full());
            }
            if let Some(d) = &self.description {
                title_col = title_col.child(text(d.clone()).font(k.ty.ui.lh(k.text_size(20.0))).color(k.c.text_muted).wrap().w_full());
            }
            let mut header = row()
                .key("header")
                .w_full()
                .pl(pad_left)
                .pr(pad_right)
                .pt(if self.grabber { 4.0 } else { self.padding })
                .pb(8.0)
                .gap(8.0)
                .items_start()
                .touch_drag_axis(false)
                .claims_drag_axis(false)
                .child(title_col);
            if let Some(drag) = drag_handler { header = header.on_drag_handler(drag); }
            if show_close && let Some(close) = close_handler.clone() {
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

        let body_pb = if self.footer.is_some() { self.padding } else { self.padding + layout.content_bottom_padding };
        panel = panel.child(
            col().key("body")
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .pl(pad_left)
                .pr(pad_right)
                .pt(4.0)
                .pb(body_pb)
                .children(self.body),
        );

        if let Some(footer) = self.footer {
            panel = panel.child(
                row().key("footer")
                    .w_full()
                    .pl(pad_left)
                    .pr(pad_right)
                    .pt(12.0)
                    .pb(12.0 + layout.content_bottom_padding)
                    .items_center()
                    .justify_end()
                    .border_sides([k.divider_thickness(), 0.0, 0.0, 0.0], k.c.border_base)
                    .child(footer),
            );
        }

        // Pull-up apron prevents any bottom gap while dragging upward live-only from Medium to Large.
        let apron_h = (layout.highest_height - layout.height).max(0.0) + APRON_EXTRA_H;
        panel = panel.child(
            el().key("apron")
                .pin(Some(0.0), Some(layout.height), Some(0.0), None)
                .h(apron_h)
                .fill(k.c.layer_01)
                .inert()
                .a11y_hidden(),
        );

        let mut sheet_el = k.elevate(panel, &k.elevation.overlay)
            .key(sheet_key(&self.key))
            .role("dialog")
            .pin(Some(0.0), None, Some(0.0), Some(layout.bottom_offset))
            .live_offset(slot.offset.smooth_with(anim));
        if let Some(name) = self.title.or(self.label) { sheet_el = sheet_el.label(name); }
        if let Some(desc) = self.description { sheet_el = sheet_el.description(desc); }
        if let Some(ret) = self.focus_return { sheet_el = sheet_el.focus_return(ret); }
        sheet_el = if reduced {
            sheet_el.transition(Transition::none()).instant_changes()
        } else {
            sheet_el.transition(Transition::offset(0.0, layout.height.max(1.0))).transition_motion(anim, anim)
        };
        sheet_el = match (close_handler, cfg.dismissible) {
            (Some(close), true) => sheet_el.modal_handler(self.outside_dismiss, close),
            _ => sheet_el.modal_trap(),
        };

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
            el().key(sheet_layer_key(&self.key))
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .clip_soft(0.0)
                .child(sheet_el),
        );
    }

    fn build_dialog(self, k: &Kit, cfg: SheetConfig, reduced: bool, layer: &mut Vec<El>) {
        let dm = k.dialog_metrics();
        let show_close = self.close_button.unwrap_or(true);
        let title_str = self.title.clone().or_else(|| self.label.clone()).unwrap_or_default();
        let close_handler = cfg.dismissible.then(|| self.make_close_handler(None)).flatten();
        let mut panel = col().child(crate::headless::Dialog::focus_shield());

        let has_header =
            self.title.is_some() || self.description.is_some() || (show_close && close_handler.is_some());
        if has_header {
            let font = dm.title.unwrap_or_else(|| {
                if self.description.is_some() {
                    TextStyle { size: k.text_size(15.0), tracking: k.text_size(-0.13), ..k.ty.ui_medium }.lh(k.text_size(20.0))
                } else {
                    k.ty.ui_medium.lh(k.text_size(16.0))
                }
            });
            let mut title_col = col().grow(1.0).shrink().gap(4.0);
            if let Some(t) = &self.title {
                title_col = title_col.child(text(t.clone()).font(font).color(k.c.text_base).wrap().w_full());
            }
            if let Some(d) = &self.description {
                title_col = title_col.child(text(d.clone()).font(k.ty.ui.lh(k.text_size(20.0))).color(k.c.text_muted).wrap().w_full());
            }
            let mut header = row().key("header").w_full().padding(dm.padding).items_start().child(title_col);
            if show_close && let Some(close) = close_handler.clone() {
                let lbl = self.close_label.clone().unwrap_or_else(|| rune::labels::label(rune::Label::Close));
                header = header.child(
                    IconButton::new(k.glyph.close)
                        .variant(IconButtonVariant::Ghost)
                        .control_size(ControlSize::Regular)
                        .label(lbl)
                        .disabled(!cfg.dismissible)
                        .build(k)
                        .key("close")
                        .size(k.text_size(20.0), k.text_size(20.0))
                        .mt(-2.0)
                        .mr(-2.0)
                        .on_press(close),
                );
            }
            panel = panel.child(header);
        }

        let mut body = col()
            .key("body")
            .w_full()
            .shrink()
            .min_h(0.0)
            .px(self.padding)
            .pb(self.padding);
        if !has_header {
            body = body.pt(self.padding);
        }
        panel = panel.child(body.children(self.body));
        if let Some(footer) = self.footer {
            panel = panel.child(
                row().key("footer")
                    .w_full()
                    .padding(dm.padding)
                    .items_center()
                    .justify_end()
                    .border_sides([k.divider_thickness(), 0.0, 0.0, 0.0], k.c.border_base)
                    .child(footer),
            );
        }
        let mut styled = k.elevate(
            panel.w_full().max_w(self.dialog_width).shrink().min_h(0.0).radius(dm.radius).fill(k.c.layer_01),
            &k.elevation.overlay,
        );
        let mut scrim_el = el().fill(k.c.scrim);
        if reduced {
            styled = styled.transition(Transition::none()).instant_changes();
            scrim_el = scrim_el.transition(Transition::none());
        } else {
            styled = styled.token_motion(k.motion.overlay);
            scrim_el = scrim_el.token_motion(k.motion.overlay);
        }
        let mut dialog = crate::headless::Dialog::new(self.key)
            .open(true)
            .modal(true)
            .click_outside(self.outside_dismiss && cfg.dismissible)
            .close_disabled(!cfg.dismissible)
            .label(title_str)
            .description(self.description.unwrap_or_default())
            .scrim(scrim_el)
            .layer_box(col().padding(16.0).center())
            .content(styled);
        if let Some(ret) = self.focus_return { dialog = dialog.focus_return(ret); }
        if let Some(close) = close_handler { dialog = dialog.on_close_handler(close); }
        dialog.build(layer);
    }

    fn build_popover<S: 'static>(self, k: &Kit, cfg: SheetConfig, layer: &mut Vec<El>) -> El {
        let mut pop = Popover::new(self.key.clone())
            .open(true)
            .placement(self.placement)
            .padding(DEFAULT_POPOVER_PADDING);
        if let Some(t) = self.trigger { pop = pop.trigger(t); }
        if let Some(ret) = self.focus_return { pop = pop.focus_return_key(ret); }
        let can_close = cfg.dismissible && (self.any_lens.is_some() || self.any_close.is_some());
        let (mut desc, mut plain_header) = (self.description, None);
        if let Some(title) = self.title {
            if can_close && self.close_button.unwrap_or(true) {
                pop = pop.title(title);
            } else {
                pop = pop.label(title.clone());
                plain_header = Some((title, desc.take()));
            }
        } else if let Some(label) = self.label {
            pop = pop.label(label);
        }
        if let Some(d) = desc { pop = pop.description(d); }
        if let Some(w) = self.popover_width { pop = pop.width(w); }
        if let Some((title, d)) = plain_header {
            let pb = if d.is_some() { 2.0 } else { 4.0 };
            pop = pop.child(
                row().key("header").pb(pb).center_y()
                    .child(text(title).key("title").font(k.ty.body_medium).color(k.c.text_strong).truncate()),
            );
            if let Some(d) = d {
                pop = pop.child(row().key("description").pb(4.0).child(text(d).font(k.ty.text_small).color(k.c.std_text).wrap().shrink()));
            }
        }
        for c in self.body { pop = pop.child(c); }
        if let Some(footer) = self.footer {
            pop = pop.child(
                row().key("footer")
                    .w_full()
                    .pt(8.0)
                    .items_center()
                    .justify_end()
                    .border_sides([k.divider_thickness(), 0.0, 0.0, 0.0], k.c.border_base)
                    .child(footer),
            );
        }
        if can_close {
            let (any_lens, any_close) = (self.any_lens, self.any_close);
            pop = pop.on_close_tx(move |s: &mut S, tx: &mut Tx| {
                let mut notify = true;
                if let Some(l) = &any_lens && let Some(sheet) = l(s) {
                    notify = sheet.close().into_iter().any(|e| matches!(e, SheetEffect::Dismissed));
                }
                if notify && let Some(cb) = &any_close { cb(s, tx); }
            });
        }
        pop.build(k, layer)
    }
}