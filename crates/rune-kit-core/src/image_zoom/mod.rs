//! Zooming and panning an image (`@opencode/ui` `image-preview`): the full-window preview with
//! its zoom bar (−, the level, +, close), and [`Stage`], a pane's image with `PreviewControls`.
//!
//! In the preview a pinch or Ctrl + wheel zooms about the pointer, a wheel pans, a drag pans a
//! zoomed image, a double-click zooms to 100% (twice the fit for an image not much larger than
//! its fit) and back, and ⌘ + / ⌘ − step by √2 about the middle while ⌘ 0 and 0 fit it again.
//! Steps, the double-click and fit glide on a 0.3 s spring; the hand moves it at once. Zoomed
//! in, the first Escape fits it. A click on the backdrop closes it.
//!
//! The app owns an [`ImageZoom`] and hands [`Preview`] a lens to it. While a glide runs it asks
//! for frames: call [`ImageZoom::poll`] from the app's poll.
//!
//! ```
//! # use rune::{Pixels, el};
//! # use rune_kit_core::{ImageZoom, Kit, Preview};
//! # struct Photo(Pixels);
//! # impl Photo { fn size(&self) -> [f32; 2] { [100.0, 100.0] } fn pixels(&self) -> &Pixels { &self.0 } }
//! # struct App { zoom: ImageZoom, viewing: Option<usize> }
//! # let s = App { zoom: ImageZoom::new(), viewing: Some(0) };
//! # let image = Photo(Pixels::new());
//! # let kit = Kit::neutral(true);
//! # let window = [800.0, 600.0];
//! # let reduced_motion = false;
//! # let _ =
//! Preview::new(|s: &mut App| &mut s.zoom, image.size(), el().pixels(image.pixels()))
//!     .on_close(|s: &mut App, _tx| s.viewing = None)
//!     .build(&s.zoom, &kit, window, reduced_motion)
//! # ;
//! ```

pub(crate) mod controls;
mod frame;
pub mod gesture;
mod glide;
pub mod math;
mod pane;
mod stage;

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use rune::{Color, Cursor, Drag, El, Icon, Key, KeyEvent, Live, Phase, Tx, el};

use crate::{Button, IconButton, Kit};
use controls::{ControlsBind, ControlsConfig, PAD, band, root_el};
#[cfg(test)]
use controls::default_icons;
use gesture::{Effect, Event, Gesture, State};
use glide::Glide;
use math::{FIT_VIEW, STEP, ZoomBounds, ZoomView};

pub use controls::{CLOSE_KEY, KEY};
pub use frame::PreviewFrame;
pub use pane::ImagePane;
pub use stage::{Stage, StageZoom};

/// Ignore sub-half-point container size jitter (matches `El::on_layout`'s report threshold).
const AUTO_SIZE_EPS: f32 = 0.5;

/// One preview's zoom: its gestures and the springs that hold the view.
pub struct ImageZoom {
    state: State,
    glide: Cell<Glide>,
    /// What the last view measured: the fitted image and its viewport, and how far the fit
    /// shrinks the image.
    bounds: Cell<ZoomBounds>,
    fit_ratio: Cell<f32>,
    reduced_motion: Cell<bool>,
    /// Last positive container size observed by [`Preview::build_auto`].
    auto_size: Option<[f32; 2]>,
    /// The resolved pan, which the image draws offset by.
    pan: Live<[f32; 2]>,
}

impl Default for ImageZoom {
    fn default() -> ImageZoom {
        ImageZoom {
            state: State::default(),
            glide: Cell::default(),
            bounds: Cell::default(),
            fit_ratio: Cell::default(),
            reduced_motion: Cell::default(),
            auto_size: None,
            pan: Live::new([0.0, 0.0]),
        }
    }
}

impl ImageZoom {
    pub fn new() -> ImageZoom { ImageZoom::default() }

    /// The view as it shows now.
    pub fn view(&self) -> ZoomView { self.glide.get().shown() }

    /// The zoom as a percentage of the image's natural size, as the zoom bar shows it.
    pub fn level(&self) -> u32 { math::level_percent(self.view().scale, self.fit_ratio.get()) }

    /// Whether the image shows above fit.
    pub fn zoomed(&self) -> bool { self.view().scale > 1.0 }

    /// Zoomed in (or on its way there), the first Escape zooms back out instead of closing.
    pub fn owns_escape(&self) -> bool { self.glide.get().goal().scale > 1.0 }

    /// Whether a pan holds the pointer.
    pub fn dragging(&self) -> bool { gesture::dragging(&self.state) }

    /// Whether a glide runs: `poll` does nothing otherwise, so a caller that polls every frame
    /// can skip it (and the write it takes).
    pub fn gliding(&self) -> bool { matches!(self.state, State::Gliding { .. }) }

    /// Steps a glide to the frame clock `now`. True while one runs (the view must run again);
    /// it asks `tx` for the next frame until it lands. The image lands each frame on its own
    /// (`El::instant_changes`), so `tx` stays animated: an app that closes the preview in the
    /// same frame still flies or fades it out.
    pub fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        let State::Gliding { gesture, last } = self.state else { return false };
        if !now.is_finite() { return false; }
        let dt = if last.is_finite() { (now - last).min(0.1) } else { 0.0 };
        let moving = self.glide.get_mut().step(dt);
        self.sync_pan();
        self.state = State::Gliding { gesture, last: now };
        if moving {
            tx.wake_after(Duration::ZERO);
        } else {
            let zoomed = self.zoomed();
            self.run(Event::GlideSettled { zoomed }, tx);
        }
        true
    }

    /// Live pan offset binding for custom chrome (`.live_offset(zoom.pan_live())`). Managed by
    /// [`ImageZoom`]; prefer [`Self::pan_by`] over mutating directly.
    pub fn pan_live(&self) -> &Live<[f32; 2]> { &self.pan }

    /// Current displayed scale relative to fit (`1.0` at fit).
    pub fn scale(&self) -> f32 { self.view().scale }

    /// Current clamped pan offset `[x, y]` in points from the viewport centre.
    pub fn offset(&self) -> [f32; 2] {
        let v = math::clamp_view(self.view(), &self.bounds.get());
        [v.x, v.y]
    }

    /// Smallest allowed fit-relative scale (`1.0`).
    pub fn min_scale(&self) -> f32 { 1.0 }

    /// Largest allowed fit-relative scale from the last [`Self::measure`] (at least `1.0`).
    pub fn max_scale(&self) -> f32 { self.bounds.get().max_scale.max(1.0) }

    /// Whether the target scale is below [`Self::max_scale`].
    pub fn can_zoom_in(&self) -> bool { self.glide.get().goal().scale < self.max_scale() }

    /// Whether the target scale is above [`Self::min_scale`].
    pub fn can_zoom_out(&self) -> bool { self.glide.get().goal().scale > 1.0 }

    /// Last flex-measured container size observed by [`Preview::build_auto`], if any.
    pub fn measured_size(&self) -> Option<[f32; 2]> { self.auto_size }

    /// Sets whether eased zoom actions (`zoom_in`, `zoom_out`, `fit`, `actual_size`, double-click)
    /// snap immediately instead of springing.
    pub fn set_reduced_motion(&self, reduced_motion: bool) { self.reduced_motion.set(reduced_motion); }

    /// Back to fit at once, as a new image opens. Preserves any flex-measured container size from
    /// [`Preview::build_auto`] so switching images in place keeps the viewport dimensions.
    pub fn reset(&mut self) {
        let auto_size = self.auto_size;
        *self = ImageZoom::default();
        self.auto_size = auto_size;
    }

    fn sync_pan(&self) -> ZoomView {
        let v = math::clamp_view(self.view(), &self.bounds.get());
        self.pan.set([v.x, v.y]);
        v
    }

    /// ⌘ + and the + button: √2 times the destination, about the middle.
    pub fn zoom_in(&mut self, tx: &mut Tx) { self.step_by(STEP, tx) }

    /// ⌘ − and the − button.
    pub fn zoom_out(&mut self, tx: &mut Tx) { self.step_by(1.0 / STEP, tx) }

    /// ⌘ 0, 0, the level button and a double-click on a zoomed image.
    pub fn fit(&mut self, tx: &mut Tx) {
        let target = math::clamp_view(FIT_VIEW, &self.bounds.get());
        self.ease(target, tx)
    }

    /// Zooms to 100% of the image's natural pixel size (1:1) about the viewport centre, clamped
    /// to `[min_scale, max_scale]`. Eases unless reduced motion is active.
    pub fn actual_size(&mut self, tx: &mut Tx) {
        let fit = self.fit_ratio.get();
        let target = if fit > 0.0 { (1.0 / fit).min(self.max_scale()) } else { 1.0 };
        let b = self.bounds.get();
        let goal = math::clamp_view(self.glide.get().goal(), &b);
        self.ease(math::zoom_at(goal, target, [0.0, 0.0], &b), tx);
    }

    /// Zooms directly to `scale` (relative to fit, clamped to `[min_scale, max_scale]`) keeping
    /// body-local point `at` pinned under the pointer. Ignores `NaN` scale or non-finite `at`.
    pub fn zoom_at(&mut self, scale: f32, at: [f32; 2], tx: &mut Tx) {
        if scale.is_nan() || !at[0].is_finite() || !at[1].is_finite() {
            return;
        }
        let b = self.bounds.get();
        let v = math::clamp_view(self.view(), &b);
        let to = math::zoom_at(v, scale, self.centred(at), &b);
        self.follow(to, tx);
    }

    /// Pans directly by `delta` points, clamped to bounds. Updates `pan_live` without rebuilding
    /// the view (`Tx::live_only`) when no glide or scale change is active.
    pub fn pan_by(&mut self, delta: [f32; 2], tx: &mut Tx) {
        if !delta[0].is_finite() || !delta[1].is_finite() {
            return;
        }
        let was_still = !self.gliding();
        let was_dragging = self.dragging();
        let b = self.bounds.get();
        let v = math::clamp_view(self.view(), &b);
        let to = math::pan_by(v, delta, &b);
        self.follow(to, tx);
        if was_still && self.dragging() == was_dragging && to.scale == v.scale {
            tx.live_only();
        }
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

    fn step_by(&mut self, factor: f32, tx: &mut Tx) {
        let b = self.bounds.get();
        let goal = math::clamp_view(self.glide.get().goal(), &b);
        self.ease(math::zoom_at(goal, goal.scale * factor, [0.0, 0.0], &b), tx);
    }

    /// A double-click at `at` (viewport-centre points): 100% about the pointer, or back to fit.
    fn detail(&mut self, at: [f32; 2], tx: &mut Tx) {
        let b = self.bounds.get();
        let goal = math::clamp_view(self.glide.get().goal(), &b);
        if goal.scale > 1.0 { return self.fit(tx); }
        let to = math::zoom_at(goal, math::detail_scale(self.fit_ratio.get()), at, &b);
        self.ease(to, tx);
    }

    /// Pinch, wheel and drag follow the hand directly and take over from an eased zoom.
    fn follow(&mut self, to: ZoomView, tx: &mut Tx) {
        self.run(Event::Follow { zoomed: to.scale > 1.0 }, tx);
        self.glide.set(Glide::snap(to));
        self.sync_pan();
        tx.instant();
    }

    fn ease(&mut self, to: ZoomView, tx: &mut Tx) {
        if self.reduced_motion.get() { return self.follow(to, tx); }
        self.glide.get_mut().set(to);
        self.run(Event::GlideStart { now: tx.clock() }, tx);
    }

    /// Steps the machine and carries out its effects; true when it asks to close.
    fn run(&mut self, event: Event, tx: &mut Tx) -> bool {
        let mut close = false;
        for effect in gesture::step(&mut self.state, event) {
            match effect {
                Effect::Pan([dx, dy]) => {
                    let b = self.bounds.get();
                    let v = math::clamp_view(self.view(), &b);
                    let to = math::pan_by(v, [dx, dy], &b);
                    self.follow(to, tx);
                }
                Effect::Frames => tx.wake_after(Duration::ZERO),
                Effect::Close => close = true,
            }
        }
        close
    }

    /// Measures the preview for a `window` of points showing an image of `natural` pixels
    /// (a pixel a point, shrunk to fit and never grown) and holds the view inside the new
    /// bounds. Returns the body's rect and the fitted size.
    pub fn measure(&self, window: [f32; 2], natural: [f32; 2], band: f32) -> ([f32; 4], [f32; 2]) {
        let ww = if window[0].is_finite() { window[0].max(0.0) } else { 0.0 };
        let wh = if window[1].is_finite() { window[1].max(0.0) } else { 0.0 };
        let band = if band.is_finite() { band.max(0.0) } else { 0.0 };
        let side = (ww * 0.03).clamp(8.0, 36.0);
        let body = [side, band, (ww - 2.0 * side).max(1.0), (wh - 2.0 * band).max(1.0)];
        let [nw, nh] = natural.map(|v| if v.is_finite() { v.max(1.0) } else { 1.0 });
        let k = ((body[2] - 2.0 * PAD).max(1.0) / nw).min((body[3] - 2.0 * PAD).max(1.0) / nh).min(1.0);
        let fitted = [nw * k, nh * k];
        let bounds = ZoomBounds {
            width: fitted[0],
            height: fitted[1],
            viewport_width: body[2],
            viewport_height: body[3],
            max_scale: math::max_scale(k),
            fit_bias: [0.0, 0.0],
        };
        self.apply_measure(k, bounds);
        (body, fitted)
    }

    /// Measures an image of `natural` pixels inside a `pane` of points with fit-only
    /// `[top, right, bottom, left]` `inset` margins (a pixel a point, shrunk to fit and never
    /// grown). Fitted images centre inside the inset rect; zoomed images pan edge-to-edge across
    /// the full pane (`0..pw`, `0..ph`). Returns `([0.0, 0.0, pw, ph], fitted)`.
    pub fn measure_in(
        &self,
        pane: [f32; 2],
        inset: [f32; 4],
        natural: [f32; 2],
    ) -> ([f32; 4], [f32; 2]) {
        let pw = if pane[0].is_finite() { pane[0].max(1.0) } else { 1.0 };
        let ph = if pane[1].is_finite() { pane[1].max(1.0) } else { 1.0 };
        let [top, right, bottom, left] = inset.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
        let [nw, nh] = natural.map(|v| if v.is_finite() { v.max(1.0) } else { 1.0 });
        let avail_w = (pw - left - right).max(1.0);
        let avail_h = (ph - top - bottom).max(1.0);
        let k = (avail_w / nw).min(avail_h / nh).min(1.0);
        let fitted = [nw * k, nh * k];
        let bounds = ZoomBounds {
            width: fitted[0],
            height: fitted[1],
            viewport_width: pw,
            viewport_height: ph,
            max_scale: math::max_scale(k),
            fit_bias: [(left - right) * 0.5, (top - bottom) * 0.5],
        };
        self.apply_measure(k, bounds);
        ([0.0, 0.0, pw, ph], fitted)
    }

    fn apply_measure(&self, fit_ratio: f32, bounds: ZoomBounds) {
        self.fit_ratio.set(fit_ratio);
        self.bounds.set(bounds);
        let mut glide = self.glide.get();
        glide.clamp(&bounds);
        self.glide.set(glide);
        self.sync_pan();
    }

    /// Where the image shows in the body at pan zero, `[x, y, w, h]` from the body's top-left,
    /// syncing the live offset to the clamped pan.
    pub fn image_base_rect(&self, body: [f32; 4], fitted: [f32; 2]) -> [f32; 4] {
        let v = self.sync_pan();
        let scale = math::sanitize_scale(v.scale);
        let w = math::clamp_f32(math::non_neg_f64(fitted[0]) * scale);
        let h = math::clamp_f32(math::non_neg_f64(fitted[1]) * scale);
        let x = math::clamp_f32((math::non_neg_f64(body[2]) - f64::from(w)) * 0.5);
        let y = math::clamp_f32((math::non_neg_f64(body[3]) - f64::from(h)) * 0.5);
        [x, y, w, h]
    }

    /// Whether body-local point `at` lands on the displayed image rather than the backdrop.
    pub fn hits_image(&self, at: [f32; 2]) -> bool {
        if !math::finite_point(at) { return false; }
        let b = self.bounds.get();
        let v = math::clamp_view(self.view(), &b);
        let scale = math::sanitize_scale(v.scale);
        let x = f64::from(at[0]) - math::non_neg_f64(b.viewport_width) * 0.5 - f64::from(v.x);
        let y = f64::from(at[1]) - math::non_neg_f64(b.viewport_height) * 0.5 - f64::from(v.y);
        let hw = f64::from(math::clamp_f32(math::non_neg_f64(b.width) * scale)) * 0.5;
        let hh = f64::from(math::clamp_f32(math::non_neg_f64(b.height) * scale)) * 0.5;
        x.abs() <= hw && y.abs() <= hh
    }

    fn centred(&self, at: [f32; 2]) -> [f32; 2] {
        let b = self.bounds.get();
        [at[0] - b.viewport_width / 2.0, at[1] - b.viewport_height / 2.0]
    }

    /// The preview's keys: ⌘ + (or =), ⌘ − (or _), ⌘ 0 and 0, and Escape, which fits a zoomed
    /// image first. True when Escape asks to close.
    pub fn key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> Option<bool> {
        let m = ev.mods;
        let bare = !m.cmd && !m.ctrl && !m.alt && !m.logo;
        match &ev.key {
            Key::Escape if self.owns_escape() => { self.fit(tx); Some(false) }
            Key::Escape => Some(true),
            Key::Text(t) if bare && t == "0" => { self.fit(tx); Some(false) }
            Key::Command(c) if !m.alt => match c {
                '=' | '+' => { self.zoom_in(tx); Some(false) }
                '-' | '_' => { self.zoom_out(tx); Some(false) }
                '0' => { self.fit(tx); Some(false) }
                _ => None,
            },
            _ => None,
        }
    }

    /// Embedded-pane zoom keys: handles ⌘ + (or =), ⌘ − (or _), ⌘ 0, bare 0, and consumes Escape
    /// only while [`Self::owns_escape`] is true. Returns `false` for Escape when already fitted so
    /// enclosing dialogs and popovers still receive it.
    pub fn pane_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        matches!(self.key(ev, tx), Some(false))
    }

    /// Handles a wheel event on the body: Ctrl/Cmd + wheel zooms about the pointer, plain wheel
    /// (and Ctrl/Cmd + Option + wheel) pans. Ignores non-finite deltas or pointer coordinates.
    pub fn wheel(&mut self, e: rune::WheelEvent, tx: &mut Tx) -> bool {
        let pinch = (e.mods.ctrl || e.mods.cmd) && !e.mods.alt;
        if pinch {
            if !e.dy.is_finite() || !e.x.is_finite() || !e.y.is_finite() {
                tx.live_only();
                return true;
            }
        } else if !e.dx.is_finite() || !e.dy.is_finite() {
            tx.live_only();
            return true;
        }
        let was_still = !self.gliding();
        let was_dragging = self.dragging();
        let b = self.bounds.get();
        let v = math::clamp_view(self.view(), &b);
        let to = if pinch {
            // Off macOS a pinch is a Ctrl + wheel; a browser's wheel runs the other way.
            math::zoom_at(v, v.scale * math::wheel_zoom_factor(-e.dy), self.centred([e.x, e.y]), &b)
        } else {
            math::pan_by(v, [e.dx, e.dy], &b)
        };
        self.follow(to, tx);
        if !pinch && was_still && self.dragging() == was_dragging && to.scale == v.scale {
            tx.live_only();
        }
        true
    }

    /// Handles a pinch-magnify gesture on the body about the gesture's pointer coordinates.
    /// Ignores non-finite deltas or pointer coordinates.
    pub fn magnify(&mut self, e: rune::MagnifyEvent, tx: &mut Tx) -> bool {
        if !e.delta.is_finite() || !e.x.is_finite() || !e.y.is_finite() {
            tx.live_only();
            return true;
        }
        let b = self.bounds.get();
        let v = math::clamp_view(self.view(), &b);
        // A browser's `deltaY`: Ctrl + wheel's own, or what Chromium makes of a macOS pinch.
        let delta_y = if e.wheel { -e.delta * 200.0 } else { -100.0 * (1.0 + e.delta).max(0.01).ln() };
        let factor = math::wheel_zoom_factor(delta_y);
        let to = math::zoom_at(v, v.scale * factor, self.centred([e.x, e.y]), &b);
        self.follow(to, tx);
        true
    }

    /// A press on the body (`on_body`, where a zoomed image pans) or the band around it.
    /// Returns true when the gesture asks to close the preview.
    pub fn press(&mut self, d: &Drag, on_body: bool, tx: &mut Tx) -> bool {
        self.press_inner(d, on_body, true, KEY, tx)
    }

    /// A press inside an embedded pane: focuses `focus_key`, pans when zoomed, and
    /// double-clicks between 100% (or 2×) and fit without ever backdrop-closing.
    pub fn press_pane(&mut self, d: &Drag, focus_key: &str, tx: &mut Tx) {
        let _ = self.press_inner(d, true, false, focus_key, tx);
    }

    fn press_inner(
        &mut self,
        d: &Drag,
        on_body: bool,
        allow_backdrop_close: bool,
        focus_key: &str,
        tx: &mut Tx,
    ) -> bool {
        let at = [d.x, d.y];
        if matches!(d.phase, Phase::Down | Phase::Move) && !math::finite_point(at) {
            tx.live_only();
            return false;
        }
        match d.phase {
            Phase::Down => {
                tx.focus(focus_key, false);
                let on_backdrop = allow_backdrop_close && (!on_body || !self.hits_image(at));
                self.run(Event::PointerDown { on_body, on_backdrop, zoomed: self.zoomed(), at }, tx);
            }
            Phase::Move => {
                let was_still = !self.gliding();
                let was_dragging = self.dragging();
                let was_scale = self.view().scale;
                self.run(Event::PointerMoved { at }, tx);
                if was_still && self.dragging() == was_dragging && self.view().scale == was_scale {
                    tx.live_only();
                }
            }
            Phase::Up if d.cancelled() => { self.run(Event::PointerCancel, tx); }
            Phase::Up => {
                self.run(Event::PointerUp, tx);
                let finite = math::finite_point(at);
                let on_backdrop = finite && allow_backdrop_close && (!on_body || !self.hits_image(at));
                if self.run(Event::Click { on_backdrop }, tx) { return true; }
                if finite && on_body && d.clicks == 2 { self.detail(self.centred(at), tx); }
            }
        }
        if matches!(self.state, State::Still(Gesture::Panning { .. })) { tx.instant(); }
        false
    }
}

type Lens<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut ImageZoom>;
type OnClose<S> = Rc<dyn Fn(&mut S, &mut Tx)>;
type OnKey<S> = Rc<dyn Fn(&mut S, &KeyEvent, &mut Tx) -> bool>;

trait PreviewBind: ControlsBind {
    fn body(&self, e: El) -> El;
    fn root(&self, e: El) -> El;
    fn layout(&self, e: El) -> El;
}

struct PreviewHandlers<S> {
    lens: Lens<S>,
    close: Option<OnClose<S>>,
    key: Option<OnKey<S>>,
}

impl<S: 'static> ControlsBind for PreviewHandlers<S> {
    fn zoom_out(&self, b: IconButton) -> IconButton {
        let lens = self.lens.clone();
        b.on_press(move |s: &mut S, tx: &mut Tx| lens(s).zoom_out(tx))
    }

    fn zoom_in(&self, b: IconButton) -> IconButton {
        let lens = self.lens.clone();
        b.on_press(move |s: &mut S, tx: &mut Tx| lens(s).zoom_in(tx))
    }

    fn fit(&self, b: Button) -> Button {
        let lens = self.lens.clone();
        b.on_press(move |s: &mut S, tx: &mut Tx| lens(s).fit(tx))
    }

    fn close(&self, b: IconButton) -> IconButton {
        let close = self.close.clone();
        b.on_press(move |s: &mut S, tx: &mut Tx| if let Some(c) = &close { c(s, tx); })
    }
}

impl<S: 'static> PreviewBind for PreviewHandlers<S> {
    fn body(&self, e: El) -> El {
        let (drag_lens, wheel_lens, magnify_lens, close) = (self.lens.clone(), self.lens.clone(), self.lens.clone(), self.close.clone());
        e.on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            if drag_lens(s).press(d, true, tx) && let Some(c) = &close { c(s, tx); }
        })
        .on_wheel(move |s: &mut S, ev, tx| wheel_lens(s).wheel(ev, tx))
        .on_magnify(move |s: &mut S, ev, tx| magnify_lens(s).magnify(ev, tx))
    }

    fn root(&self, e: El) -> El {
        let (modal_lens, drag_lens, key_lens) = (self.lens.clone(), self.lens.clone(), self.lens.clone());
        let (dismiss, close, key_close) = (self.close.clone(), self.close.clone(), self.close.clone());
        let first = self.key.clone();
        e.modal_tx(true, move |s: &mut S, tx: &mut Tx| {
            if modal_lens(s).owns_escape() { modal_lens(s).fit(tx) } else if let Some(c) = &dismiss { c(s, tx) }
        })
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            if drag_lens(s).press(d, false, tx) && let Some(c) = &close { c(s, tx); }
        })
        .on_wheel(|_: &mut S, _, _: &mut Tx| true)
        .on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            if first.as_ref().is_some_and(|f| f(s, ev, tx)) { return true; }
            match key_lens(s).key(ev, tx) {
                Some(true) => { if let Some(c) = &key_close { c(s, tx); } true }
                Some(false) => true,
                None => false,
            }
        })
    }

    fn layout(&self, e: El) -> El {
        let lens = self.lens.clone();
        e.on_layout_tx(move |s: &mut S, r: [f32; 4], tx: &mut Tx| {
            lens(s).observe_layout(r, tx);
        })
    }
}

struct PreviewCore {
    natural: [f32; 2],
    image: El,
    format: fn(u32) -> String,
    controls: ControlsConfig,
    pan_cursors: bool,
    label: Option<String>,
    focus_return: Option<String>,
}

impl PreviewCore {
    fn new(natural: [f32; 2], image: El) -> PreviewCore {
        PreviewCore {
            natural,
            image,
            format: |n| format!("{n}%"),
            controls: ControlsConfig::default(),
            pan_cursors: true,
            label: None,
            focus_return: None,
        }
    }

    fn build(self, zoom: &ImageZoom, k: &Kit, window: Option<[f32; 2]>, reduced_motion: bool, bind: &dyn PreviewBind) -> El {
        zoom.reduced_motion.set(reduced_motion);
        let auto = window.is_none();
        let window = window.or(zoom.auto_size).unwrap_or([0.0, 0.0]);
        let (body, fitted) = zoom.measure(window, self.natural, band(k));
        let [x, y, w, h] = zoom.image_base_rect(body, fitted);
        let level = (self.format)(zoom.level());
        let bar_row = self.controls.build_row(Some(level), k, bind);
        let scale = zoom.view().scale;
        // A glide's frames, a pinch and a pan move it to exactly where the view says.
        let image = self.image.absolute(x, y).size(w, h).live_offset(&zoom.pan).radius(k.radius.md * scale).instant_changes();
        let mut body_box = el().key("image-preview-body").absolute(body[0], body[1]).size(body[2], body[3]);
        if auto {
            body_box = body_box.instant_changes();
        }
        let mut body_el = bind.body(body_box).child(image);
        if zoom.zoomed() {
            // A zoomed image fades out across the padding instead of being cut at the edge; a
            // fitted one never reaches it.
            body_el = body_el.clip_fade_linear(PAD, PAD, PAD, PAD);
            if self.pan_cursors {
                body_el = body_el.cursor(if zoom.dragging() { Cursor::Grabbing } else { Cursor::Grab });
            }
        }
        // The preview holds focus, so its keys reach it before the app's (which zoom the window
        // on the same shortcuts) wherever the pointer pressed.
        let root = if auto {
            bind.layout(controls::root_el_auto(self.label, self.focus_return))
        } else {
            root_el(self.label, self.focus_return)
        };
        bind.root(root)
            .child(body_el)
            .child(bar_row)
    }
}

/// The full-window preview over the app's scrim: the image fitted between the bands and the
/// zoom bar under it.
pub struct Preview<S> {
    core: PreviewCore,
    handlers: PreviewHandlers<S>,
}

impl<S: 'static> Preview<S> {
    /// `image` (the app's element drawing the picture, with its key and shared-element id) is
    /// placed and sized here; `natural` is its size in pixels.
    pub fn new(lens: impl for<'a> Fn(&'a mut S) -> &'a mut ImageZoom + 'static, natural: [f32; 2], image: El) -> Preview<S> {
        Preview { core: PreviewCore::new(natural, image), handlers: PreviewHandlers { lens: Rc::new(lens), close: None, key: None } }
    }

    /// Starts an embedded [`ImagePane`] for zooming and panning an image inside an app pane
    /// without modal trapping, scrim, or preview bar chrome.
    pub fn pane(lens: impl for<'a> Fn(&'a mut S) -> &'a mut ImageZoom + 'static, natural: [f32; 2], image: El) -> ImagePane<S> {
        ImagePane::new(lens, natural, image)
    }

    /// How the zoom bar and any [`Self::leading`] / [`Self::trailing`] elements come and go (as
    /// the image flies, or with the scrim).
    pub fn controls_transition(mut self, t: rune::Transition) -> Self {
        self.core.controls.controls = Some(t);
        self
    }

    /// An element flanking the zoom bar on its leading side at an 8-point gap while the zoom bar
    /// stays centred in the window. Shares [`Self::controls_transition`].
    pub fn leading(mut self, el: El) -> Self {
        self.core.controls.leading = Some(el);
        self
    }

    /// An element flanking the zoom bar on its trailing side at an 8-point gap while the zoom bar
    /// stays centred in the window. Shares [`Self::controls_transition`].
    pub fn trailing(mut self, el: El) -> Self {
        self.core.controls.trailing = Some(el);
        self
    }

    /// Overrides the zoom bar pill's fill colour (`Kit.c.layer_01` by default).
    pub fn bar_fill(mut self, color: Color) -> Self {
        self.core.controls.bar_fill = Some(color);
        self
    }

    pub fn on_close(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.handlers.close = Some(Rc::new(f));
        self
    }

    /// Handle a key before the preview's own (the zoom keys and Escape). Return true to consume
    /// it. The preview is a modal, so a handler around it never hears its keys: this is how an
    /// app adds its own, such as arrows that step through a gallery.
    pub fn on_key(mut self, f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.handlers.key = Some(Rc::new(f));
        self
    }

    /// The − and + glyphs (the close button takes the kit's).
    pub fn icons(mut self, minus: &'static Icon, plus: &'static Icon) -> Self {
        self.core.controls.icons = Some([minus, plus]);
        self
    }

    /// Accessible name (`aria-label`) on the preview modal dialog (`"Preview"` when unset or
    /// blank).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.core.label = crate::nonblank(label);
        self
    }

    /// Key of the element that receives keyboard focus when the preview closes
    /// ([`El::focus_return`]). Blank values leave it unset.
    pub fn focus_return(mut self, key: impl Into<String>) -> Self {
        self.core.focus_return = crate::nonblank(key);
        self
    }

    /// Accessible names: zoom out, zoom to fit (also the level's tooltip), zoom in and close.
    pub fn labels(mut self, zoom_out: impl Into<String>, fit: impl Into<String>, zoom_in: impl Into<String>, close: impl Into<String>) -> Self {
        self.core.controls.set_labels(zoom_out, fit, zoom_in, close);
        self
    }

    /// How the level reads, from a whole percentage (`141%` unless set).
    pub fn format_level(mut self, f: fn(u32) -> String) -> Self {
        self.core.format = f;
        self
    }

    /// Whether a zoomed image shows the open hand, and the closed one while it is dragged (CSS
    /// `grab` and `grabbing`). On unless set; off, the preview sets no cursor, so the arrow
    /// shows, as over a fitted image. Dragging pans either way.
    pub fn pan_cursors(mut self, on: bool) -> Self {
        self.core.pan_cursors = on;
        self
    }

    /// The preview over a `window` of points. `reduced_motion` makes steps land at once.
    pub fn build(self, zoom: &ImageZoom, k: &Kit, window: [f32; 2], reduced_motion: bool) -> El {
        self.core.build(zoom, k, Some(window), reduced_motion, &self.handlers)
    }

    /// Builds the preview filling its parent container (`w_full`, `h_full`, `grow(1.0)`) and
    /// measuring its laid-out viewport automatically via layout feedback instead of requiring an
    /// upfront `window` size. `reduced_motion` makes steps land at once.
    pub fn build_auto(self, zoom: &ImageZoom, k: &Kit, reduced_motion: bool) -> El {
        self.core.build(zoom, k, None, reduced_motion, &self.handlers)
    }
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod engine_tests;

#[cfg(test)]
#[path = "preview_tests.rs"]
mod preview_tests;

#[cfg(test)]
#[path = "preview_a11y_tests.rs"]
mod preview_a11y_tests;

#[cfg(test)]
#[path = "pane_tests.rs"]
mod pane_tests;
