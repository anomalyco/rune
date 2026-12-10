//! Headless zoom and pan primitives for both bounded content panes and unbounded infinite
//! canvases (e.g. node-graph editors).
//!
//! Exposes pure view/geometry transforms ([`ZoomPanView`], [`ZoomPanGeom`], [`CanvasBounds`]),
//! coordinate conversions (`screen_to_world` / `world_to_screen`), cursor-anchored zoom clamping,
//! fit-to-bounds, the pointer gesture state machine ([`ZoomPanGesture`], [`ZoomPanEvent`],
//! [`ZoomPanEffect`], [`step_gesture`]), keyboard step decoding ([`decode_zoom_pan_key`]), the
//! live-offset [`ZoomPan`] controller, and [`bind_canvas`] event wiring.

use std::cell::Cell;
use std::rc::Rc;

use rune::machine::Effects;
use rune::{Drag, DragHandler, El, Key, KeyEvent, KeyHandler, Live, MagnifyEvent, MagnifyHandler, Phase, Tx, WheelEvent, WheelHandler};

/// Default zoom step factor for keyboard zoom (`+`/`-`, √2).
pub const ZOOM_STEP: f32 = std::f32::consts::SQRT_2;

/// Pointer travel in points before a canvas press becomes a pan drag.
pub const DRAG_THRESHOLD: f32 = 3.0;

/// Default minimum scale factor.
pub const DEFAULT_MIN_SCALE: f32 = 0.25;

/// Default maximum scale factor.
pub const DEFAULT_MAX_SCALE: f32 = 8.0;

/// Zoom factor for one wheel event of `delta_y` (browser sign: positive scrolls down), clamped
/// so a coarse mouse-wheel notch acts as a controlled step rather than a jump.
pub fn wheel_zoom_factor(delta_y: f32) -> f32 {
    (-delta_y.clamp(-30.0, 30.0) / 100.0).exp()
}

/// Zoom factor for one trackpad pinch / magnification event `delta`.
pub fn magnify_zoom_factor(delta: f32) -> f32 {
    (1.0 + delta).max(0.01)
}

/// Keeps one axis of a scaled item of `size` covering a `viewport` it overflows, and centred in
/// one it fits. Adds `0.0` so `-0.0` normalizes to `0.0`.
pub fn clamp_axis(offset: f32, size: f32, viewport: f32) -> f32 {
    let limit = ((size - viewport) / 2.0).max(0.0);
    offset.clamp(-limit, limit) + 0.0
}

/// Whether a zoom/pan canvas clamps panning to its content bounds or allows free movement in an
/// infinite world plane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CanvasBounds {
    /// Clamps panning so scaled content covers the padded viewport on overflowing axes and stays
    /// centred on axes that fit.
    #[default]
    Bounded,
    /// Leaves panning unclamped in all directions (infinite canvas / node graph editor).
    Unbounded,
}

/// What a zoom/pan viewport holds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ZoomPanView {
    /// Untouched: the content fits the pane, refitting automatically on resize.
    #[default]
    Fit,
    /// Placed manually: `pan` offsets the content's middle from the pane's middle, in viewport points.
    Held { scale: f32, pan: [f32; 2] },
}

/// The content size, viewport size, padding, scale limits, and pan-clamping mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoomPanGeom {
    pub content: [f32; 2],
    pub viewport: [f32; 2],
    pub padding: f32,
    pub min_scale: f32,
    pub max_scale: f32,
    /// Whether `Fit` (and [`Self::fit_rect`]) may scale content above `1.0`.
    pub grows: bool,
    /// Bounded (clamped to content) vs unbounded (infinite canvas) pan behaviour.
    pub bounds: CanvasBounds,
}

impl Default for ZoomPanGeom {
    fn default() -> Self {
        Self {
            content: [1.0; 2],
            viewport: [0.0; 2],
            padding: 0.0,
            min_scale: DEFAULT_MIN_SCALE,
            max_scale: DEFAULT_MAX_SCALE,
            grows: false,
            bounds: CanvasBounds::Bounded,
        }
    }
}

impl ZoomPanGeom {
    /// Creates an unbounded (infinite-plane) geometry for a viewport of `viewport` points.
    pub fn unbounded(viewport: [f32; 2]) -> Self {
        Self { viewport, bounds: CanvasBounds::Unbounded, ..Self::default() }
    }

    /// Padded inner viewport area in which fitted content stays.
    pub fn room(&self) -> [f32; 2] {
        [
            (self.viewport[0] - 2.0 * self.padding).max(1.0),
            (self.viewport[1] - 2.0 * self.padding).max(1.0),
        ]
    }

    /// Clamps `scale` to `[min_scale, max(min_scale, max_scale)]`.
    pub fn clamp_scale(&self, scale: f32) -> f32 {
        scale.clamp(self.min_scale, self.max_scale.max(self.min_scale))
    }

    /// Scale factor that fits `self.content` inside [`Self::room`], respecting `grows` and scale limits.
    pub fn fit_scale(&self) -> f32 {
        let room = self.room();
        let fit = (room[0] / self.content[0].max(1.0)).min(room[1] / self.content[1].max(1.0));
        let fit = if self.grows { fit } else { fit.min(1.0) };
        self.clamp_scale(fit)
    }

    /// Computes `(scale, pan)` fitting an arbitrary world-space rectangle `[x, y, w, h]` into
    /// [`Self::room`], clamped according to `self.bounds` and scale limits.
    pub fn fit_rect(&self, world_rect: [f32; 4]) -> (f32, [f32; 2]) {
        let room = self.room();
        let w = world_rect[2].max(1.0);
        let h = world_rect[3].max(1.0);
        let raw = (room[0] / w).min(room[1] / h);
        let raw = if self.grows { raw } else { raw.min(1.0) };
        let scale = self.clamp_scale(raw);
        let cx = world_rect[0] + world_rect[2] * 0.5;
        let cy = world_rect[1] + world_rect[3] * 0.5;
        let pan = [
            (self.content[0] * 0.5 - cx) * scale + 0.0,
            (self.content[1] * 0.5 - cy) * scale + 0.0,
        ];
        (scale, self.clamp_pan(scale, pan))
    }

    /// Clamps `pan` when [`CanvasBounds::Bounded`], or passes it through unchanged when
    /// [`CanvasBounds::Unbounded`].
    pub fn clamp_pan(&self, scale: f32, pan: [f32; 2]) -> [f32; 2] {
        match self.bounds {
            CanvasBounds::Bounded => {
                let room = self.room();
                [
                    clamp_axis(pan[0], self.content[0] * scale, room[0]),
                    clamp_axis(pan[1], self.content[1] * scale, room[1]),
                ]
            }
            CanvasBounds::Unbounded => [pan[0] + 0.0, pan[1] + 0.0],
        }
    }

    /// Resolves `view` into effective `(scale, pan)` under this geometry's limits.
    pub fn resolve(&self, view: ZoomPanView) -> (f32, [f32; 2]) {
        match view {
            ZoomPanView::Fit => (self.fit_scale(), [0.0, 0.0]),
            ZoomPanView::Held { scale, pan } => {
                let scale = self.clamp_scale(scale);
                (scale, self.clamp_pan(scale, pan))
            }
        }
    }

    /// Top-left position of the scaled content before applying `pan`.
    pub fn content_origin(&self, scale: f32) -> [f32; 2] {
        [
            (self.viewport[0] - self.content[0] * scale) / 2.0,
            (self.viewport[1] - self.content[1] * scale) / 2.0,
        ]
    }

    /// Drawn rectangle `[x, y, w, h]` of `self.content` in viewport points.
    pub fn content_rect(&self, scale: f32, pan: [f32; 2]) -> [f32; 4] {
        let (w, h) = (self.content[0] * scale, self.content[1] * scale);
        [
            self.viewport[0] / 2.0 + pan[0] - w / 2.0,
            self.viewport[1] / 2.0 + pan[1] - h / 2.0,
            w,
            h,
        ]
    }

    /// Converts a point in viewport coordinates (from top-left) to world / content coordinates.
    pub fn screen_to_world(&self, scale: f32, pan: [f32; 2], at: [f32; 2]) -> [f32; 2] {
        let [x, y, _, _] = self.content_rect(scale, pan);
        let denom = if scale.abs() < f32::EPSILON { f32::EPSILON } else { scale };
        [(at[0] - x) / denom, (at[1] - y) / denom]
    }

    /// Converts a point in world / content coordinates to viewport coordinates (from top-left).
    pub fn world_to_screen(&self, scale: f32, pan: [f32; 2], at: [f32; 2]) -> [f32; 2] {
        let [x, y, _, _] = self.content_rect(scale, pan);
        [x + at[0] * scale, y + at[1] * scale]
    }

    /// Computes clamped `(next_scale, next_pan)` keeping the world point under `anchor` (viewport
    /// points from top-left) stationary. Returns `None` when `target_scale` is `NaN`.
    pub fn zoom_about(
        &self,
        from_scale: f32,
        from_pan: [f32; 2],
        target_scale: f32,
        anchor: [f32; 2],
    ) -> Option<(f32, [f32; 2])> {
        if target_scale.is_nan() {
            return None;
        }
        let next = self.clamp_scale(target_scale);
        let denom = if from_scale.abs() < f32::EPSILON { f32::EPSILON } else { from_scale };
        let ratio = next / denom;
        let a = [anchor[0] - self.viewport[0] / 2.0, anchor[1] - self.viewport[1] / 2.0];
        let raw_pan = [
            a[0] - (a[0] - from_pan[0]) * ratio,
            a[1] - (a[1] - from_pan[1]) * ratio,
        ];
        Some((next, self.clamp_pan(next, raw_pan)))
    }

    /// Whether the view can currently pan (always `true` for [`CanvasBounds::Unbounded`], or when
    /// scaled content overflows the padded viewport on either axis for [`CanvasBounds::Bounded`]).
    pub fn overflows(&self, scale: f32) -> bool {
        match self.bounds {
            CanvasBounds::Unbounded => true,
            CanvasBounds::Bounded => {
                let room = self.room();
                self.content[0] * scale > room[0] + 0.5 || self.content[1] * scale > room[1] + 0.5
            }
        }
    }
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
}

impl Default for ZoomPan {
    fn default() -> Self {
        Self {
            view: ZoomPanView::default(),
            gesture: ZoomPanGesture::default(),
            geom: Cell::default(),
            pan: Live::new([0.0, 0.0]),
        }
    }
}

impl std::fmt::Debug for ZoomPan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZoomPan")
            .field("view", &self.view)
            .field("gesture", &self.gesture)
            .field("geom", &self.geom)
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
        }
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

    /// Handles wheel panning and Ctrl/⌘ + wheel cursor-anchored zooming.
    ///
    /// Returns `false` when a plain mouse wheel cannot pan further so an enclosing scroll view
    /// may consume it. Two-finger touch pans (`WheelEvent::touch`) are always claimed.
    pub fn handle_wheel(&mut self, e: WheelEvent, tx: &mut Tx) -> bool {
        if (e.mods.ctrl || e.mods.cmd) && !e.mods.alt {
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

    /// Handles trackpad pinch / magnification zooming anchored at the pointer.
    pub fn handle_magnify(&mut self, e: MagnifyEvent, tx: &mut Tx) -> bool {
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
    bind_canvas_lens(pane, Rc::new(crate::pin_lens(move |s| lens(s.downcast::<S>()))), focus_key)
}

/// Like [`bind_canvas`], accepting a pre-erased [`crate::Lens<ZoomPan>`] without threading
/// `<S: 'static>`.
pub fn bind_canvas_lens(pane: El, lens: crate::Lens<ZoomPan>, focus_key: String) -> El {
    let (drag_lens, wheel_lens, key_lens, magnify_lens) =
        (lens.clone(), lens.clone(), lens.clone(), lens);
    pane.on_drag_handler(DragHandler::from_erased(move |s, d, tx| {
        if d.phase == Phase::Down {
            tx.focus(focus_key.clone(), false);
        }
        drag_lens(s).handle_drag(d, tx);
    }))
    .on_wheel_handler(WheelHandler::from_erased(move |s, ev, tx| wheel_lens(s).handle_wheel(ev, tx)))
    .on_key_handler(KeyHandler::from_erased(move |s, ev, tx| key_lens(s).handle_key(ev, tx)))
    .on_magnify_handler(MagnifyHandler::from_erased(move |s, ev, tx| magnify_lens(s).handle_magnify(ev, tx)))
}

#[cfg(test)]
mod tests {
    use rune::{Key, KeyEvent, Mods, Tx, WheelEvent};

    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn unbounded_canvas_allows_free_pan_and_fits_arbitrary_world_rect() {
        let mut z = ZoomPan::new_unbounded();
        let g = ZoomPanGeom::unbounded([800.0, 600.0]);
        z.measure(g);
        assert!(z.overflows());
        let mut tx = Tx::default();
        assert!(z.pan_by([5000.0, -3200.0], &mut tx));
        assert_eq!(z.resolved().1, [5000.0, -3200.0]);

        // Round-trip screen <-> world conversion at arbitrary pan & zoom.
        let at = [240.0, 180.0];
        let world = z.screen_to_world(at);
        z.zoom_at(2.5, at, &mut tx);
        let after = z.screen_to_world(at);
        assert!(close(world[0], after[0]) && close(world[1], after[1]));
        let back = z.world_to_screen(after);
        assert!(close(back[0], at[0]) && close(back[1], at[1]));

        // Fit arbitrary node-graph bounds [100, 200, 1600, 600] into 800x600 viewport -> scale 0.5.
        z.fit_rect([100.0, 200.0, 1600.0, 600.0], &mut tx);
        assert!(close(z.scale(), 0.5));
        let center_screen = z.world_to_screen([900.0, 500.0]);
        assert!(close(center_screen[0], 400.0) && close(center_screen[1], 300.0));
    }

    #[test]
    fn bounded_canvas_clamps_pan_and_ignores_nan_zoom() {
        let mut z = ZoomPan::new();
        z.measure(ZoomPanGeom {
            content: [400.0, 400.0],
            viewport: [200.0, 200.0],
            padding: 0.0,
            min_scale: 0.5,
            max_scale: 4.0,
            grows: false,
            bounds: CanvasBounds::Bounded,
        });
        assert!(close(z.scale(), 0.5));
        assert!(!z.overflows());
        let mut tx = Tx::default();
        z.zoom_at(f32::NAN, [100.0, 100.0], &mut tx);
        assert!(z.fitted());
        z.zoom_at(100.0, [100.0, 100.0], &mut tx);
        assert!(close(z.scale(), 4.0));
        assert!(z.pan_by([9999.0, -9999.0], &mut tx));
        // 400 * 4 = 1600 in 200 -> max offset is (1600 - 200) / 2 = 700.
        assert_eq!(z.resolved().1, [700.0, -700.0]);
    }

    #[test]
    fn key_decoder_and_wheel_zoom_step() {
        let plain = Mods::default();
        let alt = Mods { alt: true, ..plain };
        let cmd = Mods { cmd: true, ..plain };
        assert_eq!(decode_zoom_pan_key(&KeyEvent { key: Key::Text("+".into()), mods: plain }), Some(ZoomPanKeyAction::ZoomIn));
        assert_eq!(decode_zoom_pan_key(&KeyEvent { key: Key::Text("-".into()), mods: plain }), Some(ZoomPanKeyAction::ZoomOut));
        assert_eq!(decode_zoom_pan_key(&KeyEvent { key: Key::Text("0".into()), mods: plain }), Some(ZoomPanKeyAction::Fit));
        assert_eq!(decode_zoom_pan_key(&KeyEvent { key: Key::Command('='), mods: cmd }), Some(ZoomPanKeyAction::ZoomIn));
        assert_eq!(decode_zoom_pan_key(&KeyEvent { key: Key::Text("+".into()), mods: alt }), None);

        let mut z = ZoomPan::new_unbounded();
        z.measure(ZoomPanGeom::unbounded([400.0, 400.0]));
        let mut tx = Tx::default();
        assert!(z.handle_wheel(WheelEvent::new(30.0, -20.0).at(200.0, 200.0).mods(Mods { ctrl: true, alt: true, ..plain }), &mut tx));
        assert!(close(z.scale(), 1.0));
        assert_eq!(z.resolved().1, [30.0, -20.0]);
        assert!(z.handle_wheel(WheelEvent::new(0.0, 20.0).at(200.0, 200.0).mods(Mods { ctrl: true, ..plain }), &mut tx));
        let after_ctrl = z.scale();
        assert!(after_ctrl > 1.0);
        assert!(z.handle_wheel(WheelEvent::new(0.0, 20.0).at(200.0, 200.0).mods(cmd), &mut tx));
        assert!(z.scale() > after_ctrl);
    }

    #[test]
    fn gesture_threshold_double_click_and_cancel_restore() {
        let mut g = ZoomPanGesture::default();
        assert!(step_gesture(&mut g, ZoomPanEvent::Down { view: ZoomPanView::Fit }).is_empty());
        assert!(step_gesture(&mut g, ZoomPanEvent::Moved { travel: [1.0, 1.0] }).is_empty());
        assert!(!g.panning());
        assert_eq!(
            step_gesture(&mut g, ZoomPanEvent::Moved { travel: [4.0, 0.0] }),
            Effects::one(ZoomPanEffect::Pan([4.0, 0.0]))
        );
        assert!(g.panning());
        assert_eq!(
            step_gesture(&mut g, ZoomPanEvent::Cancel),
            Effects::one(ZoomPanEffect::Restore(ZoomPanView::Fit))
        );
        assert!(!g.panning());
    }
}