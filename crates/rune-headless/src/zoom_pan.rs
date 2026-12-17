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

pub use geometry::{
    CanvasBounds, DEFAULT_MAX_SCALE, DEFAULT_MIN_SCALE, QuarterTurn, ZoomFitMode, ZoomPanGeom,
    ZoomPanView, clamp_axis,
};

/// Default zoom step factor for keyboard zoom (`+`/`-`, √2).
pub const ZOOM_STEP: f32 = std::f32::consts::SQRT_2;

/// Default per-notch zoom multiplier for discrete mouse-wheel magnification (`1.2x` per notch).
pub const DEFAULT_NOTCH_ZOOM_STEP: f32 = 1.2;

/// Pointer travel in points before a canvas press becomes a pan drag.
pub const DRAG_THRESHOLD: f32 = 3.0;

/// Zoom factor for one wheel event of `delta_y` (browser sign: positive scrolls down), clamped
/// so a coarse mouse-wheel notch acts as a controlled step rather than a jump.
pub fn wheel_zoom_factor(delta_y: f32) -> f32 {
    if !delta_y.is_finite() {
        return 1.0;
    }
    (-delta_y.clamp(-30.0, 30.0) / 100.0).exp()
}

/// Zoom factor for one trackpad pinch / magnification event `delta`.
pub fn magnify_zoom_factor(delta: f32) -> f32 {
    if !delta.is_finite() {
        return 1.0;
    }
    (1.0 + delta).max(0.01)
}

/// Zoom factor for a [`MagnifyEvent`], applying discrete reciprocal `notch_step.powf(ticks)`
/// stepping when `e.ticks` is finite and non-zero, or continuous [`magnify_zoom_factor`] when
/// `e.ticks` is `None`, zero, or non-finite.
///
/// Non-finite or `<= 1.0` values for `notch_step` fall back to [`DEFAULT_NOTCH_ZOOM_STEP`].
pub fn magnify_event_zoom_factor(e: MagnifyEvent, notch_step: f32) -> f32 {
    if let Some(ticks) = e.ticks
        && ticks.is_finite()
        && ticks != 0.0
    {
        let step = sanitize_notch_step(notch_step);
        let factor = step.powf(ticks);
        if let Some(valid) = (factor.is_finite() && factor > 0.0).then_some(factor) {
            return valid;
        }
    }
    magnify_zoom_factor(e.delta)
}

/// When pointer drags on the canvas background are allowed to pan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PanDragPolicy {
    /// Pointer drags always pan (subject to [`CanvasBounds`]) (default).
    #[default]
    Always,
    /// Pointer drags pan only while [`ZoomPan::overflows`] is `true`; double-click still fits.
    WhenOverflowing,
    /// Disables pointer drag panning and resets any in-flight gesture to idle immediately.
    Never,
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
            if !to[0].is_finite() || !to[1].is_finite() {
                return Effects::none();
            }
            let threshold = if threshold.is_finite() { threshold.max(0.0) } else { DRAG_THRESHOLD };
            let delta = [to[0] - travel[0], to[1] - travel[1]];
            if !delta[0].is_finite()
                || !delta[1].is_finite()
                || delta == [0.0, 0.0]
                || (!moved && to[0].hypot(to[1]) < threshold)
            {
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

fn sanitize_notch_step(step: f32) -> f32 {
    if step.is_finite() && step > 1.0 { step } else { DEFAULT_NOTCH_ZOOM_STEP }
}

/// One pane's zoom and pan state backed by a [`Live`] offset so panning a held view updates the
/// GPU layer without rebuilding the view (`Tx::live_only`).
pub struct ZoomPan {
    view: ZoomPanView,
    gesture: ZoomPanGesture,
    geom: Cell<ZoomPanGeom>,
    pan: Live<[f32; 2]>,
    wheel_mode: WheelMode,
    rotation: QuarterTurn,
    fit_mode: ZoomFitMode,
    pan_drag_policy: PanDragPolicy,
    notch_zoom_step: f32,
}

impl Default for ZoomPan {
    fn default() -> Self {
        Self {
            view: ZoomPanView::default(),
            gesture: ZoomPanGesture::default(),
            geom: Cell::default(),
            pan: Live::new([0.0, 0.0]),
            wheel_mode: WheelMode::default(),
            rotation: QuarterTurn::default(),
            fit_mode: ZoomFitMode::default(),
            pan_drag_policy: PanDragPolicy::default(),
            notch_zoom_step: DEFAULT_NOTCH_ZOOM_STEP,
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
            .field("rotation", &self.rotation)
            .field("fit_mode", &self.fit_mode)
            .field("pan_drag_policy", &self.pan_drag_policy)
            .field("notch_zoom_step", &self.notch_zoom_step)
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
            geom: Cell::new(geom),
            ..Self::default()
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

    /// Current discrete 90-degree clockwise content rotation (default [`QuarterTurn::Zero`]).
    pub fn rotation(&self) -> QuarterTurn {
        self.rotation
    }

    /// Builder-style discrete rotation configuration.
    pub fn with_rotation(mut self, rotation: QuarterTurn) -> Self {
        self.rotation = rotation;
        self
    }

    /// Sets content rotation to `rotation`, rotating the resolved, clamped pan around the
    /// viewport centre (`Cw90` maps `[px, py]` to `[-py, px]`) and reclamping against rotated
    /// bounds.
    pub fn set_rotation(&mut self, rotation: QuarterTurn, tx: &mut Tx) {
        if rotation == self.rotation {
            return;
        }
        let delta = self.rotation.delta_to(rotation);
        let (resolved_scale, resolved_pan) = self.resolved();
        self.rotation = rotation;
        match self.view {
            ZoomPanView::Fit => {
                self.pan.set([0.0, 0.0]);
            }
            ZoomPanView::Held { .. } => {
                let g = self.geom.get();
                let rotated_pan =
                    g.clamp_pan_rotated(resolved_scale, delta.rotate_vec(resolved_pan), rotation);
                self.view = ZoomPanView::Held { scale: resolved_scale, pan: rotated_pan };
                self.pan.set(rotated_pan);
            }
        }
        tx.instant();
    }

    /// Rotates content 90 degrees clockwise about the viewport centre.
    pub fn rotate_cw(&mut self, tx: &mut Tx) {
        self.set_rotation(self.rotation.cw(), tx);
    }

    /// Rotates content 90 degrees counter-clockwise about the viewport centre.
    pub fn rotate_ccw(&mut self, tx: &mut Tx) {
        self.set_rotation(self.rotation.ccw(), tx);
    }

    /// Current fit sizing mode (default [`ZoomFitMode::Fit`]).
    pub fn fit_mode(&self) -> ZoomFitMode {
        self.fit_mode
    }

    /// Builder-style fit sizing mode configuration.
    pub fn with_fit_mode(mut self, mode: ZoomFitMode) -> Self {
        self.fit_mode = mode;
        self
    }

    /// Sets the fit sizing mode (`Fit` contain vs `Fill` cover) and syncs the live pan offset.
    pub fn set_fit_mode(&mut self, mode: ZoomFitMode, tx: &mut Tx) {
        if self.fit_mode == mode {
            return;
        }
        self.fit_mode = mode;
        self.pan.set(self.resolved().1);
        tx.instant();
    }

    /// Current pointer drag panning policy (default [`PanDragPolicy::Always`]).
    pub fn pan_drag_policy(&self) -> PanDragPolicy {
        self.pan_drag_policy
    }

    /// Builder-style pointer drag panning policy configuration.
    pub fn with_pan_drag_policy(mut self, policy: PanDragPolicy) -> Self {
        self.pan_drag_policy = policy;
        if policy == PanDragPolicy::Never {
            self.gesture = ZoomPanGesture::Idle;
        }
        self
    }

    /// Sets the pointer drag panning policy (resetting any active gesture when set to `Never`).
    pub fn set_pan_drag_policy(&mut self, policy: PanDragPolicy) {
        self.pan_drag_policy = policy;
        if policy == PanDragPolicy::Never {
            self.gesture = ZoomPanGesture::Idle;
        }
    }

    /// Current per-notch magnification multiplier (default [`DEFAULT_NOTCH_ZOOM_STEP`]).
    pub fn notch_zoom_step(&self) -> f32 {
        self.notch_zoom_step
    }

    /// Builder-style per-notch magnification multiplier (values `<= 1.0` or non-finite fall back
    /// to [`DEFAULT_NOTCH_ZOOM_STEP`]).
    pub fn with_notch_zoom_step(mut self, step: f32) -> Self {
        self.notch_zoom_step = sanitize_notch_step(step);
        self
    }

    /// Sets the per-notch magnification multiplier for discrete `MagnifyEvent::ticks` stepping.
    pub fn set_notch_zoom_step(&mut self, step: f32) {
        self.notch_zoom_step = sanitize_notch_step(step);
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
        self.geom.get().resolve_with(self.view, self.fit_mode, self.rotation)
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
        self.geom.get().content_rect_rotated(scale, pan, self.rotation)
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
        self.geom.get().screen_to_world_rotated(scale, pan, at, self.rotation)
    }

    /// Converts a world-space point to viewport-space coordinates.
    pub fn world_to_screen(&self, at: [f32; 2]) -> [f32; 2] {
        let (scale, pan) = self.resolved();
        self.geom.get().world_to_screen_rotated(scale, pan, at, self.rotation)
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
        let (scale, pan) = self.geom.get().fit_rect_rotated(world_rect, self.rotation);
        self.view = ZoomPanView::Held { scale, pan };
        self.pan.set(pan);
        tx.instant();
    }

    /// Zooms to `scale` (clamped) keeping the world point under `at` (viewport points) fixed.
    pub fn zoom_at(&mut self, scale: f32, at: [f32; 2], tx: &mut Tx) {
        let g = self.geom.get();
        let (from, pan) = self.resolved();
        let Some((next, next_pan)) = g.zoom_about_rotated(from, pan, scale, at, self.rotation)
        else {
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
        if !delta[0].is_finite() || !delta[1].is_finite() {
            return false;
        }
        let (scale, pan) = self.resolved();
        self.hold(scale, [pan[0] + delta[0], pan[1] + delta[1]], tx)
    }

    /// Holds an explicit `(scale, pan)` if it changes the resolved view.
    fn hold(&mut self, scale: f32, pan: [f32; 2], tx: &mut Tx) -> bool {
        if !scale.is_finite() || !pan[0].is_finite() || !pan[1].is_finite() {
            return false;
        }
        let g = self.geom.get();
        let next = (scale, g.clamp_pan_rotated(scale, pan, self.rotation));
        if !next.0.is_finite() || !next.1[0].is_finite() || !next.1[1].is_finite() {
            return false;
        }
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
        (scale, geom.content_origin_rotated(scale, self.rotation))
    }

    /// True when the canvas can pan (always true for unbounded canvases, or when scaled content
    /// overflows the padded viewport on either axis).
    pub fn overflows(&self) -> bool {
        let (scale, _) = self.resolved();
        self.geom.get().overflows_rotated(scale, self.rotation)
    }

    /// Advances the internal gesture state machine for `event` and executes its effects.
    pub fn step_event(&mut self, event: ZoomPanEvent, tx: &mut Tx) {
        match self.pan_drag_policy {
            PanDragPolicy::Never => {
                self.gesture = ZoomPanGesture::Idle;
                return;
            }
            PanDragPolicy::WhenOverflowing
                if matches!(event, ZoomPanEvent::Moved { .. }) && !self.overflows() =>
            {
                return;
            }
            PanDragPolicy::Always | PanDragPolicy::WhenOverflowing => {}
        }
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
        self.zoom_at(
            self.scale() * magnify_event_zoom_factor(e, self.notch_zoom_step),
            [e.x, e.y],
            tx,
        );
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
