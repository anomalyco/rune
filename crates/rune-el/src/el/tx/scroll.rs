//! `Tx`'s scroll requests: revealing a row, moving a viewport to its end, a page or an
//! offset, and holding an element where it shows.
//!
//! None of them follows the change's motion ([`Tx::motion`], [`Tx::motion_curve`]): a glide
//! runs on `tok::motion::GLIDE`, or on the spring [`Tx::scroll_to_with`] takes, and every other
//! request moves at once.

#[cfg(doc)]
use crate::El;
use crate::Tx;

mod glide;
pub use glide::{ScrollAlign, ScrollGlide};

/// Options for [`Tx::fling_with`].
///
/// Fields are private so options can be added without breaking callers.
/// `ScrollFling::default()` (and [`ScrollFling::new`]) matches [`Tx::fling`]: touch-parity
/// exponential decay with the touch stop cutoff. [`ScrollFling::deceleration`] instead brakes at a
/// constant deceleration in logical points per second squared (`pt/s²`) until exact rest
/// (`v == 0`).
///
/// By default, reduced motion skips fling momentum and lands any active CSS Scroll Snap target
/// immediately. Call [`ScrollFling::keep_under_reduced_motion`] with `true` to keep the fling
/// gliding when reduced motion is active; explicit [`Tx::instant`], [`Tx::settle`], and settled
/// frames still land immediately. Apps that want to honor OS Reduce Motion while bypassing
/// [`Cx::reduced_motion`](crate::Cx::reduced_motion) can pass `!cx.system_reduced_motion()`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollFling {
    deceleration: Option<f32>,
    keep_under_reduced_motion: bool,
}

impl Default for ScrollFling {
    fn default() -> Self {
        Self::new()
    }
}

impl ScrollFling {
    /// Default fling options: touch-parity exponential decay (matching [`Tx::fling`]).
    pub const fn new() -> Self {
        Self {
            deceleration: None,
            keep_under_reduced_motion: false,
        }
    }

    /// Constant linear deceleration in logical points per second squared (`pt/s²`), braking to
    /// exact rest (`v == 0`) over `|v| / a` seconds across `v² / (2a)` points (decomposed
    /// radially along the 2D velocity vector on `scroll_xy` viewports).
    ///
    /// Non-positive or non-finite values fall back cleanly to zero travel at rest (while still
    /// letting an already-overscrolled viewport rebound).
    pub const fn deceleration(pt_per_s2: f32) -> Self {
        Self {
            deceleration: Some(pt_per_s2),
            keep_under_reduced_motion: false,
        }
    }

    /// Keeps this fling's momentum glide (along with elastic edge rebound and CSS Scroll Snap
    /// glide) running even when reduced motion is active.
    ///
    /// Defaults to `false`. Explicit [`Tx::instant`], [`Tx::settle`], and settled frames still
    /// land immediately even when `on` is `true`. Apps that want to respect OS Reduce Motion
    /// while bypassing [`Cx::reduced_motion`](crate::Cx::reduced_motion) can pass
    /// `!cx.system_reduced_motion()`.
    #[inline]
    #[must_use]
    pub const fn keep_under_reduced_motion(mut self, on: bool) -> Self {
        self.keep_under_reduced_motion = on;
        self
    }

    #[doc(hidden)] pub const fn constant_deceleration(self) -> Option<f32> {
        self.deceleration
    }

    #[doc(hidden)] pub const fn keeps_under_reduced_motion(self) -> bool {
        self.keep_under_reduced_motion
    }
}

/// Options for [`Tx::forward_wheel_with`].
///
/// Fields are private so options can be added without breaking callers.
/// `WheelForward::default()` (and [`WheelForward::new`]) matches [`Tx::forward_wheel_to`]:
/// forwards the original [`crate::WheelEvent`] on the runtime's configured [`crate::WheelCurve`]
/// and transfers ownership of the rest of the gesture to the target viewport (one-shot).
///
/// Chain [`WheelForward::curve`] to override the notch-easing curve strictly for the forwarded
/// gesture (including scroll-chained ancestors) without mutating the runtime-wide curve. Chain
/// [`WheelForward::event`] to forward a transformed [`crate::WheelEvent`], and
/// [`WheelForward::keep_handler`] with `true` to keep invoking the forwarding [`El::on_wheel`]
/// handler on subsequent deltas of the same gesture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelForward {
    curve: Option<crate::WheelCurve>,
    event: Option<crate::WheelEvent>,
    keep_handler: bool,
}

impl Default for WheelForward {
    fn default() -> Self {
        Self::new()
    }
}

impl WheelForward {
    /// Default forward options: original event, runtime-wide wheel curve, and one-shot gesture
    /// ownership (matching [`Tx::forward_wheel_to`]).
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            curve: None,
            event: None,
            keep_handler: false,
        }
    }

    /// Overrides the easing curve for whole mouse-wheel notches on this forwarded gesture
    /// (including any ancestor viewport scrolled by chaining when the target reaches its limit)
    /// without mutating the runtime-wide curve ([`Tx::set_wheel_curve`]).
    ///
    /// With [`Self::keep_handler`]`(false)` (the default), `curve` stays active for the rest of
    /// this forwarded gesture. With [`Self::keep_handler`]`(true)`, each forwarded call supplies
    /// the curve for its own delta (omitting `curve` falls back to the runtime-wide curve).
    #[inline]
    #[must_use]
    pub const fn curve(mut self, curve: crate::WheelCurve) -> Self {
        self.curve = Some(curve);
        self
    }

    /// Forwards a caller-transformed [`crate::WheelEvent`] instead of the arriving event (the
    /// runtime preserves the original window-space pointer coordinates `(x, y)` for routing and
    /// vertical-run tracking).
    ///
    /// Unlike [`Tx::forward_wheel_event_to`], calling `event` alone leaves [`Self::keep_handler`]
    /// at its default (`false`); chain `.keep_handler(true)` to transform every subsequent delta
    /// of the same gesture.
    #[inline]
    #[must_use]
    pub const fn event(mut self, event: crate::WheelEvent) -> Self {
        self.event = Some(event);
        self
    }

    /// Keeps invoking the forwarding [`El::on_wheel`] handler on subsequent deltas of the same
    /// gesture when `on` is `true` (default `false`), while preserving the forwarded viewport's
    /// scroll-axis lock and subpixel accumulator.
    ///
    /// Returning `false` (or `true` with [`Tx::live_only`]) after forwarding continues to skip
    /// rebuilding the view.
    #[inline]
    #[must_use]
    pub const fn keep_handler(mut self, on: bool) -> Self {
        self.keep_handler = on;
        self
    }
}

impl Tx {
    /// Let newly inserted and resizing rows at the visible end of this virtual growth stack
    /// grow through a linear feather on their usual springs. For a live arrival, not a page
    /// load. Rows that trade places carry their contents with them. The selector names the
    /// stack, not the scroll viewport. This neither scrolls to the end nor animates other
    /// layout or chrome. A reader scrolled away, a resizing viewport, reduced motion, the
    /// first paint and an explicit `instant()` or `settle()` still land.
    #[inline] pub fn grow_visible_tail(&mut self, stack: impl Into<String>) {
        self.request_live_growth(stack.into(), false);
    }

    /// Like [`Self::grow_visible_tail`], but a row crossing a neighbour also carries its
    /// changing paint and child exits. A resizing row carries its inset, and a stationary
    /// neighbour can round its joined corners. This applies only to this live commit.
    #[inline] pub fn grow_visible_tail_with_ink(&mut self, stack: impl Into<String>) {
        self.request_live_growth(stack.into(), true);
    }

    #[inline(never)] #[doc(hidden)] pub fn request_live_growth(&mut self, stack: String, ink: bool) {
        self.cold_mut().grow_live(stack, ink);
    }

    /// A newly delivered `row` in `stack` takes room from a panel immediately below its
    /// viewport. If the panel gives the viewport exactly the height it loses, move that
    /// shared edge on the incoming row's growth, not a second spring. Otherwise the usual
    /// `grow_visible_tail` rules apply. `panel` names its occupied space, excluding overlaps.
    #[inline] pub fn grow_visible_tail_from(
        &mut self, stack: impl Into<String>, row: impl Into<String>, panel: impl Into<String>,
    ) {
        self.grow_visible_tail_from_inner(stack.into(), row.into(), panel.into());
    }

    /// Reveal a keyed row, including a currently unrealized virtual row. It scrolls the nearest
    /// vertical viewport around the row and, through [`El::scroll_x`] or [`El::scroll_xy`], the
    /// nearest horizontal one, each just far enough. The vertical reveal follows the presented
    /// row while layout or growth moves it; wheel input, a fling or another scroll request wins.
    ///
    /// `key` names an element as [`Cx::layout`](crate::Cx::layout) does, here and in the other
    /// scroll requests: a key (the first element with it), a full path, or a key path such as
    /// `"inspector/label"` whose leading keys are the element's nearest keyed ancestors, which
    /// tells apart an app's `label` from a component's.
    #[inline] pub fn scroll_into_view(&mut self, key: impl Into<String>) {
        self.push_scroll_into_view(None, key.into());
    }
    /// [`Tx::scroll_into_view`] for row `key` inside the element keyed `scope` only, scrolling
    /// only viewports at or inside `scope` so lists that key their rows alike (a file tree and a
    /// diff, both by path) don't reveal each other's rows and outer viewports stay put.
    #[inline] pub fn scroll_into_view_in(&mut self, scope: impl Into<String>, key: impl Into<String>) {
        self.push_scroll_into_view(Some(scope.into()), key.into());
    }
    /// Reveal and vertically centre a keyed element, virtual row or [`crate::TextHighlight`],
    /// gliding on the spring [`Tx::scroll_to`] uses (a jump under [`Tx::instant`], reduced
    /// motion or a settled frame). `"row/mark"` mounts virtual row `row` first and centres
    /// `mark` inside it.
    #[inline] pub fn scroll_center(&mut self, key: impl Into<String>) {
        self.push_scroll_center(None, key.into(), false, true);
    }
    /// [`Tx::scroll_center`] inside the element keyed `scope` only, scrolling only viewports at
    /// or inside `scope`.
    #[inline] pub fn scroll_center_in(&mut self, scope: impl Into<String>, key: impl Into<String>) {
        self.push_scroll_center(Some(scope.into()), key.into(), false, true);
    }
    /// [`Tx::scroll_center_in`] without the glide.
    #[inline] pub fn scroll_center_in_instant(&mut self, scope: impl Into<String>, key: impl Into<String>) {
        self.push_scroll_center(Some(scope.into()), key.into(), false, false);
    }
    /// Like [`Tx::scroll_center_in`], but skips scrolling when the target element or
    /// [`crate::TextHighlight`] is already fully visible inside the viewport (clear of stuck
    /// headers and [`El::scroll_margin`]). Glides on `tok::motion::GLIDE` when scrolling is
    /// needed (a jump under [`Tx::instant`], reduced motion or a settled frame).
    #[inline] pub fn scroll_center_unless_visible_in(&mut self, scope: impl Into<String>, key: impl Into<String>) {
        self.push_scroll_center(Some(scope.into()), key.into(), true, true);
    }
    /// [`Tx::scroll_center_unless_visible_in`] without the glide.
    #[inline] pub fn scroll_center_unless_visible_in_instant(&mut self, scope: impl Into<String>, key: impl Into<String>) {
        self.push_scroll_center(Some(scope.into()), key.into(), true, false);
    }
    /// Atomically reveal the element or virtual row keyed `row` inside `scope` and vertically
    /// centre the [`crate::TextHighlight`] keyed `highlight` anywhere inside `row`'s subtree
    /// (even across keyed intermediate wrappers or when `row` contains `/`), falling back to
    /// `row` when no highlight matches. Glides on `tok::motion::GLIDE` (a jump under
    /// [`Tx::instant`], reduced motion or a settled frame).
    ///
    /// Compose with [`Tx::release_stick_bottom`] in the same transaction to keep a
    /// `stick_bottom` viewport detached even if centring clamps to the bottom.
    #[inline] pub fn scroll_center_highlight_in(&mut self, scope: impl Into<String>, row: impl Into<String>, highlight: impl Into<String>) {
        self.push_scroll_center_highlight(scope.into(), row.into(), highlight.into(), false, true);
    }
    /// [`Tx::scroll_center_highlight_in`] without the glide.
    #[inline] pub fn scroll_center_highlight_in_instant(&mut self, scope: impl Into<String>, row: impl Into<String>, highlight: impl Into<String>) {
        self.push_scroll_center_highlight(scope.into(), row.into(), highlight.into(), false, false);
    }
    /// Like [`Tx::scroll_center_highlight_in`], but checks the highlight's laid-out bounds
    /// against the viewport rect first and skips scrolling when it is already fully visible
    /// (clear of stuck headers and [`El::scroll_margin`]).
    #[inline] pub fn scroll_center_highlight_unless_visible_in(&mut self, scope: impl Into<String>, row: impl Into<String>, highlight: impl Into<String>) {
        self.push_scroll_center_highlight(scope.into(), row.into(), highlight.into(), true, true);
    }
    /// [`Tx::scroll_center_highlight_unless_visible_in`] without the glide.
    #[inline] pub fn scroll_center_highlight_unless_visible_in_instant(&mut self, scope: impl Into<String>, row: impl Into<String>, highlight: impl Into<String>) {
        self.push_scroll_center_highlight(scope.into(), row.into(), highlight.into(), true, false);
    }
    /// Glide the scroll viewport keyed `key` (or the one containing it) to its bottom, as a
    /// "jump to latest" button does. A `stick_bottom` viewport follows the end again once it
    /// lands. Long distances cut to two viewports from the end first; reduced motion jumps.
    #[inline] pub fn scroll_to_bottom(&mut self, key: impl Into<String>) {
        self.push_scroll_bottom(key.into(), true);
    }
    /// [`Tx::scroll_to_bottom`] without the glide.
    #[inline] pub fn scroll_to_bottom_instant(&mut self, key: impl Into<String>) {
        self.push_scroll_bottom(key.into(), false);
    }
    /// Page the scroll viewport keyed `key` (or the one containing it) by `pages` pages, down
    /// for positive, as Page Up and Page Down do. Follows the viewport's [`crate::KeyScroll`]
    /// (by default 90% of its height and instant), clamped; a `stick_bottom` viewport that lands on its end follows it
    /// again. An app routes the page keys itself with it, e.g. from a composer's
    /// `on_input_key` to the message list.
    #[inline] pub fn scroll_page(&mut self, key: impl Into<String>, pages: i32) {
        self.push_scroll_page(key.into(), pages, crate::ScrollSource::Programmatic);
    }
    #[doc(hidden)]
    #[inline] pub fn scroll_bar_page(&mut self, key: impl Into<String>, pages: i32) {
        self.push_scroll_page(key.into(), pages, crate::ScrollSource::Direct);
    }
    /// Move the horizontal scroll viewport keyed `key` (or the nearest one containing it) so it
    /// shows its content from `x` points in, clamped to its ends: 0 is the start, as a carousel's
    /// "back to the first" does. Instant; any momentum stops. See [`El::scroll_x`].
    #[inline] pub fn scroll_to_x(&mut self, key: impl Into<String>, x: f32) {
        self.push_scroll_to(key.into(), Some(f64::from(x)), None);
    }
    /// Like [`Self::scroll_to_x`], taking a wide `f64` offset to preserve 1-pt precision past
    /// `2^24` points.
    #[inline] pub fn scroll_to_x_f64(&mut self, key: impl Into<String>, x: f64) {
        self.push_scroll_to(key.into(), Some(x), None);
    }
    /// Move the vertical scroll viewport keyed `key` (or the nearest one containing it) so it
    /// shows its content from `y` points down, clamped to its ends. Instant; any momentum or
    /// glide stops, and a `stick_bottom` viewport that lands on its end follows it again.
    #[inline] pub fn scroll_to_y(&mut self, key: impl Into<String>, y: f32) {
        self.push_scroll_to(key.into(), None, Some(f64::from(y)));
    }
    /// Like [`Self::scroll_to_y`], taking a wide `f64` offset to preserve 1-pt precision past
    /// `2^24` points.
    #[inline] pub fn scroll_to_y_f64(&mut self, key: impl Into<String>, y: f64) {
        self.push_scroll_to(key.into(), None, Some(y));
    }
    /// Instant relative scroll in wide `f64` points on one or both axes (`None` leaves that axis
    /// untouched), accumulating from each axis's current target.
    #[inline] #[doc(hidden)] pub fn scroll_by_f64(&mut self, key: impl Into<String>, dx: Option<f64>, dy: Option<f64>) {
        self.push_scroll_by(key.into(), dx, dy);
    }
    /// Glide the scroll viewport keyed `key` (or the nearest one containing it) to show its
    /// content from (`x`, `y`) points in, on the spring [`Tx::scroll_to_bottom`] uses, as a
    /// "focus" or "back to the start" button does. Each offset is clamped to the content,
    /// rechecked as the glide runs (virtual rows measure as they mount); axes the viewport
    /// doesn't scroll are ignored, so a vertical list takes `y` alone. The wheel, a fling or
    /// another request takes over mid-glide, a request keeping its speed. Reduced motion, and a
    /// settled frame, jump. [`Tx::scroll_to_with`] picks the spring.
    #[inline] pub fn scroll_to(&mut self, key: impl Into<String>, x: f32, y: f32) {
        self.push_scroll_glide(key.into(), x, y, ScrollGlide::new());
    }
    /// [`Tx::scroll_to`] on `spring` instead of the default glide. A request that arrives
    /// mid-glide keeps the glide's speed, so a selection moved by key repeat, each press asking
    /// for the next row, scrolls in one continuous motion rather than in steps. A quicker spring
    /// covers more of the way on the first frame:
    ///
    /// ```
    /// # let mut tx = rune::Tx::default();
    /// # let row_top = 640.0;
    /// // ↓ moved the selection: keep its row in view, on a quicker spring than the default.
    /// tx.scroll_to_with("board", 0.0, row_top, rune::Spring::new(0.18, 0.0));
    /// ```
    #[inline] pub fn scroll_to_with(&mut self, key: impl Into<String>, x: f32, y: f32, spring: crate::Spring) {
        self.push_scroll_glide(key.into(), x, y, ScrollGlide::new().spring(spring));
    }
    /// Like [`Self::scroll_to_with`], but treats the glide as hand-driven input (matching a mouse
    /// wheel notch): reports [`crate::ScrollSource::Direct`] in [`El::on_scroll_offset`],
    /// releases the hover hold so hover follows content moving under a
    /// still pointer while gliding, dismisses open help tooltips, and cancels any held press
    /// inside the scrolled viewport so releasing after scrolling does not click it.
    ///
    /// ```
    /// # let mut tx = rune::Tx::default();
    /// # let target = 240.0;
    /// tx.scroll_to_with_hand("board", 0.0, target, rune::WheelCurve::FAST_START_SPRING);
    /// ```
    #[inline] pub fn scroll_to_with_hand(&mut self, key: impl Into<String>, x: f32, y: f32, spring: crate::Spring) {
        self.push_scroll_glide(key.into(), x, y, ScrollGlide::new().spring(spring).hand(true));
    }
    /// Glide the scroll viewport keyed `key` (or the nearest one containing it) to show its
    /// content from (`x`, `y`) points in, configured by `options` ([`ScrollGlide`]).
    ///
    /// With [`ScrollGlide::default()`], behaves identically to [`Tx::scroll_to`]. Chain
    /// [`ScrollGlide::spring`], [`ScrollGlide::hand`], and [`ScrollGlide::pre_jump`] to compose
    /// a custom spring, hand-driven semantics (as [`Tx::scroll_to_with_hand`]), or a continuous
    /// glide from the current offset without the two-viewport pre-jump clamp on both axes.
    /// Mid-glide wheel, trackpad, and touch input still takes over from the currently displayed
    /// offset, and reduced motion, [`Tx::instant`], and settled frames still jump.
    ///
    /// ```
    /// # let mut tx = rune::Tx::default();
    /// # let target = 2100.0;
    /// tx.scroll_to_glide(
    ///     "feed",
    ///     0.0,
    ///     target,
    ///     rune::ScrollGlide::new()
    ///         .spring(rune::Spring::new(0.18, 0.0))
    ///         .pre_jump(false),
    /// );
    /// ```
    #[inline] pub fn scroll_to_glide(&mut self, key: impl Into<String>, x: f32, y: f32, options: ScrollGlide) {
        self.push_scroll_glide(key.into(), x, y, options);
    }
    #[inline(never)] fn push_scroll_glide(&mut self, key: String, x: f32, y: f32, options: ScrollGlide) {
        let mut req = crate::runtime::ScrollRequest::to(key, Some(f64::from(x)), Some(f64::from(y)))
            .pre_jump(options.uses_pre_jump());
        let curve = options.motion_curve();
        if !curve.is_instant() { req = req.glide_curve(curve); }
        if options.is_hand() { req = req.source(crate::ScrollSource::Direct).by_hand(); }
        self.cold_mut().scroll_offsets.push(req);
    }
    /// Turns mouse-wheel notch easing on or off for this window from now on, as
    /// [`App::wheel_glide`](crate::App::wheel_glide) configures at launch (default `true`).
    ///
    /// Turning it off while a notch ease is in flight lands that ease at its target on the next
    /// frame. Touchpad scrolling is unaffected.
    pub fn set_wheel_glide(&mut self, on: bool) {
        self.cold_mut().wheel_glide = Some(on);
    }
    /// Sets the easing curve whole mouse-wheel notches use for this window when wheel glide is
    /// enabled, as [`App::wheel_curve`](crate::App::wheel_curve) configures at launch (default
    /// [`crate::WheelCurve::Chromium`]).
    ///
    /// Subsequent notches (including a notch retargeting an in-flight ease) use `curve`.
    pub fn set_wheel_curve(&mut self, curve: crate::WheelCurve) {
        self.cold_mut().wheel_curve = Some(curve);
    }
    /// Turns synthesized phased-trackpad rubber-band and release momentum coasting on or off for
    /// this window from now on, as [`App::trackpad_momentum`](crate::App::trackpad_momentum)
    /// configures at launch.
    ///
    /// Turning it off while a trackpad pan, overscroll rebound, or coast is active immediately
    /// clamps any overscroll back into bounds and stops coasting.
    pub fn set_trackpad_momentum(&mut self, on: bool) {
        self.cold_mut().trackpad_momentum = Some(on);
    }
    /// Sets the multiplier applied to precise trackpad/touchpad scroll deltas for this window from
    /// now on, as [`App::trackpad_scroll_multiplier`](crate::App::trackpad_scroll_multiplier)
    /// configures at launch (default `1.0`).
    ///
    /// Positive finite values scale subsequent precise deltas before pan and velocity tracking (so
    /// coasting scales too); zero, negative, or non-finite values restore `1.0`. Discrete
    /// mouse-wheel notches, touchscreen pans, and pinch zoom are unaffected.
    pub fn set_trackpad_scroll_multiplier(&mut self, multiplier: f32) {
        self.cold_mut().trackpad_scroll_multiplier =
            Some(crate::runtime_pods::app::normalize_trackpad_scroll_multiplier(multiplier));
    }
    /// [`Tx::scroll_to`] without the glide. An app stepping its own glide calls it each frame:
    /// hover under a still pointer then holds while the content moves and resolves once the
    /// frame after the last step, as it does for a glide.
    #[inline] pub fn scroll_to_instant(&mut self, key: impl Into<String>, x: f32, y: f32) {
        self.push_scroll_to(key.into(), Some(f64::from(x)), Some(f64::from(y)));
    }
    /// Like [`Self::scroll_to_instant`], taking wide `f64` offsets to preserve precision past
    /// `2^24` points.
    #[inline] pub fn scroll_to_instant_f64(&mut self, key: impl Into<String>, x: f64, y: f64) {
        self.push_scroll_to(key.into(), Some(x), Some(y));
    }
    #[doc(hidden)]
    #[inline] pub fn scroll_bar_to(&mut self, key: impl Into<String>, x: f32, y: f32) {
        self.push_scroll_bar_to(key.into(), x, y);
    }
    /// Move the vertical scroll viewport around the element or [`crate::TextHighlight`] keyed
    /// `key` so its top sits `at` points below the viewport's top, clamped to the content's ends:
    /// a page that opens on a heading lands it just under its bar. It's placed from the layout of the commit this
    /// handler causes, so the frame that first draws a new page draws it there, and unlike
    /// [`Tx::scroll_into_view`] where it lands doesn't depend on where the view was or what was
    /// stuck over it. Instant; any momentum or glide stops. A virtual row that isn't mounted
    /// lands too: the jump goes where its list's estimates put it, which mounts it, and is placed
    /// again from its layout before the frame draws, the rows it mounts there showing at once.
    /// `"row/mark"` lands element or highlight `mark` anywhere inside the element keyed `row`,
    /// including a virtual row that isn't mounted yet: one request, one jump.
    #[inline] pub fn scroll_key_to(&mut self, key: impl Into<String>, at: f32) {
        self.push_scroll_anchored(key.into(), f64::from(at), crate::runtime::ScrollKeyAnchor::Top);
    }
    /// Restores a captured [`crate::ScrollAnchor`] in wide `f64` precision, placing `anchor.key`
    /// so the viewport starts `anchor.local_offset` points into the row.
    pub fn scroll_to_anchor(&mut self, anchor: crate::ScrollAnchor) {
        let at = anchor.viewport_relative_start();
        self.push_scroll_anchored(anchor.key, at, crate::runtime::ScrollKeyAnchor::Anchor);
    }
    /// Move the vertical scroll viewport around the element or [`crate::TextHighlight`] keyed
    /// `key` so its vertical midpoint sits `center_y` points below the viewport's top, snapped to
    /// whole device pixels (`round(offset * scale) / scale`) as Chromium's `scrollTo({ top })`
    /// does. For a [`crate::TextHighlight`], the midpoint is taken from the highlight's inline
    /// font-metric box (`[baseline - ascent, baseline + descent]`, matching Blink's
    /// `Range::getBoundingClientRect()`). Instant; any momentum or glide stops.
    #[inline] pub fn scroll_key_center_at(&mut self, key: impl Into<String>, center_y: f32) {
        self.push_scroll_anchored(key.into(), f64::from(center_y), crate::runtime::ScrollKeyAnchor::CenterSnapped);
    }
    /// Move the vertical scroll viewport keyed `viewport` (or the nearest one containing it) so
    /// the element, virtual row, or [`crate::TextHighlight`] keyed `key` inside it sits with its
    /// top `at` points below the viewport's top (clamped to the content's ends), and keep holding
    /// it there across subsequent commits, virtual-row mounts and measurements, prepends, row
    /// height changes, and viewport resizes.
    ///
    /// Detaches `stick_bottom` while active (including when clamped at the bottom or before the
    /// content overflows) and also holds at the top of the content. If `key` is not in the
    /// viewport yet (for example while a page is still loading), the hold waits and lands once it
    /// appears. `"row/mark"` targets an element or highlight inside `row`, including an unmounted
    /// virtual row.
    ///
    /// The hold ends on the first vertical user scroll gesture (wheel, trackpad, touch, or
    /// scrollbar drag), key scroll, another vertical programmatic scroll on that viewport,
    /// [`Tx::release_hold`], or when the viewport unmounts; sibling viewports are unaffected.
    /// Observe whether a hold is active via [`crate::ScrollPos::held`] (from
    /// [`El::on_scroll_offset`], [`El::on_scroll_offset_state`], or [`Tx::read_scroll_offset`]).
    /// Missing viewports, empty keys, and non-finite `at` values are quiet no-ops.
    #[inline] pub fn hold_key_at(&mut self, viewport: impl Into<String>, key: impl Into<String>, at: f32) {
        self.push_scroll_hold(viewport.into(), Some((key.into(), f64::from(at))));
    }
    /// Release any active [`Tx::hold_key_at`] anchor on the vertical scroll viewport keyed
    /// `viewport` (or the nearest one containing it) without changing its current scroll offset.
    /// A `stick_bottom` viewport stays detached where it stands until scrolled back to its end.
    /// Missing viewports and viewports without an active hold are quiet no-ops.
    #[inline] pub fn release_hold(&mut self, viewport: impl Into<String>) {
        self.push_scroll_hold(viewport.into(), None);
    }
    /// Stop any running glide, momentum or wheel ease on both axes of the scroll viewport keyed
    /// `key` (or the nearest one containing it), holding it at its current offset, and drop any
    /// pending reveal ([`Tx::scroll_into_view`] or [`Tx::scroll_center`]) targeting it. A
    /// `stick_bottom` viewport already pinned to its end stays pinned. Another scroll request
    /// made in the same transaction runs after it from rest.
    ///
    /// ```
    /// # let mut tx = rune::Tx::default();
    /// // Freeze a running glide or fling where it currently sits.
    /// tx.stop_scroll("list");
    /// ```
    #[inline] pub fn stop_scroll(&mut self, key: impl Into<String>) {
        self.push_scroll_stop(key.into());
    }
    /// Release the scroll viewport keyed `key` (or the nearest one containing it) into the
    /// runtime's decaying momentum with `velocity` in logical pointer/content points per second
    /// (`+x` moves content right, `+y` moves content down), matching [`crate::Drag::velocity`].
    ///
    /// Axes the viewport does not scroll are ignored; non-finite components normalize to `0.0`
    /// and finite components clamp to `±8000.0` pt/s. Horizontal velocity respects [`El::dir`]
    /// flow (LTR/RTL). Respects [`El::overscroll_behavior`] (elastic overscroll and spring
    /// rebound unless [`crate::OverscrollBehavior::None`]) and CSS Scroll Snap targets; a new
    /// mouse press or [`Tx::stop_scroll`] halts the coast. Under [`Tx::instant`], [`Tx::settle`],
    /// reduced motion, or a settled frame, momentum is skipped and any active CSS Scroll Snap
    /// target lands at rest (use [`Tx::fling_with`] with
    /// [`ScrollFling::keep_under_reduced_motion`] to opt into keeping the glide under reduced
    /// motion).
    ///
    /// ```
    /// # let mut tx = rune::Tx::default();
    /// // Release a mouse-dragged viewport into decaying momentum on drag end:
    /// tx.fling("list", [0.0, -900.0]);
    /// ```
    #[inline] pub fn fling(&mut self, key: impl Into<String>, velocity: [f32; 2]) {
        self.push_scroll_fling(key.into(), velocity, ScrollFling::new());
    }
    /// Like [`Tx::fling`], configured with `options` ([`ScrollFling`]).
    ///
    /// Pass [`ScrollFling::new`] for the default touch-parity exponential decay, or
    /// [`ScrollFling::deceleration`] for constant linear deceleration in logical points per second
    /// squared (`pt/s²`). On 2D [`El::scroll_xy`] viewports, constant deceleration is decomposed
    /// radially along the 2D velocity vector so diagonal flings travel in a straight line and stop
    /// simultaneously; CSS Scroll Snap projects the exact `v² / (2a)` landing distance.
    ///
    /// Chain [`ScrollFling::keep_under_reduced_motion`] with `true` to keep the glide running
    /// under reduced motion (explicit [`Tx::instant`], [`Tx::settle`], and settled frames still
    /// land immediately; pass `!cx.system_reduced_motion()` to honor OS Reduce Motion while
    /// bypassing [`Cx::reduced_motion`](crate::Cx::reduced_motion)).
    ///
    /// ```
    /// # let mut tx = rune::Tx::default();
    /// // Brake at a constant 1500 pt/s² to exact rest:
    /// tx.fling_with("list", [0.0, -600.0], rune::ScrollFling::deceleration(1500.0));
    /// ```
    #[inline] pub fn fling_with(&mut self, key: impl Into<String>, velocity: [f32; 2], options: ScrollFling) {
        self.push_scroll_fling(key.into(), velocity, options);
    }
    /// Release `stick_bottom` bottom-following on the vertical scroll viewport keyed `key` (or
    /// the nearest one containing it) without changing its current scroll offset. Also halts any
    /// in-flight glide to the bottom ([`Tx::scroll_to_bottom`]) where it stands and prevents
    /// pending reveals on that viewport from pinning to its end.
    ///
    /// Unlike [`Tx::stop_scroll`], which keeps an already-pinned viewport pinned, this detaches
    /// even while standing at the bottom (including before content overflows), so newly appended
    /// rows leave the reader where they are. Scrolling back to the bottom with the wheel,
    /// trackpad, touch or keys (or calling [`Tx::scroll_to_bottom`]) re-arms `stick_bottom`
    /// follow normally. Non-`stick_bottom` and missing viewports are quiet no-ops.
    ///
    /// Composing this with a reveal (such as [`Tx::scroll_center_in`] or
    /// [`Tx::scroll_center_highlight_unless_visible_in_instant`]) in the same transaction keeps
    /// the viewport detached even when the target is already visible or centring clamps to the
    /// bottom.
    ///
    /// ```
    /// # let mut tx = rune::Tx::default();
    /// // Hold the reader on the visible find match while new transcript output streams in.
    /// tx.release_stick_bottom("chat");
    /// ```
    #[inline] pub fn release_stick_bottom(&mut self, key: impl Into<String>) {
        self.push_scroll_release(key.into());
    }
    /// Keep the element keyed `key` (or at that path) where it shows on screen across the
    /// commit this handler causes, by moving the nearest vertical scroll viewport around it. A
    /// stuck [`El::sticky_top`] header that collapses its section stays under the pointer
    /// instead of jumping up with the content, and one that expands stays put as its rows open
    /// below it. Its top edge is what holds, measured where the last frame drew it, stuck shift
    /// included; the offset is clamped to the content, and a `stick_bottom` viewport that lands
    /// on its end follows it again. Scroll compensation follows the drawn element while
    /// layout and growth springs run; other rows keep animating. A scroll asked for in the
    /// same handler, or subsequent wheel input, wins.
    #[inline] pub fn keep_on_screen(&mut self, key: impl Into<String>) {
        self.push_keep_on_screen(key.into());
    }
    /// Routes the current [`El::on_wheel`] event to the scroll viewport keyed `key` (or the
    /// nearest scrollable ancestor containing it) using Rune's native wheel smoothing, notch
    /// gliding, clamping, and scroll chaining, and transfers wheel gesture ownership (including
    /// follow-up `Moved` / `Ended` deltas and trackpad momentum continuation) to that viewport.
    ///
    /// `key` is resolved with the same nearest-scope lookup as [`El::wheel_scrolls`]: inside the
    /// handling element first, then walking up its ancestors, so sibling panes that key their
    /// viewports alike route to their own viewport. When the nearest-scope match is missing,
    /// exiting, or blocked by a modal, the wheel event is dropped as a quiet no-op without
    /// scrolling what sits under the pointer or bubbling to outer handlers.
    ///
    /// The handler's `bool` return value still controls whether its state mutations request a
    /// view commit (`true` to commit, or `true` with [`Tx::live_only`] to skip rebuilding the
    /// view; `false` when only forwarding the scroll). Calling this alongside
    /// [`Tx::release_wheel_owner`] in the same handler keeps the last call. No-op outside
    /// [`El::on_wheel`] and for handler-only touchscreen pans (`WheelEvent::touch == true`).
    ///
    /// ```
    /// # let mut tx = rune::Tx::default();
    /// tx.forward_wheel_to("transcript");
    /// ```
    #[inline] pub fn forward_wheel_to(&mut self, key: impl Into<String>) {
        self.forward_wheel_with_inner(key.into(), WheelForward::new());
    }

    /// Like [`Self::forward_wheel_to`], forwarding a caller-transformed [`WheelEvent`] (for example
    /// after applying a custom `ticks`, `page`, `unrouted_dy`, or DPI-snapping delta policy inside
    /// [`El::on_wheel`]) to the nearest-scope viewport keyed `key`.
    ///
    /// Subsequent deltas of the same gesture remain routed through the calling `on_wheel` handler
    /// so the transformation policy applies to every forwarded delta. The runtime preserves the
    /// original window-space pointer coordinates `(x, y)` for routing and vertical-run tracking.
    #[inline] pub fn forward_wheel_event_to(
        &mut self,
        key: impl Into<String>,
        event: crate::input::canvas_input::WheelEvent,
    ) {
        self.forward_wheel_with_inner(key.into(), WheelForward::new().event(event).keep_handler(true));
    }

    /// Like [`Self::forward_wheel_to`], configured with `options` ([`WheelForward`]).
    ///
    /// With [`WheelForward::default()`], behaves identically to [`Self::forward_wheel_to`]. Chain
    /// [`WheelForward::curve`] for a gesture-scoped notch-easing curve (including scroll-chained
    /// ancestors) without mutating [`Self::set_wheel_curve`], [`WheelForward::event`] for a
    /// caller-transformed [`crate::WheelEvent`], and [`WheelForward::keep_handler`]`(true)` to
    /// keep this [`El::on_wheel`] handler invoked on subsequent deltas of the same gesture (for
    /// example to stiffen the spring during a fast wheel burst) without claiming the scroll or
    /// triggering view rebuilds.
    ///
    /// ```
    /// # let mut tx = rune::Tx::default();
    /// let spring = rune::Spring::new(0.10, 0.0);
    /// tx.forward_wheel_with(
    ///     "article",
    ///     rune::WheelForward::new()
    ///         .curve(rune::WheelCurve::Spring(spring))
    ///         .keep_handler(true),
    /// );
    /// ```
    #[inline] pub fn forward_wheel_with(&mut self, key: impl Into<String>, options: WheelForward) {
        self.forward_wheel_with_inner(key.into(), options);
    }

    #[inline(never)] fn forward_wheel_with_inner(&mut self, key: String, options: WheelForward) {
        let cold = self.cold_mut();
        cold.wheel_route = Some(crate::input::canvas_input::WheelRoute::ForwardTo(key));
        cold.wheel_forward_event = options.event.map(Box::new);
        cold.wheel_forward_curve = options.curve;
        cold.wheel_forward_keep_handler = options.keep_handler;
    }
    /// Releases [`El::on_wheel`] gesture ownership for the current wheel event and re-dispatches
    /// it against the live `on_wheel` and scroll hit chain currently under the pointer
    /// (respecting raised overlays, active modals, and [`El::wheel_passes_below`]), skipping
    /// handlers already visited for this event.
    ///
    /// Unlike plainly returning `false` from an owning handler—which bubbles only up the owning
    /// element's ancestors—this lets an owning rail or side panel hand off mid-gesture (including
    /// during phased trackpad `Moved` or momentum continuation) once the pointer drifts onto a
    /// sibling scroll viewport or covering popover. Whichever handler or scroll viewport handles
    /// the re-dispatched event owns the remainder of the gesture.
    ///
    /// The handler's `bool` return value still controls whether its own state mutations request a
    /// view commit (`false` when only releasing ownership). Calling this alongside
    /// [`Tx::forward_wheel_to`] in the same handler keeps the last call. For handler-only
    /// touchscreen pans (`WheelEvent::touch == true`), drops the handler's lock without scrolling
    /// viewports. No-op outside [`El::on_wheel`].
    ///
    /// ```
    /// # let mut tx = rune::Tx::default();
    /// tx.release_wheel_owner();
    /// ```
    pub fn release_wheel_owner(&mut self) {
        let cold = self.cold_mut();
        cold.wheel_route = Some(crate::input::canvas_input::WheelRoute::Release);
        cold.wheel_forward_event = None;
        cold.wheel_forward_curve = None;
        cold.wheel_forward_keep_handler = false;
    }

    #[inline(never)]
    fn grow_visible_tail_from_inner(&mut self, stack: String, row: String, panel: String) {
        let cold = self.cold_mut();
        cold.grow_live(stack.clone(), false);
        cold.tail_rooms.push((stack, row, panel));
    }

    #[inline(never)]
    fn push_scroll_into_view(&mut self, scope: Option<String>, key: String) {
        self.cold_mut().scroll_to.push(crate::runtime::ScrollReveal::into_view(scope, key));
    }

    #[inline(never)]
    fn push_scroll_center(&mut self, scope: Option<String>, key: String, unless_visible: bool, animated: bool) {
        let reveal = if unless_visible {
            crate::runtime::ScrollReveal::center_unless_visible(scope, key, animated)
        } else {
            crate::runtime::ScrollReveal::center(scope, key, animated)
        };
        self.cold_mut().scroll_to.push(reveal);
    }

    #[inline(never)]
    fn push_scroll_center_highlight(&mut self, scope: String, row: String, highlight: String, unless_visible: bool, animated: bool) {
        let reveal = if unless_visible {
            crate::runtime::ScrollReveal::center_highlight_unless_visible(Some(scope), row, highlight, animated)
        } else {
            crate::runtime::ScrollReveal::center_highlight(Some(scope), row, highlight, animated)
        };
        self.cold_mut().scroll_to.push(reveal);
    }

    #[inline(never)] fn push_scroll_bottom(&mut self, key: String, animated: bool) {
        self.cold_mut().scroll_bottom.push((key, animated));
    }
    #[inline(never)] fn push_scroll_page(&mut self, key: String, pages: i32, source: crate::ScrollSource) {
        self.cold_mut().scroll_pages.push((key, pages, source));
    }
    #[inline(never)] fn push_scroll_to(&mut self, key: String, x: Option<f64>, y: Option<f64>) {
        self.cold_mut().scroll_offsets.push(crate::runtime::ScrollRequest::to(key, x, y));
    }
    #[inline(never)] fn push_scroll_by(&mut self, key: String, dx: Option<f64>, dy: Option<f64>) {
        self.cold_mut().scroll_offsets.push(crate::runtime::ScrollRequest::by(key, dx, dy));
    }
    #[inline(never)] fn push_scroll_bar_to(&mut self, key: String, x: f32, y: f32) {
        self.cold_mut().scroll_offsets.push(crate::runtime::ScrollRequest::to(key, Some(f64::from(x)), Some(f64::from(y))).source(crate::ScrollSource::Direct));
    }
    #[inline(never)] fn push_scroll_anchored(&mut self, key: String, at: f64, anchor: crate::runtime::ScrollKeyAnchor) {
        self.cold_mut().scroll_offsets.push(crate::runtime::ScrollRequest::anchored(key, at, anchor));
    }
    /// Atomically shifts a scroll viewport's current offset by `offset_delta` and any in-flight
    /// smooth-scroll destination (glide or notched wheel ease) by `target_delta` (`[x, y]` in
    /// points) without flushing layout or cancelling momentum.
    ///
    /// When `offset_delta != target_delta` during a notched wheel ease, the ease is retargeted to
    /// its shifted destination without rescaling. Under [`Tx::live_only`], upper-bound clamping is
    /// deferred until the next layout commit updates the viewport's maximum scroll offset.
    /// Non-finite delta components are treated as `0.0`.
    #[inline] pub fn shift_scroll_ends(&mut self, key: impl Into<String>, offset_delta: [f32; 2], target_delta: [f32; 2]) {
        self.push_scroll_shift(key.into(), offset_delta, target_delta);
    }
    #[inline(never)] fn push_scroll_shift(&mut self, key: String, offset_delta: [f32; 2], target_delta: [f32; 2]) {
        let defer = self.live_only;
        self.cold_mut().scroll_shifts.push((key, offset_delta, target_delta, defer));
    }
    #[inline(never)] fn push_scroll_stop(&mut self, key: String) { self.cold_mut().scroll_stops.push(key); }
    #[inline(never)] fn push_scroll_fling(&mut self, key: String, velocity: [f32; 2], options: ScrollFling) {
        self.cold_mut().scroll_flings.push((key, velocity, options));
    }
    #[inline(never)] fn push_scroll_release(&mut self, key: String) { self.cold_mut().scroll_releases.push(key); }
    #[inline(never)] fn push_scroll_hold(&mut self, viewport: String, op: Option<(String, f64)>) {
        self.cold_mut().scroll_holds.push((viewport, op));
    }
    #[inline(never)] fn push_keep_on_screen(&mut self, key: String) { self.cold_mut().keep_on_screen.push(key); }
}
