//! A resizable, collapsible pane's state, owned by the app so it can persist it, and how
//! panes move: [`PaneMotion`] for docking, [`SidebarPeek`] for a closed sidebar's peek.

use std::time::Duration;

use rune::{Anim, Curve, Easing, KeyEvent, Spring, Velocity};

use rune_headless::split_drag::{
    self, DragDirection, SplitDragConfig, SplitDragEffect, SplitDragEvent, SplitDragState,
};

use crate::Kit;
use crate::grip::Grip;

/// A side pane's width and whether it shows: a sidebar's or an inspector's. The app owns it
/// (a field of its state), so it can save the width and restore it with [`PaneState::new`].
/// Widths are whole points within the pane's range.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaneState {
    width: f32,
    /// Open or closed, and where a peek stands: one state, so an open pane can't be peeking.
    dock: Dock,
    min: f32,
    max: f32,
    /// A drag on its edge, from the width and openness it started at; a drag that collapses the
    /// pane goes on holding it.
    grip: Grip<GripDrag>,
    /// The width and the width it was made with (the default), as asked, before clamping, so a
    /// later `range` can widen to them.
    asked: [f32; 2],
    /// Whether dragging below half the minimum width collapses the pane (default `true`).
    auto_collapse: bool,
    /// Snap distance in points around the default width and any detents (`0.0` disables snapping).
    snap: f32,
    /// Additional app-given snap widths in points (first `detent_len` entries are active).
    detents: [f32; Self::MAX_DETENTS],
    detent_len: u8,
}

/// Active resize gesture on a pane's edge, plus its starting openness for cancel rollback.
#[derive(Clone, Copy, Debug, PartialEq)]
struct GripDrag {
    state: SplitDragState,
    open: bool,
    collapsed_other: bool,
}

/// Where a closed sidebar's peek stands. Kept after it ends, so the view knows which way the
/// sidebar left: sliding out of a peek, or closing from docked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Peek {
    /// Not peeked since it last closed.
    None,
    /// Floating over the content.
    Shown,
    /// Sliding back out of a peek (or out of it already).
    Left,
    /// Docked from a peek: open, and still raised over the content until it closes again.
    Docked,
}

/// Open (`from_peek` when it docked from a peek, and so still floats over the content until it
/// closes; `narrow_peek` and `narrow_dock` when `SplitView::main_min_width` suppresses the pane),
/// or closed with its peek resting, shown, or sliding away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dock {
    Open {
        from_peek: bool,
        narrow_peek: ClosedPeek,
        narrow_dock: bool,
    },
    Closed(ClosedPeek),
}

#[derive(Clone, Copy, Debug, Eq)]
enum ClosedPeek {
    Rest,
    /// Bitmask of the peeking sidebar's surfaces currently holding the pointer
    /// (`PEEK_HOLD`, `PEEK_PANE`, `PEEK_TOGGLE`).
    Shown(u8),
    Left,
}

impl PartialEq for ClosedPeek {
    fn eq(&self, other: &Self) -> bool {
        matches!((self, other), (Self::Rest, Self::Rest) | (Self::Shown(_), Self::Shown(_)) | (Self::Left, Self::Left))
    }
}

impl PaneState {
    /// Range of a sidebar unless set: 160 to 480 points.
    pub const MIN: f32 = 160.0;
    pub const MAX: f32 = 480.0;
    /// Maximum number of additional snap detents stored inline without heap allocation.
    pub const MAX_DETENTS: usize = SplitDragConfig::MAX_DETENTS;

    /// An open pane `width` points wide, which double-clicking its edge also returns to.
    pub fn new(width: f32) -> PaneState {
        let width = if width.is_finite() {
            width
        } else if width.is_sign_positive() && width.is_infinite() {
            Self::MAX
        } else {
            Self::MIN
        };
        let mut p = PaneState {
            width,
            dock: Dock::Open { from_peek: false, narrow_peek: ClosedPeek::Rest, narrow_dock: false },
            min: Self::MIN,
            max: Self::MAX,
            grip: Grip::Idle,
            asked: [width; 2],
            auto_collapse: true,
            snap: 0.0,
            detents: [0.0; Self::MAX_DETENTS],
            detent_len: 0,
        };
        p.clamp();
        p
    }
    /// Its width range. The width and the default clamp into it, from the values given to
    /// [`Self::new`] and [`Self::with_width`], so `new(640.0).range(360.0, 960.0)` is 640.
    pub fn range(mut self, min: f32, max: f32) -> Self {
        self.min = if min.is_finite() { min.max(1.0) } else { Self::MIN };
        self.max = if max.is_nan() { Self::MAX.max(self.min) } else { max.max(self.min) };
        self.width = self.asked[0];
        self.clamp();
        self
    }
    /// Starts collapsed (a saved state, or an inspector that opens on demand).
    pub fn collapsed(mut self) -> Self {
        self.dock = Dock::Closed(ClosedPeek::Rest);
        self
    }
    /// A saved width, clamped and rounded (the width it starts with; the default stays).
    pub fn with_width(mut self, width: f32) -> Self {
        if width.is_finite() {
            self.asked[0] = width;
        }
        self.set_width(width);
        self
    }
    /// Controls whether dragging the resize grip below half the minimum width collapses the pane
    /// (default `true`). When `false`, drags clamp cleanly at `min_width`.
    pub fn auto_collapse(mut self, enabled: bool) -> Self {
        self.auto_collapse = enabled;
        self
    }
    /// Updates whether dragging below half the minimum width collapses the pane.
    pub fn set_auto_collapse(&mut self, enabled: bool) {
        self.auto_collapse = enabled;
    }
    /// Whether dragging below half the minimum width collapses the pane.
    pub fn auto_collapse_enabled(&self) -> bool {
        self.auto_collapse
    }
    /// Snaps dragged widths within `threshold` points (inclusive) of [`Self::default_width`] or
    /// any width from [`Self::detents`] to the nearest one. Keyboard steps and [`Self::set_width`]
    /// do not snap. Non-finite or `<= 0.0` values disable snapping (default `0.0`).
    pub fn snap(mut self, threshold: f32) -> Self {
        self.set_snap(threshold);
        self
    }
    /// Updates the drag snap threshold in points (`<= 0.0` or non-finite disables snapping).
    pub fn set_snap(&mut self, threshold: f32) {
        self.snap = if threshold.is_finite() && threshold > 0.0 { threshold } else { 0.0 };
    }
    /// The drag snap threshold in points (`0.0` when disabled).
    pub fn snap_threshold(&self) -> f32 {
        self.snap
    }
    /// Sets up to [`Self::MAX_DETENTS`] additional snap widths in points alongside
    /// [`Self::default_width`]. Non-finite entries and entries past [`Self::MAX_DETENTS`] are
    /// ignored; detents outside the pane's range are skipped until a later [`Self::range`]
    /// includes them.
    pub fn detents(mut self, widths: impl AsRef<[f32]>) -> Self {
        self.set_detents_inner(widths.as_ref());
        self
    }
    /// Updates the additional snap widths in points.
    pub fn set_detents(&mut self, widths: impl AsRef<[f32]>) {
        self.set_detents_inner(widths.as_ref());
    }
    /// The configured additional snap widths in points (excluding [`Self::default_width`]).
    pub fn snap_detents(&self) -> &[f32] {
        &self.detents[..usize::from(self.detent_len)]
    }
    fn set_detents_inner(&mut self, widths: &[f32]) {
        self.detents = [0.0; Self::MAX_DETENTS];
        let mut len = 0;
        for &w in widths {
            if len == Self::MAX_DETENTS {
                break;
            }
            if w.is_finite() {
                self.detents[len] = w;
                len += 1;
            }
        }
        self.detent_len = len as u8;
    }

    pub fn width(&self) -> f32 {
        self.width
    }
    pub fn is_open(&self) -> bool {
        matches!(self.dock, Dock::Open { .. })
    }
    pub fn min_width(&self) -> f32 {
        self.min
    }
    pub fn max_width(&self) -> f32 {
        self.max
    }
    pub fn default_width(&self) -> f32 {
        self.asked[1].round().clamp(self.min, self.max)
    }
    /// Whether the pane's current width equals [`Self::default_width`].
    pub fn is_default(&self) -> bool {
        self.width == self.default_width()
    }
    /// Whether its edge is being dragged.
    pub fn is_resizing(&self) -> bool {
        self.grip.is_held()
    }
    /// Points it takes in the layout: its width when open, else 0.
    pub fn shown_width(&self) -> f32 {
        if self.is_open() { self.width } else { 0.0 }
    }

    /// Clamps to the range and rounds to a whole point. Doesn't open the pane.
    pub fn set_width(&mut self, width: f32) {
        if width.is_finite() {
            self.width = width.round().clamp(self.min, self.max);
        }
    }
    pub(super) const PEEK_HOLD: u8 = 1;
    pub(super) const PEEK_PANE: u8 = 2;
    pub(super) const PEEK_TOGGLE: u8 = 4;

    /// Opening a peeking sidebar docks it where it floats; closing ends any peek.
    pub fn set_open(&mut self, open: bool) {
        self.dock = match (self.dock, open) {
            (Dock::Closed(peek), true) => Dock::Open {
                from_peek: matches!(peek, ClosedPeek::Shown(_)),
                narrow_peek: ClosedPeek::Rest,
                narrow_dock: false,
            },
            (Dock::Open { .. }, false) => Dock::Closed(ClosedPeek::Rest),
            (dock, _) => dock,
        };
    }
    pub fn toggle(&mut self) {
        self.set_open(!self.is_open());
    }

    /// Whether the sidebar currently floats over the content (a `SplitView` with
    /// [`SidebarPeek`], either while closed or while suppressed by `SplitView::main_min_width`).
    pub fn is_peeking(&self) -> bool {
        matches!(
            self.dock,
            Dock::Closed(ClosedPeek::Shown(_))
                | Dock::Open { narrow_peek: ClosedPeek::Shown(_), .. }
        )
    }
    /// Slides a peeking sidebar away (Escape, say). Leaving it with the pointer, or the window
    /// losing focus, ends a peek too.
    pub fn end_peek(&mut self) {
        match &mut self.dock {
            Dock::Closed(p @ ClosedPeek::Shown(_)) => *p = ClosedPeek::Left,
            Dock::Open { narrow_peek: p @ ClosedPeek::Shown(_), .. } => *p = ClosedPeek::Left,
            _ => {}
        }
    }
    /// Shows the closed sidebar as a peek, over the content.
    pub fn peek(&mut self) {
        self.peek_from(0);
    }
    pub(super) fn peek_from(&mut self, zone: u8) {
        if !self.is_open() {
            self.dock = Dock::Closed(ClosedPeek::Shown(zone));
        }
    }
    /// Shows the sidebar as a peek overlay, including when `is_open()` is preserved while
    /// suppressed by `SplitView::main_min_width`.
    pub(super) fn peek_suppressed_from(&mut self, zone: u8) {
        match &mut self.dock {
            Dock::Closed(p) => *p = ClosedPeek::Shown(zone),
            Dock::Open { narrow_peek, narrow_dock, .. } => {
                *narrow_dock = false;
                *narrow_peek = ClosedPeek::Shown(zone);
            }
        }
    }
    /// Updates whether `zone` holds the pointer while peeking. Returns true when the last held
    /// zone left and the peek ended.
    pub(super) fn peek_hover(&mut self, zone: u8, inside: bool) -> bool {
        let (mask, is_open) = match &mut self.dock {
            Dock::Closed(ClosedPeek::Shown(mask)) => (mask, false),
            Dock::Open { narrow_peek: ClosedPeek::Shown(mask), .. } => (mask, true),
            _ => return false,
        };
        if inside {
            *mask |= zone;
            return false;
        }
        *mask &= !zone;
        if *mask == 0 {
            if is_open {
                if let Dock::Open { narrow_peek, .. } = &mut self.dock {
                    *narrow_peek = ClosedPeek::Left;
                }
            } else {
                self.dock = Dock::Closed(ClosedPeek::Left);
            }
            return true;
        }
        false
    }
    /// Resolved peek phase for the pane's current `effective_open` layout state.
    pub(super) fn peek_phase_for(&self, effective_open: bool) -> Peek {
        match (effective_open, self.dock) {
            (true, Dock::Open { from_peek: true, .. }) => Peek::Docked,
            (true, _) => Peek::None,
            (false, Dock::Closed(ClosedPeek::Shown(_)))
            | (false, Dock::Open { narrow_peek: ClosedPeek::Shown(_), .. }) => Peek::Shown,
            (false, Dock::Closed(ClosedPeek::Left))
            | (false, Dock::Open { narrow_peek: ClosedPeek::Left, .. }) => Peek::Left,
            (false, _) => Peek::None,
        }
    }
    #[cfg(test)]
    pub(super) fn peek_phase(&self) -> Peek {
        self.peek_phase_for(self.is_open())
    }
    /// Whether the user explicitly docked the sidebar while `SplitView::main_min_width` would
    /// otherwise suppress it.
    pub(super) fn is_narrow_docked(&self) -> bool {
        matches!(self.dock, Dock::Open { narrow_dock: true, .. })
    }
    /// Docks the sidebar while narrow (used when toggling open without `SidebarPeek`).
    pub(super) fn force_narrow_dock(&mut self) {
        self.dock = Dock::Open {
            from_peek: false,
            narrow_peek: ClosedPeek::Rest,
            narrow_dock: true,
        };
    }
    /// Clears transient narrow-mode overrides once the viewport is wide enough to dock naturally.
    /// Returns `true` when any override was actually cleared.
    pub(super) fn clear_narrow_overrides(&mut self) -> bool {
        if let Dock::Open { narrow_peek, narrow_dock, .. } = &mut self.dock {
            let had_override = *narrow_dock || *narrow_peek != ClosedPeek::Rest;
            *narrow_peek = ClosedPeek::Rest;
            *narrow_dock = false;
            return had_override;
        }
        false
    }
    /// Back to the width it was made with (double-clicking its edge).
    pub fn reset_width(&mut self) {
        self.width = self.default_width();
    }
    /// Where dragging its edge to `width` leaves it: snapped to [`Self::default_width`] or a
    /// configured detent when [`Self::snap`] is set, clamped, or collapsed (keeping its last
    /// width) once dragged below half its minimum, as AppKit's split views do. Dragging back
    /// out opens it again.
    pub fn drag_to(&mut self, width: f32) {
        if self.auto_collapse && width < self.min * 0.5 {
            self.set_open(false);
        } else {
            self.set_open(true);
            self.set_width(self.snap_width(width));
        }
    }
    fn snap_width(&self, width: f32) -> f32 {
        if self.snap <= 0.0 || !width.is_finite() {
            return width;
        }
        let mut targets = [0.0; Self::MAX_DETENTS + 1];
        targets[0] = self.default_width();
        let mut len = 1;
        for &d in self.snap_detents() {
            targets[len] = d.round();
            len += 1;
        }
        split_drag::snap_value(width, &targets[..len], self.snap, self.min, self.max)
    }

    /// A press on its edge at `at` (window points) starts a drag. The grip stays while a drag
    /// that collapsed the pane goes on, so the drag can open it again.
    pub(super) fn press_grip(&mut self, at: [f32; 2]) {
        let mut state = SplitDragState::Idle;
        // Allow live values down to 0.0 so dragging below `min * 0.5` still triggers collapse,
        // and past `max` when snapping so a detent near `max` can still be pulled free to `max`.
        let drag_max = if self.snap > 0.0 { f32::INFINITY } else { self.max };
        let _ = split_drag::step(&mut state, SplitDragEvent::press(0.0, self.width, 0.0, drag_max), &SplitDragConfig::points());
        self.grip.press(GripDrag { state, open: self.is_open(), collapsed_other: false }, Some(at));
    }
    /// Records that this active grip drag auto-collapsed the opposite side pane so cancelling the
    /// drag restores it.
    pub(super) fn note_collapsed_other(&mut self) {
        if let Grip::Held { data, .. } = &mut self.grip {
            data.collapsed_other = true;
        }
    }
    /// The drag on its edge moved to `at` with axis travel `dx` along `direction`.
    /// Returns true when the pane's visible state (`width` or `dock`) changed.
    pub(super) fn drag_grip(&mut self, at: [f32; 2], dx: f32, direction: DragDirection) -> bool {
        let before = (self.width, self.dock);
        if let Some(held) = self.grip.moved(at) {
            let cfg = SplitDragConfig::points().direction(direction);
            let effects = split_drag::step(&mut held.state, SplitDragEvent::Moved { position: dx }, &cfg);
            if let Some(SplitDragEffect::UpdateLive(width)) = effects.effect {
                self.drag_to(width);
            }
        }
        (self.width, self.dock) != before
    }
    /// The drag on its edge ended; a cancelled one puts the pane back as it was. Returns `true`
    /// when a cancelled drag had auto-collapsed the opposite pane and the caller should reopen it.
    pub(super) fn release_grip(&mut self, cancelled: bool) -> bool {
        if let Some(mut held) = self.grip.release() {
            let event = if cancelled { SplitDragEvent::Cancel } else { SplitDragEvent::Release };
            let effects = split_drag::step(&mut held.state, event, &SplitDragConfig::points());
            if let Some(SplitDragEffect::Cancel { restore, .. }) = effects.effect {
                self.set_width(restore);
                self.set_open(held.open);
                return held.collapsed_other;
            }
        }
        false
    }
    /// The pointer moved to `at`: a drag that never hears it lost its release, and the pane
    /// stays where the drag left it. Returns true when a held grip was released.
    pub(super) fn pointer_grip(&mut self, at: [f32; 2]) -> bool {
        self.grip.pointer(at).is_some()
    }
    /// The window lost focus: ends any held grip or active peek, returning true if either changed.
    pub(super) fn blur_clear(&mut self) -> bool {
        let mut changed = self.grip.lose().is_some();
        if self.is_peeking() {
            self.end_peek();
            changed = true;
        }
        changed
    }

    fn clamp(&mut self) {
        self.width = self.width.round().clamp(self.min, self.max);
    }
}

impl Default for PaneState {
    /// A 248 point sidebar, open.
    fn default() -> Self {
        PaneState::new(248.0)
    }
}

/// How side panes open and close: `PaneMotion::new().spring(Spring::new(0.3, 0.0))
/// .scale_with_width(480.0, 0.15, 0.3).fade_tail(0.15)`. A `SplitView` gives both its panes the
/// same motion, so they move as one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaneMotion {
    spring: Option<Spring>,
    scale: Option<[f32; 3]>,
    fade_tail: Option<f32>,
    reduced_fade: f32,
}

impl PaneMotion {
    /// The kit's disclosure spring at every width; contents fade out early in a close and
    /// in late in an open; Reduce Motion snaps.
    pub fn new() -> PaneMotion {
        PaneMotion { spring: None, scale: None, fade_tail: None, reduced_fade: 0.0 }
    }
    /// The spring a pane's width moves on (by default the kit's disclosure spring).
    pub fn spring(mut self, s: Spring) -> Self {
        self.spring = Some(s);
        self
    }
    /// Scales the spring's duration by the square root of the pane's width over `reference`
    /// points, kept within `min..=max` seconds, so a narrow pane doesn't crawl and a wide one
    /// doesn't snap.
    pub fn scale_with_width(mut self, reference: f32, min: f32, max: f32) -> Self {
        if !(reference.is_finite() && reference > 0.0 && min.is_finite() && min > 0.0 && max.is_finite() && max > 0.0) {
            return self;
        }
        let min = min.max(0.001);
        self.scale = Some([reference.max(1.0), min, max.max(min)]);
        self
    }
    /// Fades contents only across the last `fraction` of the way to closed: solid through most
    /// of a close, and there almost at once in an open.
    pub fn fade_tail(mut self, fraction: f32) -> Self {
        if fraction.is_finite() { self.fade_tail = Some(fraction.clamp(0.001, 1.0)); }
        self
    }
    /// Under Reduce Motion the pane snaps; its contents fade over `seconds` (0 snaps them too).
    pub fn reduced_motion_fade(mut self, seconds: f32) -> Self {
        if seconds.is_finite() { self.reduced_fade = seconds.max(0.0); }
        self
    }

    /// The spring a pane `width` points wide moves on.
    pub fn spring_for(&self, k: &Kit, width: f32) -> Spring {
        let fallback = Spring::try_new(k.motion.disclosure.duration, k.motion.disclosure.bounce)
            .unwrap_or(rune::tok::motion::DEFAULT);
        let raw = self.spring.unwrap_or(k.motion.disclosure);
        let base = Spring::try_new(raw.duration, raw.bounce).unwrap_or(fallback);
        if !width.is_finite() { return base; }
        match self.scale {
            Some([reference, min, max]) => {
                let scaled = (base.duration * (width.max(0.0) / reference).sqrt()).clamp(min, max);
                Spring::try_new(scaled, base.bounce).unwrap_or(base)
            }
            None => base,
        }
    }

    /// The curve a pane's contents fade on as it opens (`open`) or closes on `spring`.
    pub(super) fn fade(&self, spring: Spring, open: bool, reduced: bool) -> Anim {
        if reduced {
            return if self.reduced_fade > 0.0 { Curve::tween(self.reduced_fade, Easing::EASE_IN_OUT).into() } else { Anim::INSTANT };
        }
        match self.fade_tail {
            Some(f) => tail_fade(spring, f, open),
            None if open => Curve::tween(spring.duration * 0.5, Easing::EASE_OUT).into(),
            None => Curve::tween(spring.duration * 0.35, Easing::EASE_IN).into(),
        }
    }
}

impl Default for PaneMotion {
    fn default() -> Self {
        Self::new()
    }
}

/// Opacity `min(1, open / fraction)` for a pane whose open fraction moves on `spring`. Closing,
/// it holds until the pane is `fraction` from closed, then follows the spring's own state from
/// there scaled by `1 / fraction`, which is exact; opening, it reaches 1 as the pane passes
/// `fraction` open, on an ease-in close to the spring's start.
fn tail_fade(spring: Spring, fraction: f32, open: bool) -> Anim {
    let step = 1.0 / 480.0;
    if open {
        // Opening, the pane passes `fraction` open early, on the steep start of the spring.
        let mut t = 0.0;
        let mut x = 0.0;
        while x < fraction && t < 4.0 {
            t += step;
            x = spring.sample(0.0, 0.0, 1.0, t).0;
        }
        return Curve::tween(t.max(step), Easing::EASE_IN).into();
    }
    // Closing, the open fraction (1 -> 0) reaches `fraction` at `t`, found to well under a
    // microsecond so the fade leaves 1 exactly then.
    let mut t: f32 = 0.0;
    while spring.sample(1.0, 0.0, 0.0, t).0 > fraction && t < 4.0 {
        t += step;
    }
    let (mut lo, mut hi) = ((t - step).max(0.0), t);
    for _ in 0..24 {
        let mid = (lo + hi) * 0.5;
        if spring.sample(1.0, 0.0, 0.0, mid).0 > fraction { lo = mid } else { hi = mid }
    }
    let t = hi;
    let v = spring.sample(1.0, 0.0, 0.0, t).1;
    let mut a = Anim::new(Curve::Spring(spring));
    a.delay = t;
    a.velocity = Velocity::Uniform(v / fraction);
    a
}

/// A closed sidebar that peeks: resting the pointer on the window's leading edge, or on the
/// sidebar's toggle, slides the sidebar in over the content as a floating surface, without
/// moving the layout. Leaving it closes it again; pressing the toggle docks it where it is.
/// `SplitView::sidebar_peek(SidebarPeek::new().edge(16.0, ms(40)).toggle_delay(ms(80)))`.
const DEFAULT_PEEK_REDUCED_FADE: f32 = 0.15;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SidebarPeek {
    pub(super) edge: f32,
    pub(super) edge_delay: Duration,
    pub(super) toggle_delay: Duration,
    pub(super) below: Option<f32>,
    pub(super) margin: f32,
    pub(super) grace: Duration,
    pub(super) spring: Option<Spring>,
    pub(super) reduced_fade: Option<f32>,
}

impl SidebarPeek {
    /// A 16 point edge zone and a 12 point margin; 50 ms on the edge, 100 ms on the toggle, and
    /// 150 ms of grace before it closes; the kit's control spring.
    pub fn new() -> SidebarPeek {
        SidebarPeek {
            edge: 16.0,
            edge_delay: Duration::from_millis(50),
            toggle_delay: Duration::from_millis(100),
            below: None,
            margin: 12.0,
            grace: Duration::from_millis(150),
            spring: None,
            reduced_fade: None,
        }
    }
    /// The zone along the window's leading edge, `width` points into the content past the
    /// frame inset, and how long the pointer rests in it before the sidebar peeks.
    pub fn edge(mut self, width: f32, delay: Duration) -> Self {
        self.edge = width.max(0.0);
        self.edge_delay = delay;
        self
    }
    /// How long the pointer rests on the closed sidebar's toggle before it peeks. The toggle is
    /// crossed on the way to other title bar controls, so this is usually longer than the edge's.
    pub fn toggle_delay(mut self, delay: Duration) -> Self {
        self.toggle_delay = delay;
        self
    }
    /// Where the edge zone starts, in points from the window's top (default: below the title
    /// bar band, which holds the traffic lights and the toggle).
    pub fn below(mut self, y: f32) -> Self {
        self.below = Some(y.max(0.0));
        self
    }
    /// How far past the sidebar and toggle the pointer may stray, and for how long, before the
    /// peek closes.
    pub fn hold(mut self, margin: f32, grace: Duration) -> Self {
        self.margin = margin.max(0.0);
        self.grace = grace;
        self
    }
    /// The spring the peek slides on (by default the kit's control spring).
    pub fn spring(mut self, s: Spring) -> Self {
        self.spring = Some(s);
        self
    }
    /// Under Reduce Motion the peek fades in place over `seconds` instead of sliding (0 snaps).
    /// Without this override, a sliding peek fades over 0.15 s and `Spring::NONE` stays instant.
    pub fn reduced_motion_fade(mut self, seconds: f32) -> Self {
        self.reduced_fade = Some(seconds.max(0.0));
        self
    }
    pub(super) fn reduced_fade_for(&self, spring: Spring) -> f32 {
        match self.reduced_fade {
            Some(s) => s,
            None if spring == Spring::NONE => 0.0,
            None => DEFAULT_PEEK_REDUCED_FADE,
        }
    }
}

impl Default for SidebarPeek {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether `ev` is the sidebar's show/hide shortcut: ⇧⌘B (Ctrl+Shift+B off macOS), and on macOS
/// also ⌃⌘S, AppKit's Toggle Sidebar. Call it from the app's key handler (`AppSpec::on_key`)
/// and toggle the sidebar's [`PaneState`] when it matches.
pub fn is_sidebar_toggle(ev: &KeyEvent) -> bool {
    let m = ev.mods;
    let shift_b = ev.is_command('b') && m.shift && !m.alt && !(cfg!(target_os = "macos") && m.ctrl);
    let ctrl_s = cfg!(target_os = "macos") && ev.is_command('s') && m.ctrl && !m.shift && !m.alt;
    shift_b || ctrl_s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peek_docks_where_it_floats_and_ends_when_closed() {
        let mut p = PaneState::new(276.0).collapsed();
        p.peek();
        assert!(p.is_peeking());
        p.end_peek();
        assert!(!p.is_peeking() && p.peek_phase() == Peek::Left);
        p.peek();
        p.toggle();
        assert!(p.is_open() && !p.is_peeking() && p.peek_phase() == Peek::Docked, "docks from the peek");
        p.peek();
        assert_eq!(p.peek_phase(), Peek::Docked, "an open sidebar doesn't peek");
        p.toggle();
        assert_eq!(p.peek_phase(), Peek::None, "a close from docked isn't a peek");
        p.toggle();
        assert_eq!(p.peek_phase(), Peek::None, "an open without a peek isn't docked from one");
    }

    #[test]
    fn the_default_follows_the_range_from_the_width_it_was_made_with() {
        let p = PaneState::new(640.4).with_width(500.0);
        assert_eq!((p.width(), p.default_width()), (480.0, 480.0));
        let p = p.range(360.0, 960.0);
        assert_eq!((p.width(), p.default_width()), (500.0, 640.0));
        let p = p.range(100.0, 200.0).range(360.0, 960.0);
        assert_eq!((p.width(), p.default_width()), (500.0, 640.0), "ranges don't accumulate");
        let mut p = p;
        p.set_width(400.0);
        p.reset_width();
        assert_eq!(p.width(), 640.0);
    }

    #[test]
    fn the_tail_fade_follows_the_spring_across_the_last_fraction() {
        let spring = Spring::new(0.3, 0.0);
        let a = tail_fade(spring, 0.15, false);
        let Velocity::Uniform(v) = a.velocity else { panic!() };
        // From the delay on, the faded opacity is the pane's open fraction over 0.15.
        for t in [0.02, 0.05, 0.1, 0.2] {
            let open = spring.sample(1.0, 0.0, 0.0, a.delay + t).0;
            let faded = spring.sample(1.0, v, 0.0, t).0;
            assert!((open / 0.15 - faded).abs() < 0.01, "t {t}: {} vs {faded}", open / 0.15);
        }
        assert!((spring.sample(1.0, 0.0, 0.0, a.delay).0 - 0.15).abs() < 0.01);
        let Curve::Tween { duration, .. } = tail_fade(spring, 0.15, true).curve else { panic!() };
        assert!(duration > 0.01 && duration < 0.06, "an open is solid almost at once: {duration}");
    }

    #[test]
    fn the_motion_scales_with_width_within_its_bounds() {
        let k = Kit::neutral(true);
        let m = PaneMotion::new().spring(Spring::new(0.3, 0.0)).scale_with_width(480.0, 0.15, 0.3);
        assert!((m.spring_for(&k, 276.0).duration - 0.3 * (276.0f32 / 480.0).sqrt()).abs() < 1e-5);
        assert_eq!(m.spring_for(&k, 1000.0).duration, 0.3);
        assert_eq!(m.spring_for(&k, 50.0).duration, 0.15);
        assert_eq!(PaneMotion::new().spring_for(&k, 50.0), k.motion.disclosure);
    }

    #[test]
    fn widths_clamp_round_and_collapse_past_half_the_minimum() {
        let mut p = PaneState::new(276.0).range(136.0, 640.0);
        p.set_width(1000.0);
        assert_eq!(p.width(), 640.0);
        p.set_width(100.4);
        assert_eq!(p.width(), 136.0);
        p.set_width(300.6);
        assert_eq!(p.width(), 301.0);
        p.drag_to(80.0);
        assert!(p.is_open() && p.width() == 136.0, "above half the minimum it clamps");
        p.drag_to(60.0);
        assert!(!p.is_open() && p.width() == 136.0, "below half it collapses and keeps its width");
        assert_eq!(p.shown_width(), 0.0);
        p.drag_to(200.0);
        assert!(p.is_open() && p.width() == 200.0);
        p.reset_width();
        assert_eq!(p.width(), 276.0);
        assert_eq!(PaneState::new(20.0).width(), PaneState::MIN);
        p.set_width(f32::NAN);
        assert_eq!(p.width(), 276.0);
    }

    #[test]
    fn unbounded_max_infinity_supports_grip_drag_and_cancel() {
        let mut p = PaneState::new(240.0).range(160.0, f32::INFINITY);
        p.press_grip([240.0, 100.0]);
        assert!(p.drag_grip([1240.0, 100.0], 1000.0, DragDirection::Forward));
        assert_eq!(p.width(), 1240.0);
        assert!(p.drag_grip([100.0, 100.0], -140.0, DragDirection::Forward));
        assert!(p.is_open() && p.width() == 160.0);
        p.release_grip(true);
        assert_eq!(p.width(), 240.0);
    }

    #[test]
    fn suppressed_peek_and_narrow_dock_preserve_is_open() {
        let mut p = PaneState::new(260.0);
        assert!(p.is_open() && !p.is_peeking() && !p.is_narrow_docked());

        // Peeking while suppressed keeps is_open() intact.
        p.peek_suppressed_from(PaneState::PEEK_TOGGLE);
        assert!(p.is_open());
        assert!(p.is_peeking());
        assert_eq!(p.peek_phase_for(false), Peek::Shown);
        assert_eq!(p.peek_phase_for(true), Peek::None);

        // Leaving the last hover zone ends the narrow peek without closing the pane.
        assert!(p.peek_hover(PaneState::PEEK_TOGGLE, false));
        assert!(p.is_open() && !p.is_peeking());
        assert_eq!(p.peek_phase_for(false), Peek::Left);

        // Force-docking while narrow sets narrow_dock and keeps is_open(); widening clears it.
        p.force_narrow_dock();
        assert!(p.is_open() && p.is_narrow_docked() && !p.is_peeking());
        assert!(p.clear_narrow_overrides());
        assert!(!p.clear_narrow_overrides());
        assert!(p.is_open() && !p.is_narrow_docked() && !p.is_peeking());
        assert_eq!(p.peek_phase_for(false), Peek::None);
    }

    #[test]
    fn auto_collapse_opt_out_clamps_to_min_and_preserves_copy() {
        fn assert_copy_eq<T: Copy + Clone + std::fmt::Debug + PartialEq>(_: T) {}
        let mut p = PaneState::new(240.0).range(160.0, 480.0).auto_collapse(false);
        assert_copy_eq(p);
        assert!(!p.auto_collapse_enabled());
        p.drag_to(20.0);
        assert!(p.is_open() && p.width() == 160.0, "opt-out clamps at min instead of collapsing");
        p.press_grip([240.0, 100.0]);
        p.drag_grip([0.0, 100.0], -240.0, DragDirection::Forward);
        assert!(p.is_open() && p.width() == 160.0);
        p.release_grip(false);
        p.set_auto_collapse(true);
        assert!(p.auto_collapse_enabled());
        p.drag_to(20.0);
        assert!(!p.is_open() && p.width() == 160.0, "re-enabling auto_collapse restores collapse");
    }

    #[test]
    fn non_finite_pane_state_and_motion_inputs_are_guarded() {
        assert_eq!(PaneState::new(f32::NAN).width(), PaneState::MIN);
        assert_eq!(PaneState::new(f32::NEG_INFINITY).width(), PaneState::MIN);
        assert_eq!(PaneState::new(f32::INFINITY).width(), PaneState::MAX);
        assert_eq!(PaneState::new(f32::INFINITY).default_width(), PaneState::MAX);
        for bad_min in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let p = PaneState::new(240.0).range(bad_min, 500.0);
            assert_eq!((p.min_width(), p.max_width(), p.width()), (PaneState::MIN, 500.0, 240.0));
        }
        let nan_max = PaneState::new(240.0).range(200.0, f32::NAN);
        assert_eq!((nan_max.min_width(), nan_max.max_width()), (200.0, PaneState::MAX));
        let wide_min = PaneState::new(600.0).range(600.0, f32::NAN);
        assert_eq!((wide_min.min_width(), wide_min.max_width(), wide_min.width()), (600.0, 600.0, 600.0));
        let inf_max = PaneState::new(240.0).range(160.0, f32::INFINITY);
        assert_eq!((inf_max.min_width(), inf_max.max_width(), inf_max.width()), (160.0, f32::INFINITY, 240.0));

        let k = Kit::neutral(true);
        let base = Spring::new(0.3, 0.0);
        for (r, lo, hi) in [
            (f32::NAN, 0.15, 0.3),
            (0.0, 0.15, 0.3),
            (-10.0, 0.15, 0.3),
            (f32::INFINITY, 0.15, 0.3),
            (480.0, 0.0, 0.3),
            (480.0, f32::NAN, 0.3),
            (480.0, 0.15, -0.3),
            (480.0, 0.15, f32::INFINITY),
        ] {
            assert_eq!(PaneMotion::new().spring(base).scale_with_width(r, lo, hi).spring_for(&k, 120.0), base);
        }
        let scaled = PaneMotion::new().spring(base).scale_with_width(480.0, 0.15, 0.3);
        for bad_w in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(scaled.spring_for(&k, bad_w), base);
        }
        for bad_dur in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -0.5] {
            let s = PaneMotion::new()
                .spring(Spring { duration: bad_dur, bounce: 0.0 })
                .scale_with_width(480.0, 0.15, 0.3)
                .spring_for(&k, 240.0);
            assert!(s.duration.is_finite() && s.duration > 0.0);
        }
        let mut bad_k = Kit::neutral(true);
        bad_k.motion.disclosure = Spring { duration: f32::NAN, bounce: 0.0 };
        let fb = PaneMotion::new().spring_for(&bad_k, 240.0);
        assert!(fb.duration.is_finite() && fb.duration > 0.0);
        let huge = PaneMotion::new().spring(base).scale_with_width(1.0, 0.15, 1.0e5);
        assert!(huge.spring_for(&k, 1.0e30).duration.is_finite());

        let m = PaneMotion::new()
            .fade_tail(f32::NAN)
            .fade_tail(f32::INFINITY)
            .reduced_motion_fade(f32::NAN)
            .reduced_motion_fade(f32::NEG_INFINITY);
        assert_eq!(m.fade_tail, None);
        assert_eq!(m.fade(base, true, true), Anim::INSTANT);
    }
}
