//! A pane's image with `PreviewControls` (the file viewer's `ImageStage` in `@opencode/plugin`
//! `artifact-view.tsx`): fitted with 24 points to spare, never grown past its pixels (an SVG
//! may grow); a click zooms to 100% about the pointer and another fits it; Ctrl + wheel (a
//! pinch) zooms about the pointer from a quarter of the fit (or less) to 8× (or 100%); a
//! zoomed image pans with a drag or the wheel; the controls step by 1.25. Every change lands at
//! once. The pan draws as a live offset, so active drag moves and wheel pans move the image
//! without building the view again (`Tx::live_only`).

use std::cell::Cell;

use rune::machine::Effects;
use rune::{Cursor, Drag, El, Icon, Live, Phase, Tx, el, row};

use super::math::{clamp_f32, clamp_offset_f64, finite_point, level_percent, non_neg_f64, sanitize_scale};
use crate::{IconButton, IconButtonVariant, Kit};

/// How far a press moves before it pans rather than clicks.
const DRAG_THRESHOLD: f32 = 3.0;
/// Ignore sub-half-point container size jitter (matches `El::on_layout`'s report threshold).
const AUTO_SIZE_EPS: f32 = 0.5;

/// The press on a zoomed image (`ImageStageGestureState`). `SuppressClick` follows a pan that
/// moved: the click that ends it neither fits nor zooms.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum StageGesture {
    #[default]
    Idle,
    Panning {
        moved: bool,
        /// Stage-local press point (fixed for the drag so rapid moves add `Drag::dx`/`dy`
        /// without drifting against the painted rect).
        press: [f32; 2],
        /// Where the pan's pointer pressed, then where it was on its last move.
        origin: [f32; 2],
    },
    SuppressClick,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StageEvent {
    PointerDown { zoomed: bool, at: [f32; 2] },
    PointerMoved { at: [f32; 2] },
    PointerUp,
    PointerCancel,
    /// Fit, a click, a pinch or a wheel zoom changed whether the image shows above fit.
    ZoomChanged { zoomed: bool },
    Click,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StageEffect {
    Pan([f32; 2]),
    /// The click that zooms to 100% or back to fit.
    Toggle,
}

pub fn stage_step(state: &mut StageGesture, event: StageEvent) -> Effects<StageEffect> {
    match (*state, event) {
        (_, StageEvent::PointerDown { zoomed, at }) => {
            if !finite_point(at) { return Effects::none(); }
            *state = if zoomed { StageGesture::Panning { moved: false, press: at, origin: at } } else { StageGesture::Idle };
            Effects::none()
        }
        (StageGesture::Panning { moved, press, origin }, StageEvent::PointerMoved { at }) => {
            if !finite_point(at) || !finite_point(origin) { return Effects::none(); }
            let dx = f64::from(at[0]) - f64::from(origin[0]);
            let dy = f64::from(at[1]) - f64::from(origin[1]);
            let delta = [clamp_f32(dx), clamp_f32(dy)];
            if delta == [0.0, 0.0] || (!moved && dx.hypot(dy) < f64::from(DRAG_THRESHOLD)) { return Effects::none(); }
            *state = StageGesture::Panning { moved: true, press, origin: at };
            Effects::one(StageEffect::Pan(delta))
        }
        (StageGesture::Panning { moved, .. }, StageEvent::PointerUp) => {
            *state = if moved { StageGesture::SuppressClick } else { StageGesture::Idle };
            Effects::none()
        }
        (StageGesture::Panning { .. }, StageEvent::PointerCancel) => {
            *state = StageGesture::Idle;
            Effects::none()
        }
        (StageGesture::Panning { .. }, StageEvent::ZoomChanged { zoomed: false }) => {
            *state = StageGesture::Idle;
            Effects::none()
        }
        (StageGesture::SuppressClick, StageEvent::Click) => {
            *state = StageGesture::Idle;
            Effects::none()
        }
        (StageGesture::Idle, StageEvent::Click) => Effects::one(StageEffect::Toggle),
        _ => Effects::none(),
    }
}

/// One stage's zoom: 1 is the fit, `pan` points from the middle.
pub struct StageZoom {
    zoom: Cell<f32>,
    pan: Cell<[f32; 2]>,
    gesture: StageGesture,
    /// Whether this `StageZoom` observed the matching `Phase::Down` of the current drag; prevents
    /// an orphaned `Phase::Up` after a same-key rebuild from toggling zoom on a fresh state.
    pressed: bool,
    /// What the last view measured.
    geom: Cell<Geom>,
    /// Last positive container size observed by [`Stage::build_auto`].
    auto_size: Option<[f32; 2]>,
    /// The resolved pan, which the image draws offset by.
    live_pan: Live<[f32; 2]>,
}

/// The fit, the stage's size and the image's natural size.
#[derive(Clone, Copy, Debug)]
struct Geom {
    fit: f32,
    size: [f32; 2],
    natural: [f32; 2],
}

impl Default for StageZoom {
    fn default() -> StageZoom {
        StageZoom {
            zoom: Cell::new(1.0),
            pan: Cell::new([0.0, 0.0]),
            gesture: StageGesture::Idle,
            pressed: false,
            geom: Cell::new(Geom { fit: 1.0, size: [0.0; 2], natural: [1.0; 2] }),
            auto_size: None,
            live_pan: Live::new([0.0, 0.0]),
        }
    }
}

impl std::fmt::Debug for StageZoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StageZoom")
            .field("zoom", &self.zoom)
            .field("pan", &self.pan)
            .field("gesture", &self.gesture)
            .field("geom", &self.geom)
            .field("auto_size", &self.auto_size)
            .finish()
    }
}

impl StageZoom {
    /// Creates a stage zoom state at fit (`1.0`) with zero pan.
    pub fn new() -> StageZoom { StageZoom::default() }

    /// Whether the image currently shows above fit.
    pub fn zoomed(&self) -> bool { self.zoom.get() > 1.0 }

    /// Current zoom relative to fit (`1.0` is fit).
    pub fn scale(&self) -> f32 { self.zoom.get() }

    /// Current zoom as a whole percentage of the image's natural pixel size.
    pub fn level(&self) -> u32 { level_percent(self.zoom.get(), self.geom.get().fit) }

    /// Current clamped pan offset `[x, y]` in points from the stage centre.
    pub fn offset(&self) -> [f32; 2] { self.clamped_pan() }

    /// Live pan offset binding for custom chrome (`.live_offset(zoom.pan_live())`). Managed by
    /// [`StageZoom`]; prefer [`Self::pan_by`] over mutating directly.
    pub fn pan_live(&self) -> &Live<[f32; 2]> { &self.live_pan }

    /// Whether a drag pan currently holds the pointer.
    pub fn panning(&self) -> bool { matches!(self.gesture, StageGesture::Panning { .. }) }

    fn inv_fit(&self) -> f32 {
        let fit = self.geom.get().fit;
        if fit.is_finite() && fit > 0.0 {
            (1.0 / f64::from(fit)).min(f64::from(f32::MAX)) as f32
        } else {
            1.0
        }
    }

    /// Smallest allowed fit-relative zoom (`0.25` or `100%` natural size, whichever is smaller).
    pub fn min_zoom(&self) -> f32 { 0.25f32.min(self.inv_fit()) }

    /// Largest allowed fit-relative zoom (`8×` fit or `100%` natural size, whichever is larger).
    pub fn max_zoom(&self) -> f32 { 8.0f32.max(self.inv_fit()) }

    /// Whether [`Self::scale`] is below [`Self::max_zoom`].
    pub fn can_zoom_in(&self) -> bool { self.zoom.get() < self.max_zoom() }

    /// Whether [`Self::scale`] is above [`Self::min_zoom`].
    pub fn can_zoom_out(&self) -> bool { self.zoom.get() > self.min_zoom() }

    /// Last flex-measured container size observed by [`Stage::build_auto`], if any.
    pub fn measured_size(&self) -> Option<[f32; 2]> { self.auto_size }

    /// Keeps the fitted footprint covered, its letterboxing included.
    fn bound(&self, offset: f64, natural: f32) -> f32 {
        let zoom = self.zoom.get();
        let excess = if zoom.is_finite() { (f64::from(zoom) - 1.0).max(0.0) } else { 0.0 };
        let limit = (non_neg_f64(natural) * non_neg_f64(self.geom.get().fit) * excess * 0.5)
            .clamp(0.0, f64::from(f32::MAX));
        clamp_offset_f64(offset, -limit, limit)
    }

    fn clamped_pan(&self) -> [f32; 2] {
        let g = self.geom.get();
        let pan = self.pan.get();
        [self.bound(f64::from(pan[0]), g.natural[0]), self.bound(f64::from(pan[1]), g.natural[1])]
    }

    fn set_pan(&mut self, pan: [f64; 2]) {
        let n = self.geom.get().natural;
        let clamped = [self.bound(pan[0], n[0]), self.bound(pan[1], n[1])];
        self.pan.set(clamped);
        self.live_pan.set(clamped);
    }

    fn set_zoom(&mut self, zoom: f32, pan: [f64; 2], tx: &mut Tx) {
        self.zoom.set(zoom);
        self.set_pan(pan);
        self.run(StageEvent::ZoomChanged { zoomed: zoom > 1.0 }, tx);
        tx.instant();
    }

    /// Resets zoom to fit (`1.0`) and pan to zero.
    pub fn reset(&mut self, tx: &mut Tx) { self.set_zoom(1.0, [0.0, 0.0], tx) }

    /// Fits the image inside the stage (alias for [`Self::reset`]).
    pub fn fit(&mut self, tx: &mut Tx) { self.reset(tx) }

    /// Steps zoom in by `1.25×` about the stage centre.
    pub fn zoom_in(&mut self, tx: &mut Tx) { self.zoom_by(1.25, tx) }

    /// Steps zoom out by `1 / 1.25×` about the stage centre.
    pub fn zoom_out(&mut self, tx: &mut Tx) { self.zoom_by(1.0 / 1.25, tx) }

    /// Zooms to 100% of the image's natural pixel size (1:1) about the stage centre, clamped to
    /// `[min_zoom, max_zoom]`.
    pub fn actual_size(&mut self, tx: &mut Tx) {
        let g = self.geom.get();
        self.zoom_at(self.inv_fit(), [g.size[0] / 2.0, g.size[1] / 2.0], tx);
    }

    /// Pans by `delta` points, clamped to pan bounds, updating `pan_live` without rebuilding the
    /// view (`Tx::live_only`). Ignores non-finite `delta`.
    pub fn pan_by(&mut self, delta: [f32; 2], tx: &mut Tx) {
        if !delta[0].is_finite() || !delta[1].is_finite() {
            return;
        }
        let pan = self.clamped_pan();
        self.set_pan([f64::from(pan[0]) + f64::from(delta[0]), f64::from(pan[1]) + f64::from(delta[1])]);
        tx.instant();
        tx.live_only();
    }

    /// Zoom to `zoom` about `at` (points from the stage's top-left). Ignores `NaN` zoom or
    /// non-finite `at`.
    pub fn zoom_at(&mut self, zoom: f32, at: [f32; 2], tx: &mut Tx) {
        if zoom.is_nan() || !finite_point(at) {
            return;
        }
        let next = zoom.clamp(self.min_zoom(), self.max_zoom());
        let ratio = f64::from(next) / sanitize_scale(self.zoom.get());
        let size = self.geom.get().size;
        let pan = self.clamped_pan();
        let ax = f64::from(at[0]) - non_neg_f64(size[0]) * 0.5;
        let ay = f64::from(at[1]) - non_neg_f64(size[1]) * 0.5;
        self.set_zoom(next, [ax - (ax - f64::from(pan[0])) * ratio, ay - (ay - f64::from(pan[1])) * ratio], tx);
    }

    /// Scales the current zoom by `factor` about the stage centre. Ignores non-finite `factor`.
    pub fn zoom_by(&mut self, factor: f32, tx: &mut Tx) {
        if !factor.is_finite() {
            return;
        }
        let size = self.geom.get().size;
        let center = [non_neg_f64(size[0]) as f32 * 0.5, non_neg_f64(size[1]) as f32 * 0.5];
        self.zoom_at(self.zoom.get() * factor, center, tx);
    }

    fn observe_layout(&mut self, rect: [f32; 4], tx: &mut Tx) {
        let next = [rect[2], rect[3]];
        if !next[0].is_finite() || !next[1].is_finite() || next[0] <= 0.0 || next[1] <= 0.0 {
            tx.live_only();
            return;
        }
        if let Some(prev) = self.auto_size
            && (prev[0] - next[0]).abs() <= AUTO_SIZE_EPS
            && (prev[1] - next[1]).abs() <= AUTO_SIZE_EPS
        {
            tx.live_only();
            return;
        }
        self.auto_size = Some(next);
    }

    fn run(&mut self, event: StageEvent, tx: &mut Tx) -> Option<[f32; 2]> {
        let mut toggle = None;
        for effect in stage_step(&mut self.gesture, event) {
            match effect {
                StageEffect::Pan([dx, dy]) => {
                    let pan = self.clamped_pan();
                    self.set_pan([f64::from(pan[0]) + f64::from(dx), f64::from(pan[1]) + f64::from(dy)]);
                    tx.instant();
                }
                StageEffect::Toggle => toggle = Some([0.0, 0.0]),
            }
        }
        toggle
    }

    /// The image's pan-zero rect in the stage, `[x, y, w, h]`.
    pub fn base_rect(&self) -> [f32; 4] {
        let g = self.geom.get();
        let scale = non_neg_f64(g.fit) * sanitize_scale(self.zoom.get());
        let w = clamp_f32(non_neg_f64(g.natural[0]) * scale);
        let h = clamp_f32(non_neg_f64(g.natural[1]) * scale);
        let x = clamp_f32((non_neg_f64(g.size[0]) - f64::from(w)) * 0.5);
        let y = clamp_f32((non_neg_f64(g.size[1]) - f64::from(h)) * 0.5);
        [x, y, w, h]
    }

    fn measure_geom(&self, geom: Geom) -> [f32; 4] {
        self.geom.set(geom);
        let cur = self.zoom.get();
        let clamped_zoom = (if cur.is_finite() { cur } else { 1.0 }).clamp(self.min_zoom(), self.max_zoom());
        self.zoom.set(clamped_zoom);
        let pan = self.clamped_pan();
        self.pan.set(pan);
        self.live_pan.set(pan);
        self.base_rect()
    }

    /// Measures an image of `natural` pixels fitted into a stage of `size` points (24 pt
    /// padding per side, never grown past 1:1 unless `grows` is true), syncs `pan_live` to the
    /// clamped pan, and returns the image's pan-zero rect `[x, y, w, h]`.
    pub fn measure(&self, size: [f32; 2], natural: [f32; 2], grows: bool) -> [f32; 4] {
        let size = [
            if size[0].is_finite() { size[0].max(0.0) } else { 0.0 },
            if size[1].is_finite() { size[1].max(0.0) } else { 0.0 },
        ];
        let [nw, nh] = natural.map(|v| if v.is_finite() { v.max(1.0) } else { 1.0 });
        let fit = (if grows { f32::INFINITY } else { 1.0 })
            .min((size[0] - 48.0).max(1.0) / nw)
            .min((size[1] - 48.0).max(1.0) / nh);
        self.measure_geom(Geom { fit, size, natural: [nw, nh] })
    }

    /// The image's rect in the stage including pan, `[x, y, w, h]`.
    pub fn rect(&self) -> [f32; 4] {
        let [x, y, w, h] = self.base_rect();
        let pan = self.clamped_pan();
        [clamp_f32(f64::from(x) + f64::from(pan[0])), clamp_f32(f64::from(y) + f64::from(pan[1])), w, h]
    }

    /// Handles a drag/click gesture on the image element: pans when zoomed, toggles 100%/fit on
    /// click.
    pub fn drag(&mut self, d: &Drag, tx: &mut Tx) {
        let was_zoom = self.zoom.get();
        let was_panning = self.panning();
        if matches!(d.phase, Phase::Down | Phase::Move)
            && (!finite_point([d.x, d.y]) || !finite_point([d.dx, d.dy]))
        {
            tx.live_only();
            return;
        }
        let at = match (d.phase, self.gesture) {
            (Phase::Move | Phase::Up, StageGesture::Panning { press, .. }) => {
                (finite_point(press) && finite_point([d.dx, d.dy])).then(|| [
                    clamp_f32(f64::from(press[0]) + f64::from(d.dx)),
                    clamp_f32(f64::from(press[1]) + f64::from(d.dy)),
                ])
            }
            _ => {
                let [x, y, _, _] = self.rect();
                finite_point([d.x, d.y]).then(|| [
                    clamp_f32(f64::from(x) + f64::from(d.x)),
                    clamp_f32(f64::from(y) + f64::from(d.y)),
                ])
            }
        };
        match d.phase {
            Phase::Down => {
                let Some(at) = at else { tx.live_only(); return; };
                self.pressed = true;
                self.run(StageEvent::PointerDown { zoomed: self.zoomed(), at }, tx);
            }
            Phase::Move => {
                if !self.pressed {
                    return;
                }
                if let Some(at) = at {
                    self.run(StageEvent::PointerMoved { at }, tx);
                }
            }
            Phase::Up if d.cancelled() => {
                if !std::mem::take(&mut self.pressed) {
                    return;
                }
                self.run(StageEvent::PointerCancel, tx);
            }
            Phase::Up => {
                if !std::mem::take(&mut self.pressed) {
                    return;
                }
                self.run(StageEvent::PointerUp, tx);
                if self.run(StageEvent::Click, tx).is_some() {
                    if self.zoom.get() != 1.0 {
                        self.reset(tx);
                    } else if let Some(at) = at {
                        self.zoom_at(self.inv_fit(), at, tx);
                    }
                }
            }
        }
        // Only zoom or cursor changes (`Panning` entered/left) change what `StageCore::build` outputs;
        // active drag moves update only `live_pan`.
        if self.zoom.get() == was_zoom && self.panning() == was_panning {
            tx.live_only();
        }
    }

    /// Handles a wheel event on the stage: Ctrl/Cmd + wheel zooms about the pointer, plain wheel
    /// (and Ctrl/Cmd + Option + wheel) pans when zoomed. Ignores non-finite deltas or pointer
    /// coordinates.
    pub fn wheel(&mut self, e: rune::WheelEvent, tx: &mut Tx) -> bool {
        let pinch = (e.mods.ctrl || e.mods.cmd) && !e.mods.alt;
        if !pinch && self.zoom.get() <= 1.0 {
            if e.touch { tx.live_only(); }
            return e.touch;
        }
        if pinch {
            if !e.dy.is_finite() || !e.x.is_finite() || !e.y.is_finite() {
                tx.live_only();
                return true;
            }
            // A browser's delta runs the other way.
            self.zoom_at(self.zoom.get() * super::math::wheel_zoom_factor(-e.dy), [e.x, e.y], tx);
        } else {
            if !e.dx.is_finite() || !e.dy.is_finite() {
                tx.live_only();
                return true;
            }
            let pan = self.clamped_pan();
            self.set_pan([f64::from(pan[0]) + f64::from(e.dx), f64::from(pan[1]) + f64::from(e.dy)]);
            tx.instant();
            tx.live_only();
        }
        true
    }

    /// Handles a pinch-magnify gesture on the stage about the gesture's pointer coordinates.
    /// Ignores non-finite deltas or pointer coordinates.
    pub fn magnify(&mut self, e: rune::MagnifyEvent, tx: &mut Tx) -> bool {
        if !e.delta.is_finite() || !e.x.is_finite() || !e.y.is_finite() {
            tx.live_only();
            return true;
        }
        self.zoom_at(self.zoom.get() * (1.0 + e.delta).max(0.01), [e.x, e.y], tx);
        true
    }
}

type Lens<S> = std::rc::Rc<dyn for<'a> Fn(&'a mut S) -> Option<&'a mut StageZoom>>;

fn pin_opt_lens<S, F: for<'a> Fn(&'a mut S) -> Option<&'a mut StageZoom> + 'static>(f: F) -> F {
    f
}

trait StageBind {
    fn image(&self, e: El) -> El;
    fn stage(&self, e: El) -> El;
    fn layout(&self, e: El) -> El;
    fn action(&self, b: IconButton, f: fn(&mut StageZoom, &mut Tx)) -> IconButton;
}

struct StageHandlers<S>(Lens<S>);

impl<S: 'static> StageBind for StageHandlers<S> {
    fn image(&self, e: El) -> El {
        let lens = self.0.clone();
        e.on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            if let Some(zoom) = lens(s) {
                zoom.drag(d, tx);
            }
        })
    }

    fn stage(&self, e: El) -> El {
        let (wheel_lens, magnify_lens) = (self.0.clone(), self.0.clone());
        e.on_wheel(move |s: &mut S, ev, tx| wheel_lens(s).is_some_and(|z| z.wheel(ev, tx)))
            .on_magnify(move |s: &mut S, ev, tx| magnify_lens(s).is_some_and(|z| z.magnify(ev, tx)))
    }

    fn layout(&self, e: El) -> El {
        let lens = self.0.clone();
        e.on_layout_tx(move |s: &mut S, r: [f32; 4], tx: &mut Tx| {
            if let Some(zoom) = lens(s) {
                zoom.observe_layout(r, tx);
            }
        })
    }

    fn action(&self, b: IconButton, f: fn(&mut StageZoom, &mut Tx)) -> IconButton {
        let lens = self.0.clone();
        b.on_press(move |s: &mut S, tx: &mut Tx| {
            if let Some(zoom) = lens(s) {
                f(zoom, tx);
            }
        })
    }
}

struct StageCore {
    natural: [f32; 2],
    image: El,
    grows: bool,
    icons: Option<[&'static Icon; 3]>,
    labels: Option<[String; 4]>,
    backdrop_fill: Option<rune::Color>,
    bar_fill: Option<rune::Color>,
    bar_border: Option<(f32, rune::Color)>,
}

impl StageCore {
    fn new(natural: [f32; 2], image: El) -> StageCore {
        StageCore {
            natural,
            image,
            grows: false,
            icons: None,
            labels: None,
            backdrop_fill: None,
            bar_fill: None,
            bar_border: None,
        }
    }

    fn build(self, zoom: &StageZoom, k: &Kit, size: Option<[f32; 2]>, bind: &dyn StageBind) -> El {
        let izm = k.image_zoom_metrics();
        let auto = size.is_none();
        let size = size.or(zoom.auto_size).unwrap_or([0.0, 0.0]);
        let [x, y, w, h] = zoom.measure(size, self.natural, self.grows);
        let controls = self.controls(zoom, k, izm, bind);
        let cursor = match (zoom.zoomed(), zoom.gesture) {
            (true, StageGesture::Panning { .. }) => Cursor::Grabbing,
            (true, _) => Cursor::Grab,
            _ => Cursor::Default,
        };
        let backdrop_fill = self.backdrop_fill.or(izm.stage_backdrop_fill).unwrap_or(k.c.layer_01);
        let mut image_box = self.image.absolute(x, y).size(w, h).live_offset(&zoom.live_pan).cursor(cursor);
        if auto {
            image_box = image_box.instant_changes();
        }
        let image = bind.image(image_box);
        let mut stage = el().key("artifact-stage").w_full().grow(1.0).min_h(0.0).fill(backdrop_fill).clip_soft(0.0);
        if auto {
            stage = bind.layout(stage.h_full().min_w(0.0));
        }
        bind.stage(stage)
            .child(image)
            .child(controls)
    }

    /// `PreviewControls`: zoom in, zoom out and fit, in a raised box at the bottom right.
    fn controls(&self, zoom: &StageZoom, k: &Kit, izm: crate::ImageZoomMetrics, bind: &dyn StageBind) -> El {
        let [zin, zout, fit, group] = self.labels.clone().unwrap_or_else(|| [
            rune::labels::label(rune::Label::ZoomIn),
            rune::labels::label(rune::Label::ZoomOut),
            "Fit".into(),
            "Preview controls".into(),
        ]);
        let glyphs = self.icons.unwrap_or_else(|| default_icons(k));
        let divider = || el().size(0.5, k.text_size(20.0)).mx(4.0).fill(k.c.border_base).a11y_hidden();
        let button = |glyph: &'static Icon, label: String, disabled: bool, f: fn(&mut StageZoom, &mut Tx)| {
            bind.action(
                IconButton::new(glyph)
                    .variant(IconButtonVariant::GhostMuted)
                    .control_size(crate::ControlSize::Large)
                    .help(label)
                    .disabled(disabled),
                f,
            )
            .build(k)
        };
        let bar_fill = self.bar_fill.or(izm.stage_bar_fill).unwrap_or(k.c.bg_base);
        let (bw, bc) = self.bar_border.unwrap_or_else(|| {
            (izm.stage_bar_border_width, izm.stage_bar_border_color.unwrap_or(k.c.border_base))
        });
        let mut bar = row().key("preview-controls").role("group").label(group).padding(4.0).center_y()
            .radius(izm.bar_radius).fill(bar_fill);
        if bw > 0.0 && bc.a > 0.0 {
            bar = bar.border(bw, bc);
        }
        bar = crate::shadows(k, bar, &k.elevation.raised);
        bar.pin(None, None, Some(12.0), Some(12.0))
            .child(button(glyphs[0], zin, !zoom.can_zoom_in(), StageZoom::zoom_in))
            .child(divider())
            .child(button(glyphs[1], zout, !zoom.can_zoom_out(), StageZoom::zoom_out))
            .child(divider())
            .child(button(glyphs[2], fit, false, StageZoom::reset))
    }
}

/// Zoom in, zoom out and fit, unless the app sets its own.
fn default_icons(k: &Kit) -> [&'static Icon; 3] {
    [&crate::glyphs::PLUS, k.glyph.dash, &crate::glyphs::FIT]
}

/// The stage: `image` (the app's element drawing the picture) fitted in a pane of `size`
/// points, with the controls at its bottom right.
pub struct Stage<S> {
    core: StageCore,
    handlers: StageHandlers<S>,
}

impl<S: 'static> Stage<S> {
    pub fn new(lens: impl for<'a> Fn(&'a mut S) -> &'a mut StageZoom + 'static, natural: [f32; 2], image: El) -> Stage<S> {
        Self::new_opt(pin_opt_lens(move |s| Some(lens(s))), natural, image)
    }

    /// Like [`Self::new`], except `lens` may return `None` when the [`StageZoom`] is absent (for
    /// example, after a dialog closes or a generation slot is replaced).
    ///
    /// When `lens` returns `None`, drag, layout, and preview-control button handlers do nothing,
    /// wheel and magnify handlers return `false` so outer listeners receive the event, and none
    /// call `Tx::live_only`.
    pub fn new_opt(lens: impl for<'a> Fn(&'a mut S) -> Option<&'a mut StageZoom> + 'static, natural: [f32; 2], image: El) -> Stage<S> {
        Stage { core: StageCore::new(natural, image), handlers: StageHandlers(std::rc::Rc::new(lens)) }
    }

    /// An SVG fits by growing too.
    pub fn grows(mut self, on: bool) -> Self {
        self.core.grows = on;
        self
    }

    /// The zoom in, zoom out and fit glyphs.
    pub fn icons(mut self, zoom_in: &'static Icon, zoom_out: &'static Icon, fit: &'static Icon) -> Self {
        self.core.icons = Some([zoom_in, zoom_out, fit]);
        self
    }

    /// The controls' tooltips and names, and the group's name.
    pub fn labels(mut self, zoom_in: impl Into<String>, zoom_out: impl Into<String>, fit: impl Into<String>, group: impl Into<String>) -> Self {
        self.core.labels = Some([zoom_in.into(), zoom_out.into(), fit.into(), group.into()]);
        self
    }

    /// Overrides the stage canvas backdrop fill (`Kit::metrics.image_zoom` or `k.c.layer_01` by default).
    pub fn backdrop_fill(mut self, color: rune::Color) -> Self {
        self.core.backdrop_fill = Some(color);
        self
    }

    /// Overrides the floating controls bar fill (`Kit::metrics.image_zoom` or `k.c.bg_base` by default).
    pub fn bar_fill(mut self, color: rune::Color) -> Self {
        self.core.bar_fill = Some(color);
        self
    }

    /// Overrides the floating controls bar border width and colour (`0.0` omits the border).
    pub fn bar_border(mut self, width: f32, color: rune::Color) -> Self {
        self.core.bar_border = Some((crate::tokens::metrics::non_neg(width), color));
        self
    }

    /// Builds the stage for an explicit container `size` in points.
    pub fn build(self, zoom: &StageZoom, k: &Kit, size: [f32; 2]) -> El {
        self.core.build(zoom, k, Some(size), &self.handlers)
    }

    /// Builds the stage filling its parent container (`w_full`, `h_full`, `grow(1.0)`) and
    /// measuring its laid-out viewport automatically via layout feedback instead of requiring an
    /// upfront `size`.
    pub fn build_auto(self, zoom: &StageZoom, k: &Kit) -> El {
        self.core.build(zoom, k, None, &self.handlers)
    }
}

#[cfg(test)]
#[path = "stage_tests.rs"]
mod tests;
