//! `Tx`'s scroll requests: revealing a row, moving a viewport to its end, a page or an
//! offset, and holding an element where it shows.
//!
//! None of them follows the change's motion ([`Tx::motion`], [`Tx::motion_curve`]): a glide
//! runs on `tok::motion::GLIDE`, or on the spring [`Tx::scroll_to_with`] takes, and every other
//! request moves at once.

#[cfg(doc)]
use crate::El;
use crate::Tx;

impl Tx {
    /// Let newly inserted and resizing rows at the visible end of this virtual growth stack
    /// grow through a linear feather on their usual springs. For a live arrival, not a page
    /// load. Rows that trade places carry their contents with them. The selector names the
    /// stack, not the scroll viewport. This neither scrolls to the end nor animates other
    /// layout or chrome. A reader scrolled away, a resizing viewport, reduced motion, the
    /// first paint and an explicit `instant()` or `settle()` still land.
    pub fn grow_visible_tail(&mut self, stack: impl Into<String>) {
        self.request_live_growth(stack.into(), false);
    }

    /// Like [`Self::grow_visible_tail`], but a row crossing a neighbour also carries its
    /// changing paint and child exits. A resizing row carries its inset, and a stationary
    /// neighbour can round its joined corners. This applies only to this live commit.
    pub fn grow_visible_tail_with_ink(&mut self, stack: impl Into<String>) {
        self.request_live_growth(stack.into(), true);
    }

    pub(crate) fn request_live_growth(&mut self, stack: String, ink: bool) {
        self.cold_mut().grow_live(stack, ink);
    }

    /// A newly delivered `row` in `stack` takes room from a panel immediately below its
    /// viewport. If the panel gives the viewport exactly the height it loses, move that
    /// shared edge on the incoming row's growth, not a second spring. Otherwise the usual
    /// `grow_visible_tail` rules apply. `panel` names its occupied space, excluding overlaps.
    pub fn grow_visible_tail_from(&mut self, stack: impl Into<String>, row: impl Into<String>, panel: impl Into<String>) {
        let stack = stack.into();
        self.grow_visible_tail(stack.clone());
        self.cold_mut().tail_rooms.push((stack, row.into(), panel.into()));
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
    pub fn scroll_into_view(&mut self, key: impl Into<String>) {
        self.cold_mut().scroll_to.push(crate::runtime::ScrollReveal::into_view(None, key.into()));
    }
    /// [`Tx::scroll_into_view`] for row `key` inside the element keyed `scope` only, scrolling
    /// only viewports at or inside `scope` so lists that key their rows alike (a file tree and a
    /// diff, both by path) don't reveal each other's rows and outer viewports stay put.
    pub fn scroll_into_view_in(&mut self, scope: impl Into<String>, key: impl Into<String>) {
        self.cold_mut().scroll_to.push(crate::runtime::ScrollReveal::into_view(Some(scope.into()), key.into()));
    }
    /// Reveal and vertically centre a keyed element, virtual row or [`crate::TextHighlight`],
    /// gliding on the spring [`Tx::scroll_to`] uses (a jump under [`Tx::instant`], reduced
    /// motion or a settled frame). `"row/mark"` mounts virtual row `row` first and centres
    /// `mark` inside it.
    pub fn scroll_center(&mut self, key: impl Into<String>) {
        self.cold_mut().scroll_to.push(crate::runtime::ScrollReveal::center(None, key.into(), true));
    }
    /// [`Tx::scroll_center`] inside the element keyed `scope` only, scrolling only viewports at
    /// or inside `scope`.
    pub fn scroll_center_in(&mut self, scope: impl Into<String>, key: impl Into<String>) {
        self.cold_mut().scroll_to.push(crate::runtime::ScrollReveal::center(Some(scope.into()), key.into(), true));
    }
    /// [`Tx::scroll_center_in`] without the glide.
    pub fn scroll_center_in_instant(&mut self, scope: impl Into<String>, key: impl Into<String>) {
        self.cold_mut().scroll_to.push(crate::runtime::ScrollReveal::center(Some(scope.into()), key.into(), false));
    }
    /// Glide the scroll viewport keyed `key` (or the one containing it) to its bottom, as a
    /// "jump to latest" button does. A `stick_bottom` viewport follows the end again once it
    /// lands. Long distances cut to two viewports from the end first; reduced motion jumps.
    pub fn scroll_to_bottom(&mut self, key: impl Into<String>) {
        self.cold_mut().scroll_bottom.push((key.into(), true));
    }
    /// [`Tx::scroll_to_bottom`] without the glide.
    pub fn scroll_to_bottom_instant(&mut self, key: impl Into<String>) {
        self.cold_mut().scroll_bottom.push((key.into(), false));
    }
    /// Page the scroll viewport keyed `key` (or the one containing it) by `pages` pages, down
    /// for positive, as Page Up and Page Down do: a page is 90% of its height, the move is
    /// instant and clamped, and a `stick_bottom` viewport that lands on its end follows it
    /// again. An app routes the page keys itself with it, e.g. from a composer's
    /// `on_input_key` to the message list.
    pub fn scroll_page(&mut self, key: impl Into<String>, pages: i32) {
        self.cold_mut().scroll_pages.push((key.into(), pages, crate::ScrollSource::Programmatic));
    }
    #[doc(hidden)]
    pub fn scroll_bar_page(&mut self, key: impl Into<String>, pages: i32) {
        self.cold_mut().scroll_pages.push((key.into(), pages, crate::ScrollSource::Direct));
    }
    /// Move the horizontal scroll viewport keyed `key` (or the nearest one containing it) so it
    /// shows its content from `x` points in, clamped to its ends: 0 is the start, as a carousel's
    /// "back to the first" does. Instant; any momentum stops. See [`El::scroll_x`].
    pub fn scroll_to_x(&mut self, key: impl Into<String>, x: f32) {
        self.cold_mut().scroll_offsets.push(crate::runtime::ScrollRequest { key: key.into(), x: Some(x), y: None, glide: None, anchor: crate::runtime::ScrollAnchor::None, source: crate::ScrollSource::Programmatic, hand: false });
    }
    /// Move the vertical scroll viewport keyed `key` (or the nearest one containing it) so it
    /// shows its content from `y` points down, clamped to its ends. Instant; any momentum or
    /// glide stops, and a `stick_bottom` viewport that lands on its end follows it again.
    pub fn scroll_to_y(&mut self, key: impl Into<String>, y: f32) {
        self.cold_mut().scroll_offsets.push(crate::runtime::ScrollRequest { key: key.into(), x: None, y: Some(y), glide: None, anchor: crate::runtime::ScrollAnchor::None, source: crate::ScrollSource::Programmatic, hand: false });
    }
    /// Glide the scroll viewport keyed `key` (or the nearest one containing it) to show its
    /// content from (`x`, `y`) points in, on the spring [`Tx::scroll_to_bottom`] uses, as a
    /// "focus" or "back to the start" button does. Each offset is clamped to the content,
    /// rechecked as the glide runs (virtual rows measure as they mount); axes the viewport
    /// doesn't scroll are ignored, so a vertical list takes `y` alone. The wheel, a fling or
    /// another request takes over mid-glide, a request keeping its speed. Reduced motion, and a
    /// settled frame, jump. [`Tx::scroll_to_with`] picks the spring.
    pub fn scroll_to(&mut self, key: impl Into<String>, x: f32, y: f32) {
        self.cold_mut().scroll_offsets.push(crate::runtime::ScrollRequest { key: key.into(), x: Some(x), y: Some(y), glide: Some(crate::tok::motion::GLIDE), anchor: crate::runtime::ScrollAnchor::None, source: crate::ScrollSource::Programmatic, hand: false });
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
    pub fn scroll_to_with(&mut self, key: impl Into<String>, x: f32, y: f32, spring: crate::Spring) {
        self.cold_mut().scroll_offsets.push(crate::runtime::ScrollRequest { key: key.into(), x: Some(x), y: Some(y), glide: Some(spring), anchor: crate::runtime::ScrollAnchor::None, source: crate::ScrollSource::Programmatic, hand: false });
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
    pub fn scroll_to_with_hand(&mut self, key: impl Into<String>, x: f32, y: f32, spring: crate::Spring) {
        self.cold_mut().scroll_offsets.push(crate::runtime::ScrollRequest { key: key.into(), x: Some(x), y: Some(y), glide: Some(spring), anchor: crate::runtime::ScrollAnchor::None, source: crate::ScrollSource::Direct, hand: true });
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
    /// [`Tx::scroll_to`] without the glide. An app stepping its own glide calls it each frame:
    /// hover under a still pointer then holds while the content moves and resolves once the
    /// frame after the last step, as it does for a glide.
    pub fn scroll_to_instant(&mut self, key: impl Into<String>, x: f32, y: f32) {
        self.cold_mut().scroll_offsets.push(crate::runtime::ScrollRequest { key: key.into(), x: Some(x), y: Some(y), glide: None, anchor: crate::runtime::ScrollAnchor::None, source: crate::ScrollSource::Programmatic, hand: false });
    }
    #[doc(hidden)]
    pub fn scroll_bar_to(&mut self, key: impl Into<String>, x: f32, y: f32) {
        self.cold_mut().scroll_offsets.push(crate::runtime::ScrollRequest { key: key.into(), x: Some(x), y: Some(y), glide: None, anchor: crate::runtime::ScrollAnchor::None, source: crate::ScrollSource::Direct, hand: false });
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
    pub fn scroll_key_to(&mut self, key: impl Into<String>, at: f32) {
        self.cold_mut().scroll_offsets.push(crate::runtime::ScrollRequest { key: key.into(), x: None, y: Some(at), glide: None, anchor: crate::runtime::ScrollAnchor::Top, source: crate::ScrollSource::Programmatic, hand: false });
    }
    /// Move the vertical scroll viewport around the element or [`crate::TextHighlight`] keyed
    /// `key` so its vertical midpoint sits `center_y` points below the viewport's top, snapped to
    /// whole device pixels (`round(offset * scale) / scale`) as Chromium's `scrollTo({ top })`
    /// does. For a [`crate::TextHighlight`], the midpoint is taken from the highlight's inline
    /// font-metric box (`[baseline - ascent, baseline + descent]`, matching Blink's
    /// `Range::getBoundingClientRect()`). Instant; any momentum or glide stops.
    pub fn scroll_key_center_at(&mut self, key: impl Into<String>, center_y: f32) {
        self.cold_mut().scroll_offsets.push(crate::runtime::ScrollRequest { key: key.into(), x: None, y: Some(center_y), glide: None, anchor: crate::runtime::ScrollAnchor::CenterSnapped, source: crate::ScrollSource::Programmatic, hand: false });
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
    pub fn stop_scroll(&mut self, key: impl Into<String>) {
        self.cold_mut().scroll_stops.push(key.into());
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
    pub fn keep_on_screen(&mut self, key: impl Into<String>) {
        self.cold_mut().keep_on_screen.push(key.into());
    }
}
