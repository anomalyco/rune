//! Headless zoom and pan primitives for both bounded content panes and unbounded infinite
//! canvases (e.g. node-graph editors).
//!
//! Exposes pure view/geometry transforms ([`ZoomPanView`], [`ZoomPanGeom`], [`CanvasBounds`]),
//! coordinate conversions (`screen_to_world` / `world_to_screen`), cursor-anchored zoom clamping,
//! fit-to-bounds, the pointer gesture state machine ([`ZoomPanGesture`], [`ZoomPanEvent`],
//! [`ZoomPanEffect`], [`step_gesture`]), keyboard step decoding ([`decode_zoom_pan_key`]), the
//! live-offset [`ZoomPan`] controller, and [`bind_canvas`] event wiring.

mod geometry;

use std::cell::Cell;
use std::rc::Rc;

use rune::machine::Effects;
use rune::{Drag, DragHandler, El, Key, KeyEvent, KeyHandler, Live, MagnifyEvent, MagnifyHandler, Phase, Tx, WheelEvent, WheelHandler};

pub use geometry::{CanvasBounds, DEFAULT_MAX_SCALE, DEFAULT_MIN_SCALE, ZoomPanGeom, ZoomPanView, clamp_axis};

/// Default zoom step factor for keyboard zoom (`+`/`-`, √2).
pub const ZOOM_STEP: f32 = std::f32::consts::SQRT_2;

/// Pointer travel in points before a canvas press becomes a pan drag.
pub const DRAG_THRESHOLD: f32 = 3.0;

/// Zoom factor for one wheel event of `delta_y` (browser sign: positive scrolls down), clamped
/// so a coarse mouse-wheel notch acts as a controlled step rather than a jump.
pub fn wheel_zoom_factor(delta_y: f32) -> f32 {
    (-delta_y.clamp(-30.0, 30.0) / 100.0).exp()
}

/// Zoom factor for one trackpad pinch / magnification event `delta`.
pub fn magnify_zoom_factor(delta: f32) -> f32 {
    (1.0 + delta).max(0.01)
}

/// How a plain mouse wheel behaves on a [`ZoomPan`] canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WheelMode {
    /// Plain mouse wheel pans; `Ctrl`/`⌘` + wheel zooms around the pointer (default).
    #[default]
    Pan,
    /// Plain mouse wheel zooms around the pointer; `Shift`/`Ctrl`/`⌘` + wheel pans.
    /// `Ctrl+Option+wheel` and two-finger touch pans (`WheelEvent::touch`) always pan.
    Zoom,
}

/// Pointer press state machine on a canvas background: drag pans, double-click fits, cancel restores.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ZoomPanGesture {
    #[default]
    Idle,
    /// A press is down: `travel` is total pointer travel already applied as pan, `moved` turns
    /// true once travel exceeds the drag threshold, and `before` stores the view for cancel restore.
    Pressed { travel: [f32; 2], moved: bool, before: ZoomPanView },
}

impl ZoomPanGesture {
    /// Whether the gesture has crossed the drag threshold and is actively panning.
    pub fn panning(&self) -> bool {
        matches!(self, Self::Pressed { moved: true, .. })
    }
}

/// Input event for [`step_gesture`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ZoomPanEvent {
    Down { view: ZoomPanView },
    /// Total pointer travel since the press went down, in points.
    Moved { travel: [f32; 2] },
    /// The press ended; `clicks` is the click count in the run (`2` for double-click).
    Up { clicks: u32 },
    Cancel,
}

/// Output effect emitted by [`step_gesture`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ZoomPanEffect {
    Pan([f32; 2]),
    Fit,
    /// A cancelled drag restores the view captured on press down.
    Restore(ZoomPanView),
}

/// Advances `state` for `event` using [`DRAG_THRESHOLD`].
pub fn step_gesture(state: &mut ZoomPanGesture, event: ZoomPanEvent) -> Effects<ZoomPanEffect> {
    step_gesture_with_threshold(state, event, DRAG_THRESHOLD)
}

/// Advances `state` for `event` using a custom drag `threshold` (points).
pub fn step_gesture_with_threshold(
    state: &mut ZoomPanGesture,
    event: ZoomPanEvent,
    threshold: f32,
) -> Effects<ZoomPanEffect> {
    match (*state, event) {
        (_, ZoomPanEvent::Down { view }) => {
            *state = ZoomPanGesture::Pressed { travel: [0.0, 0.0], moved: false, before: view };
            Effects::none()
        }
        (ZoomPanGesture::Pressed { travel, moved, before }, ZoomPanEvent::Moved { travel: to }) => {
            let delta = [to[0] - travel[0], to[1] - travel[1]];
            if delta == [0.0, 0.0] || (!moved && to[0].hypot(to[1]) < threshold) {
                return Effects::none();
            }
            *state = ZoomPanGesture::Pressed { travel: to, moved: true, before };
            Effects::one(ZoomPanEffect::Pan(delta))
        }
        (ZoomPanGesture::Pressed { moved, .. }, ZoomPanEvent::Up { clicks }) => {
            *state = ZoomPanGesture::Idle;
            if !moved && clicks == 2 {
                Effects::one(ZoomPanEffect::Fit)
            } else {
                Effects::none()
            }
        }
        (ZoomPanGesture::Pressed { moved, before, .. }, ZoomPanEvent::Cancel) => {
            *state = ZoomPanGesture::Idle;
            if moved {
                Effects::one(ZoomPanEffect::Restore(before))
            } else {
                Effects::none()
            }
        }
        (ZoomPanGesture::Idle, _) => Effects::none(),
    }
}

/// Standard keyboard zoom/fit shortcut decoded by [`decode_zoom_pan_key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ZoomPanKeyAction {
    ZoomIn,
    ZoomOut,
    Fit,
}

/// Decodes `+`/`=`, `-`/`_`, and `0` (bare or with ⌘/Ctrl, ignoring `Alt`).
pub fn decode_zoom_pan_key(ev: &KeyEvent) -> Option<ZoomPanKeyAction> {
    let m = ev.mods;
    if m.alt {
        return None;
    }
    let c = match &ev.key {
        Key::Text(t) if !m.cmd && !m.ctrl && !m.logo => {
            let mut chars = t.chars();
            chars.next().filter(|_| chars.next().is_none())
        }
        Key::Command(c) => Some(*c),
        _ => None,
    };
    match c {
        Some('=' | '+') => Some(ZoomPanKeyAction::ZoomIn),
        Some('-' | '_') => Some(ZoomPanKeyAction::ZoomOut),
        Some('0') => Some(ZoomPanKeyAction::Fit),
        _ => None,
    }
}

/// One pane's zoom and pan state backed by a [`Live`] offset so panning a held view updates the
/// GPU layer without rebuilding the view (`Tx::live_only`).
pub struct ZoomPan {
    view: ZoomPanView,
    gesture: ZoomPanGesture,
    geom: Cell<ZoomPanGeom>,
    pan: Live<[f32; 2]>,
    wheel_mode: WheelMode,
}

impl Default for ZoomPan {
    fn default() -> Self {
        Self {
            view: ZoomPanView::default(),
            gesture: ZoomPanGesture::default(),
            geom: Cell::default(),
            pan: Live::new([0.0, 0.0]),
            wheel_mode: WheelMode::default(),
        }
    }
}

impl std::fmt::Debug for ZoomPan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZoomPan")
            .field("view", &self.view)
            .field("gesture", &self.gesture)
            .field("geom", &self.geom)
            .field("wheel_mode", &self.wheel_mode)
            .finish()
    }
}

impl ZoomPan {
    /// Creates a bounded zoom/pan state starting in [`ZoomPanView::Fit`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an unbounded (infinite canvas) zoom/pan state starting at `scale` `1.0` and pan `[0.0, 0.0]`.
    pub fn new_unbounded() -> Self {
        let geom = ZoomPanGeom { bounds: CanvasBounds::Unbounded, ..ZoomPanGeom::default() };
        Self {
            view: ZoomPanView::Held { scale: 1.0, pan: [0.0, 0.0] },
            gesture: ZoomPanGesture::default(),
            geom: Cell::new(geom),
            pan: Live::new([0.0, 0.0]),
            wheel_mode: WheelMode::default(),
        }
    }

    /// Current plain mouse-wheel behaviour (default [`WheelMode::Pan`]).
    pub fn wheel_mode(&self) -> WheelMode {
        self.wheel_mode
    }

    /// Sets how a plain mouse wheel behaves on this canvas.
    pub fn set_wheel_mode(&mut self, mode: WheelMode) {
        self.wheel_mode = mode;
    }

    /// Builder-style plain mouse-wheel mode configuration.
    pub fn with_wheel_mode(mut self, mode: WheelMode) -> Self {
        self.wheel_mode = mode;
        self
    }

    /// The raw [`ZoomPanView`] state (`Fit` or `Held`).
    pub fn view(&self) -> ZoomPanView {
        self.view
    }

    /// Replaces the view directly and syncs the live pan offset.
    pub fn set_view(&mut self, view: ZoomPanView, tx: &mut Tx) {
        self.view = view;
        self.pan.set(self.resolved().1);
        tx.instant();
    }

    /// The last measured [`ZoomPanGeom`].
    pub fn geom(&self) -> ZoomPanGeom {
        self.geom.get()
    }

    /// Live pan offset binding for attaching to a content element with [`El::live_offset`].
    pub fn pan_live_binding(&self) -> &Live<[f32; 2]> {
        &self.pan
    }

    /// Current resolved scale factor (`1.0` is natural size).
    pub fn scale(&self) -> f32 {
        self.resolved().0
    }

    /// Current resolved `(scale, pan)` pair.
    pub fn resolved(&self) -> (f32, [f32; 2]) {
        self.geom.get().resolve(self.view)
    }

    /// True until the user pans or zooms (and again after [`Self::fit`]).
    pub fn fitted(&self) -> bool {
        self.view == ZoomPanView::Fit
    }

    /// True while a pointer drag is actively panning.
    pub fn panning(&self) -> bool {
        self.gesture.panning()
    }

    /// Drawn content rectangle `[x, y, w, h]` in viewport points.
    pub fn content_rect(&self) -> [f32; 4] {
        let (scale, pan) = self.resolved();
        self.geom.get().content_rect(scale, pan)
    }

    /// Converts a point in viewport coordinates (from top-left) to content coordinates.
    pub fn to_content(&self, at: [f32; 2]) -> [f32; 2] {
        self.screen_to_world(at)
    }

    /// Converts a point in content coordinates to viewport coordinates (from top-left).
    pub fn to_viewport(&self, at: [f32; 2]) -> [f32; 2] {
        self.world_to_screen(at)
    }

    /// Converts a viewport-space point to world-space coordinates.
    pub fn screen_to_world(&self, at: [f32; 2]) -> [f32; 2] {
        let (scale, pan) = self.resolved();
        self.geom.get().screen_to_world(scale, pan, at)
    }

    /// Converts a world-space point to viewport-space coordinates.
    pub fn world_to_screen(&self, at: [f32; 2]) -> [f32; 2] {
        let (scale, pan) = self.resolved();
        self.geom.get().world_to_screen(scale, pan, at)
    }

    /// Fits the content to the pane, refitting on resize until touched again.
    pub fn fit(&mut self, tx: &mut Tx) {
        self.view = ZoomPanView::Fit;
        self.pan.set([0.0, 0.0]);
        tx.instant();
    }

    /// Fits an arbitrary world-space rectangle `[x, y, w, h]` into the padded viewport room and
    /// switches to [`ZoomPanView::Held`].
    pub fn fit_rect(&mut self, world_rect: [f32; 4], tx: &mut Tx) {
        let (scale, pan) = self.geom.get().fit_rect(world_rect);
        self.view = ZoomPanView::Held { scale, pan };
        self.pan.set(pan);
        tx.instant();
    }

    /// Zooms to `scale` (clamped) keeping the world point under `at` (viewport points) fixed.
    pub fn zoom_at(&mut self, scale: f32, at: [f32; 2], tx: &mut Tx) {
        let g = self.geom.get();
        let (from, pan) = self.resolved();
        let Some((next, next_pan)) = g.zoom_about(from, pan, scale, at) else {
            return;
        };
        self.hold(next, next_pan, tx);
    }

    /// Zooms by `factor` about the viewport's centre.
    pub fn zoom_by(&mut self, factor: f32, tx: &mut Tx) {
        let v = self.geom.get().viewport;
        self.zoom_at(self.scale() * factor, [v[0] / 2.0, v[1] / 2.0], tx);
    }

    /// Pans by `delta` viewport points (clamped when bounded). Returns `true` when the view moved.
    pub fn pan_by(&mut self, delta: [f32; 2], tx: &mut Tx) -> bool {
        let (scale, pan) = self.resolved();
        self.hold(scale, [pan[0] + delta[0], pan[1] + delta[1]], tx)
    }

    /// Holds an explicit `(scale, pan)` if it changes the resolved view.
    fn hold(&mut self, scale: f32, pan: [f32; 2], tx: &mut Tx) -> bool {
        let g = self.geom.get();
        let next = (scale, g.clamp_pan(scale, pan));
        if next == self.resolved() {
            return false;
        }
        self.view = ZoomPanView::Held { scale: next.0, pan: next.1 };
        self.pan.set(next.1);
        tx.instant();
        true
    }

    /// Pans a held view via the live offset without rebuilding the view (`Tx::live_only`).
    pub fn pan_live(&mut self, delta: [f32; 2], tx: &mut Tx) -> bool {
        let held = matches!(self.view, ZoomPanView::Held { .. });
        let moved = self.pan_by(delta, tx);
        if moved && held {
            tx.live_only();
        }
        moved
    }

    /// Records the latest measured geometry and returns `(scale, content_origin)` before pan.
    pub fn measure(&self, geom: ZoomPanGeom) -> (f32, [f32; 2]) {
        self.geom.set(geom);
        let (scale, pan) = self.resolved();
        self.pan.set(pan);
        (scale, geom.content_origin(scale))
    }

    /// True when the canvas can pan (always true for unbounded canvases, or when scaled content
    /// overflows the padded viewport on either axis).
    pub fn overflows(&self) -> bool {
        let (scale, _) = self.resolved();
        self.geom.get().overflows(scale)
    }

    /// Advances the internal gesture state machine for `event` and executes its effects.
    pub fn step_event(&mut self, event: ZoomPanEvent, tx: &mut Tx) {
        // The first move of a drag changes the cursor, so it commits a rebuild.
        let panning = self.gesture.panning();
        for effect in step_gesture(&mut self.gesture, event) {
            match effect {
                ZoomPanEffect::Pan(delta) if panning => {
                    self.pan_live(delta, tx);
                }
                ZoomPanEffect::Pan(delta) => {
                    self.pan_by(delta, tx);
                }
                ZoomPanEffect::Fit => self.fit(tx),
                ZoomPanEffect::Restore(view) => self.set_view(view, tx),
            }
        }
    }

    /// Handles a pointer drag event on the canvas background.
    pub fn handle_drag(&mut self, d: &Drag, tx: &mut Tx) {
        match d.phase {
            Phase::Down => self.step_event(ZoomPanEvent::Down { view: self.view }, tx),
            Phase::Move => self.step_event(ZoomPanEvent::Moved { travel: [d.dx, d.dy] }, tx),
            Phase::Up if d.cancelled() => self.step_event(ZoomPanEvent::Cancel, tx),
            Phase::Up => self.step_event(ZoomPanEvent::Up { clicks: d.clicks }, tx),
        }
    }

    /// Handles wheel panning and cursor-anchored zooming using [`Self::wheel_mode`].
    ///
    /// Returns `false` when a pan-mode wheel cannot pan further so an enclosing scroll view may
    /// consume it. Two-finger touch pans (`WheelEvent::touch`) are always claimed.
    pub fn handle_wheel(&mut self, e: WheelEvent, tx: &mut Tx) -> bool {
        self.handle_wheel_with_mode(e, self.wheel_mode, tx)
    }

    /// Like [`Self::handle_wheel`], using an explicit `mode` instead of [`Self::wheel_mode`].
    ///
    /// In [`WheelMode::Pan`] (default), `Ctrl`/`⌘` + wheel zooms around the pointer and plain
    /// wheel pans. In [`WheelMode::Zoom`], a plain mouse wheel zooms around the pointer while
    /// `Shift`/`Ctrl`/`⌘` + wheel pans. In both modes, `Ctrl+Option+wheel` and two-finger touch
    /// scrolls (`WheelEvent::touch`) keep panning.
    pub fn handle_wheel_with_mode(&mut self, e: WheelEvent, mode: WheelMode, tx: &mut Tx) -> bool {
        let should_zoom = match mode {
            WheelMode::Pan => !e.touch && (e.mods.ctrl || e.mods.cmd) && !e.mods.alt,
            WheelMode::Zoom => {
                !e.touch && !e.mods.shift && !e.mods.ctrl && !e.mods.cmd && !e.mods.alt
            }
        };
        if should_zoom {
            self.zoom_at(self.scale() * wheel_zoom_factor(-e.dy), [e.x, e.y], tx);
            return true;
        }
        if self.pan_live([e.dx, e.dy], tx) {
            return true;
        }
        if e.touch {
            tx.live_only();
            return true;
        }
        false
    }

    /// Handles trackpad pinch / magnification using [`Self::wheel_mode`].
    pub fn handle_magnify(&mut self, e: MagnifyEvent, tx: &mut Tx) -> bool {
        self.handle_magnify_with_mode(e, self.wheel_mode, tx)
    }

    /// Like [`Self::handle_magnify`], using an explicit `mode` instead of [`Self::wheel_mode`].
    ///
    /// Native trackpad pinches (`MagnifyEvent::wheel == false`) always zoom around the pointer.
    /// Synthetic `Ctrl+wheel` magnification events (`MagnifyEvent::wheel == true`, emitted on
    /// Windows, Linux, and Web) zoom in [`WheelMode::Pan`] and pan vertically in
    /// [`WheelMode::Zoom`].
    pub fn handle_magnify_with_mode(
        &mut self,
        e: MagnifyEvent,
        mode: WheelMode,
        tx: &mut Tx,
    ) -> bool {
        if e.wheel && mode == WheelMode::Zoom {
            let dy = e.delta * 200.0;
            if dy.is_finite() && dy != 0.0 {
                return self.pan_live([0.0, dy], tx);
            }
            return false;
        }
        self.zoom_at(self.scale() * magnify_zoom_factor(e.delta), [e.x, e.y], tx);
        true
    }

    /// Handles `+`/`=`, `-`/`_`, and `0` keyboard shortcuts (bare or with ⌘/Ctrl).
    pub fn handle_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        match decode_zoom_pan_key(ev) {
            Some(ZoomPanKeyAction::ZoomIn) => self.zoom_by(ZOOM_STEP, tx),
            Some(ZoomPanKeyAction::ZoomOut) => self.zoom_by(1.0 / ZOOM_STEP, tx),
            Some(ZoomPanKeyAction::Fit) => self.fit(tx),
            None => return false,
        }
        true
    }
}

/// Attaches standard drag, wheel, keyboard, and pinch-magnify handlers for a [`ZoomPan`] state
/// onto `pane`, focusing `focus_key` on press down.
pub fn bind_canvas<S: 'static>(
    pane: El,
    lens: Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut ZoomPan>,
    focus_key: String,
) -> El {
    bind_canvas_with_wheel_mode(pane, lens, focus_key, None)
}

/// Like [`bind_canvas`], optionally overriding [`ZoomPan::wheel_mode`] for wheel events.
pub fn bind_canvas_with_wheel_mode<S: 'static>(
    pane: El,
    lens: Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut ZoomPan>,
    focus_key: String,
    wheel_mode: Option<WheelMode>,
) -> El {
    bind_canvas_lens_with_wheel_mode(
        pane,
        Rc::new(crate::pin_lens(move |s| lens(s.downcast::<S>()))),
        focus_key,
        wheel_mode,
    )
}

/// Like [`bind_canvas`], accepting a pre-erased [`crate::Lens<ZoomPan>`] without threading
/// `<S: 'static>`.
pub fn bind_canvas_lens(pane: El, lens: crate::Lens<ZoomPan>, focus_key: String) -> El {
    bind_canvas_lens_with_wheel_mode(pane, lens, focus_key, None)
}

/// Like [`bind_canvas_lens`], optionally overriding [`ZoomPan::wheel_mode`] for wheel events.
pub fn bind_canvas_lens_with_wheel_mode(
    pane: El,
    lens: crate::Lens<ZoomPan>,
    focus_key: String,
    wheel_mode: Option<WheelMode>,
) -> El {
    let (drag_lens, wheel_lens, key_lens, magnify_lens) =
        (lens.clone(), lens.clone(), lens.clone(), lens);
    pane.on_drag_handler(DragHandler::from_erased(move |s, d, tx| {
        if d.phase == Phase::Down {
            tx.focus(focus_key.clone(), false);
        }
        drag_lens(s).handle_drag(d, tx);
    }))
    .on_wheel_handler(WheelHandler::from_erased(move |s, ev, tx| {
        let z = wheel_lens(s);
        let mode = wheel_mode.unwrap_or_else(|| z.wheel_mode());
        z.handle_wheel_with_mode(ev, mode, tx)
    }))
    .on_key_handler(KeyHandler::from_erased(move |s, ev, tx| key_lens(s).handle_key(ev, tx)))
    .on_magnify_handler(MagnifyHandler::from_erased(move |s, ev, tx| {
        let z = magnify_lens(s);
        let mode = wheel_mode.unwrap_or_else(|| z.wheel_mode());
        z.handle_magnify_with_mode(ev, mode, tx)
    }))
}

#[cfg(test)]
#[path = "zoom_pan_tests.rs"]
mod tests;
