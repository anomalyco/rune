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

use crate::{IconButton, IconButtonVariant, Kit};

/// How far a press moves before it pans rather than clicks.
const DRAG_THRESHOLD: f32 = 3.0;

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
            *state = if zoomed { StageGesture::Panning { moved: false, press: at, origin: at } } else { StageGesture::Idle };
            Effects::none()
        }
        (StageGesture::Panning { moved, press, origin }, StageEvent::PointerMoved { at }) => {
            let delta = [at[0] - origin[0], at[1] - origin[1]];
            if delta == [0.0, 0.0] || (!moved && delta[0].hypot(delta[1]) < DRAG_THRESHOLD) { return Effects::none(); }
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
    zoom: f32,
    pan: [f32; 2],
    gesture: StageGesture,
    /// What the last view measured.
    geom: Cell<Geom>,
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
            zoom: 1.0,
            pan: [0.0, 0.0],
            gesture: StageGesture::Idle,
            geom: Cell::new(Geom { fit: 1.0, size: [0.0; 2], natural: [1.0; 2] }),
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
            .finish()
    }
}

impl StageZoom {
    pub fn zoomed(&self) -> bool { self.zoom > 1.0 }

    fn panning(&self) -> bool { matches!(self.gesture, StageGesture::Panning { .. }) }

    fn min_zoom(&self) -> f32 { 0.25f32.min(1.0 / self.geom.get().fit) }

    fn max_zoom(&self) -> f32 { 8.0f32.max(1.0 / self.geom.get().fit) }

    /// Keeps the fitted footprint covered, its letterboxing included.
    fn bound(&self, offset: f32, natural: f32) -> f32 {
        let limit = (natural * self.geom.get().fit * (self.zoom - 1.0) / 2.0).max(0.0);
        offset.clamp(-limit, limit)
    }

    fn clamped_pan(&self) -> [f32; 2] {
        let g = self.geom.get();
        [self.bound(self.pan[0], g.natural[0]), self.bound(self.pan[1], g.natural[1])]
    }

    fn set_pan(&mut self, pan: [f32; 2]) {
        let n = self.geom.get().natural;
        self.pan = [self.bound(pan[0], n[0]), self.bound(pan[1], n[1])];
        self.live_pan.set(self.pan);
    }

    fn set_zoom(&mut self, zoom: f32, pan: [f32; 2], tx: &mut Tx) {
        self.zoom = zoom;
        self.set_pan(pan);
        self.run(StageEvent::ZoomChanged { zoomed: zoom > 1.0 }, tx);
        tx.instant();
    }

    pub fn reset(&mut self, tx: &mut Tx) { self.set_zoom(1.0, [0.0, 0.0], tx) }

    /// Zoom to `zoom` about `at` (points from the stage's top-left).
    fn zoom_at(&mut self, zoom: f32, at: [f32; 2], tx: &mut Tx) {
        if zoom.is_nan() { return; }
        let next = zoom.clamp(self.min_zoom(), self.max_zoom());
        let ratio = next / self.zoom;
        let size = self.geom.get().size;
        let pan = self.clamped_pan();
        let a = [at[0] - size[0] / 2.0, at[1] - size[1] / 2.0];
        self.set_zoom(next, [a[0] - (a[0] - pan[0]) * ratio, a[1] - (a[1] - pan[1]) * ratio], tx);
    }

    pub fn zoom_by(&mut self, factor: f32, tx: &mut Tx) {
        let size = self.geom.get().size;
        self.zoom_at(self.zoom * factor, [size[0] / 2.0, size[1] / 2.0], tx);
    }

    fn run(&mut self, event: StageEvent, tx: &mut Tx) -> Option<[f32; 2]> {
        let mut toggle = None;
        for effect in stage_step(&mut self.gesture, event) {
            match effect {
                StageEffect::Pan([dx, dy]) => {
                    let pan = self.clamped_pan();
                    self.set_pan([pan[0] + dx, pan[1] + dy]);
                    tx.instant();
                }
                StageEffect::Toggle => toggle = Some([0.0, 0.0]),
            }
        }
        toggle
    }

    /// The image's pan-zero rect in the stage, `[x, y, w, h]`.
    fn base_rect(&self) -> [f32; 4] {
        let g = self.geom.get();
        let (w, h) = (g.natural[0] * g.fit * self.zoom, g.natural[1] * g.fit * self.zoom);
        [(g.size[0] - w) / 2.0, (g.size[1] - h) / 2.0, w, h]
    }

    /// Takes the build's measures, syncs the live offset to the clamped pan, and returns the
    /// image's pan-zero rect `[x, y, w, h]`.
    fn measure(&self, geom: Geom) -> [f32; 4] {
        self.geom.set(geom);
        self.live_pan.set(self.clamped_pan());
        self.base_rect()
    }

    /// The image's rect in the stage including pan, `[x, y, w, h]`.
    fn rect(&self) -> [f32; 4] {
        let [x, y, w, h] = self.base_rect();
        let pan = self.clamped_pan();
        [x + pan[0], y + pan[1], w, h]
    }

    fn drag(&mut self, d: &Drag, tx: &mut Tx) {
        let was_zoom = self.zoom;
        let was_panning = self.panning();
        let at = match (d.phase, self.gesture) {
            (Phase::Move | Phase::Up, StageGesture::Panning { press, .. }) => [press[0] + d.dx, press[1] + d.dy],
            _ => {
                let [x, y, _, _] = self.rect();
                [x + d.x, y + d.y]
            }
        };
        match d.phase {
            Phase::Down => { self.run(StageEvent::PointerDown { zoomed: self.zoomed(), at }, tx); }
            Phase::Move => { self.run(StageEvent::PointerMoved { at }, tx); }
            Phase::Up if d.cancelled() => { self.run(StageEvent::PointerCancel, tx); }
            Phase::Up => {
                self.run(StageEvent::PointerUp, tx);
                if self.run(StageEvent::Click, tx).is_some() {
                    if self.zoom != 1.0 { self.reset(tx) } else { self.zoom_at(1.0 / self.geom.get().fit, at, tx) }
                }
            }
        }
        // Only zoom or cursor changes (`Panning` entered/left) change what `StageCore::build` outputs;
        // active drag moves update only `live_pan`.
        if self.zoom == was_zoom && self.panning() == was_panning {
            tx.live_only();
        }
    }

    fn wheel(&mut self, e: rune::WheelEvent, tx: &mut Tx) -> bool {
        let pinch = (e.mods.ctrl || e.mods.cmd) && !e.mods.alt;
        if !pinch && self.zoom <= 1.0 {
            if e.touch { tx.live_only(); }
            return e.touch;
        }
        if pinch {
            // A browser's delta runs the other way.
            self.zoom_at(self.zoom * super::math::wheel_zoom_factor(-e.dy), [e.x, e.y], tx);
        } else {
            let pan = self.clamped_pan();
            self.set_pan([pan[0] + e.dx, pan[1] + e.dy]);
            tx.instant();
            tx.live_only();
        }
        true
    }

    fn magnify(&mut self, e: rune::MagnifyEvent, tx: &mut Tx) -> bool {
        self.zoom_at(self.zoom * (1.0 + e.delta).max(0.01), [e.x, e.y], tx);
        true
    }
}

type Lens<S> = std::rc::Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut StageZoom>;

trait StageBind {
    fn image(&self, e: El) -> El;
    fn stage(&self, e: El) -> El;
    fn action(&self, b: IconButton, f: fn(&mut StageZoom, &mut Tx)) -> IconButton;
}

struct StageHandlers<S>(Lens<S>);

impl<S: 'static> StageBind for StageHandlers<S> {
    fn image(&self, e: El) -> El {
        let lens = self.0.clone();
        e.on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| lens(s).drag(d, tx))
    }

    fn stage(&self, e: El) -> El {
        let (wheel_lens, magnify_lens) = (self.0.clone(), self.0.clone());
        e.on_wheel(move |s: &mut S, ev, tx| wheel_lens(s).wheel(ev, tx))
            .on_magnify(move |s: &mut S, ev, tx| magnify_lens(s).magnify(ev, tx))
    }

    fn action(&self, b: IconButton, f: fn(&mut StageZoom, &mut Tx)) -> IconButton {
        let lens = self.0.clone();
        b.on_press(move |s: &mut S, tx: &mut Tx| f(lens(s), tx))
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

    fn build(self, zoom: &StageZoom, k: &Kit, size: [f32; 2], bind: &dyn StageBind) -> El {
        let izm = k.image_zoom_metrics();
        let [nw, nh] = self.natural.map(|v| v.max(1.0));
        let fit = (if self.grows { f32::INFINITY } else { 1.0 })
            .min((size[0] - 48.0).max(1.0) / nw)
            .min((size[1] - 48.0).max(1.0) / nh);
        let [x, y, w, h] = zoom.measure(Geom { fit, size, natural: [nw, nh] });
        let controls = self.controls(zoom, k, izm, bind);
        let cursor = match (zoom.zoomed(), zoom.gesture) {
            (true, StageGesture::Panning { .. }) => Cursor::Grabbing,
            (true, _) => Cursor::Grab,
            _ => Cursor::Default,
        };
        let backdrop_fill = self.backdrop_fill.or(izm.stage_backdrop_fill).unwrap_or(k.c.layer_01);
        let image = bind.image(self.image.absolute(x, y).size(w, h).live_offset(&zoom.live_pan).cursor(cursor));
        bind.stage(el().key("artifact-stage").w_full().grow(1.0).min_h(0.0).fill(backdrop_fill).clip_soft(0.0))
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
            .child(button(glyphs[0], zin, zoom.zoom >= zoom.max_zoom(), |z, tx| z.zoom_by(1.25, tx)))
            .child(divider())
            .child(button(glyphs[1], zout, zoom.zoom <= zoom.min_zoom(), |z, tx| z.zoom_by(1.0 / 1.25, tx)))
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

    pub fn build(self, zoom: &StageZoom, k: &Kit, size: [f32; 2]) -> El {
        self.core.build(zoom, k, size, &self.handlers)
    }
}

#[cfg(test)]
#[path = "stage_tests.rs"]
mod tests;
