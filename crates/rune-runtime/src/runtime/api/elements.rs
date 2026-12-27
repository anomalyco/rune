//! Element inspection and hit-test forwarders on `Runtime`.

use super::*;

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    #[inline(always)]
    pub fn element_is_secure(&self, path: &str) -> bool { self.core().element_is_secure(path) }

    #[inline(always)]
    pub fn elements(&self) -> Vec<ElementInfo> { self.core().elements() }

    /// Reachable inline text links from the last presented frame whose `id` starts with `prefix`,
    /// in layout order, with one clipped `[x, y, w, h]` box per line that a primary press can
    /// reach.
    ///
    /// Lines clipped away, covered by an element that takes the press, or blocked by an active
    /// modal or [`El::inert`](crate::El::inert) subtree are left out; links with no reachable line
    /// left are omitted. Nothing is computed until called. From handlers and `poll`, use
    /// [`Tx::find_links`](crate::Tx::find_links).
    #[inline(always)]
    pub fn links(&self, prefix: &str) -> Vec<ShownLink> { self.core().links(prefix) }

    /// Visits every presented element in the last frame without allocating strings or vectors.
    ///
    /// Callable directly (including inside [`App::on_frame_drawn`](crate::App::on_frame_drawn)).
    /// Each [`LayoutNode`] carries stable internal `u64` node IDs, geometry, visual styling,
    /// per-container and cumulative scroll offsets, interaction/privacy flags, and static-only
    /// labels (`role` and `trace_name`) — never dynamic text, labels, keys, or input content.
    #[inline(always)]
    pub fn visit_layout(&self, f: impl FnMut(&LayoutNode)) { self.core().visit_layout(f); }

    /// Snapshot of the element paths rebuilt/repainted by the last commit and the damage
    /// rectangles redrawn by the last presented window frame (in logical window points).
    ///
    /// Callable directly (including inside [`App::on_frame_drawn`](crate::App::on_frame_drawn));
    /// from handlers and `poll`, use [`Tx::read_frame_damage`](crate::Tx::read_frame_damage).
    #[inline(always)]
    pub fn frame_damage(&self) -> FrameDamage { self.core().frame_damage() }

    #[inline(always)]
    pub fn matched_handovers(&self) -> Vec<MatchedHandover> { self.core().matched_handovers() }

    #[inline(always)]
    pub fn find(&self, key: &str) -> Option<(f32, f32)> { self.core().find(key) }

    /// Finishes active animations ([`Self::settle_all`]), renders a frame (`1.0 / 60.0` s),
    /// moves the primary pointer to and clicks the visible centre of the element (or inline link
    /// or text highlight) named `key`, and renders the resulting frame.
    ///
    /// `key` accepts the same selectors as [`Self::find`]: an authored key, a full path, or a
    /// `/`-separated keyed suffix such as `"slider/knob"`. When `key` is partially clipped by a
    /// scroll viewport, clipping ancestor, or the window edge, the click lands at the centre of
    /// its visible intersection.
    ///
    /// Returns [`Err(ClickError)`](ClickError) without sending pointer events when `key` matches
    /// no live (mounted, non-exiting) target, has zero or non-finite drawn size, or is completely
    /// clipped outside its ancestors' clips and the viewport.
    const SYNTHETIC_ACTION_DT: f64 = 1.0 / 60.0;

    #[inline]
    fn settle_and_frame(&mut self) {
        self.settle_all();
        self.frame(Self::SYNTHETIC_ACTION_DT);
    }

    #[inline]
    fn click_point(&mut self, x: f32, y: f32) {
        self.pointer_move(x, y);
        self.pointer_down(x, y);
        self.pointer_up(x, y);
        self.frame(Self::SYNTHETIC_ACTION_DT);
    }

    pub fn try_click(&mut self, key: &str) -> Result<(), ClickError> {
        self.settle_and_frame();
        let (x, y) = self.core().find_click_point(key)?;
        self.click_point(x, y);
        Ok(())
    }

    /// Calls [`Self::try_click`] and panics with its error message if `key` cannot be clicked.
    ///
    /// ```
    /// use rune::{Cx, El, Env, Runtime, col, el};
    ///
    /// fn view(_: &u32, _: &mut Cx<u32>) -> El {
    ///     col().size(200.0, 100.0).child(
    ///         el().key("save").size(80.0, 32.0).on_press(|n: &mut u32| *n += 1),
    ///     )
    /// }
    ///
    /// let mut rt = Runtime::new(0u32, view, (200.0, 100.0), Env::new(true, 1.0));
    /// rt.click("save");
    /// assert_eq!(rt.state, 1);
    /// ```
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn click(&mut self, key: &str) {
        if let Err(err) = self.try_click(key) {
            panic!("{err}");
        }
    }

    /// All live accessible elements matching `role` and computed accessible `name`, in tree order.
    ///
    /// Matches canonical WAI-ARIA role names (such as `"button"`, `"link"`, `"textbox"`), explicit
    /// Rune roles, and AccessKit role names against computed accessible names (`El::label`,
    /// `El::labelled_by`, child text content, and non-truncation `El::help`). Works on unkeyed
    /// controls and inline [`Link`](crate::Link) spans alike.
    #[inline(always)]
    pub fn find_all_by_role(&self, role: &str, name: &str) -> Vec<ElementInfo> {
        self.core().find_all_by_role(role, name)
    }

    /// [`Self::find_all_by_role`] restricted to `within` (a live key or `/`-separated key path)
    /// and its descendants. Returns an empty `Vec` when `within` matches no live element.
    #[inline(always)]
    pub fn find_all_by_role_in(&self, within: &str, role: &str, name: &str) -> Vec<ElementInfo> {
        self.core().find_all_by_role_in(within, role, name)
    }

    /// The single live accessible element matching `role` and computed accessible `name`, failing
    /// with [`RoleQueryError::NotFound`] or [`RoleQueryError::Ambiguous`] (listing every matched
    /// candidate) otherwise.
    #[inline(always)]
    pub fn find_by_role(&self, role: &str, name: &str) -> Result<ElementInfo, RoleQueryError> {
        self.core().find_by_role(role, name)
    }

    /// [`Self::find_by_role`] restricted to `within` (a live key or `/`-separated key path) and
    /// its descendants.
    #[inline(always)]
    pub fn find_by_role_in(
        &self,
        within: &str,
        role: &str,
        name: &str,
    ) -> Result<ElementInfo, RoleQueryError> {
        self.core().find_by_role_in(within, role, name)
    }

    fn try_click_by_role_within(
        &mut self,
        within: Option<&str>,
        role: &str,
        name: &str,
    ) -> Result<(), ClickError> {
        self.settle_and_frame();
        let (x, y) = self.core().find_click_point_by_role(within, role, name)?;
        self.click_point(x, y);
        Ok(())
    }

    /// Finishes active animations, renders a frame, and clicks the visible centre of the single
    /// live accessible element matching `role` and computed accessible `name`.
    ///
    /// Returns [`Err(ClickError)`](ClickError) without sending pointer events when zero or
    /// multiple elements match, or when the matched element has zero size or is clipped outside
    /// visible bounds.
    pub fn try_click_by_role(&mut self, role: &str, name: &str) -> Result<(), ClickError> {
        self.try_click_by_role_within(None, role, name)
    }

    /// [`Self::try_click_by_role`] restricted to `within` (a live key or `/`-separated key path)
    /// and its descendants.
    pub fn try_click_by_role_in(
        &mut self,
        within: &str,
        role: &str,
        name: &str,
    ) -> Result<(), ClickError> {
        self.try_click_by_role_within(Some(within), role, name)
    }

    /// Calls [`Self::try_click_by_role`] and panics with its error message if the target cannot be
    /// clicked.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn click_by_role(&mut self, role: &str, name: &str) {
        if let Err(err) = self.try_click_by_role(role, name) {
            panic!("{err}");
        }
    }

    /// Calls [`Self::try_click_by_role_in`] and panics with its error message if the target cannot
    /// be clicked.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn click_by_role_in(&mut self, within: &str, role: &str, name: &str) {
        if let Err(err) = self.try_click_by_role_in(within, role, name) {
            panic!("{err}");
        }
    }

    fn try_focus_by_role_within(
        &mut self,
        within: Option<&str>,
        role: &str,
        name: &str,
    ) -> Result<(), RoleQueryError> {
        self.settle_and_frame();
        self.core_mut().queue_focus_by_role(within, role, name)?;
        self.frame(Self::SYNTHETIC_ACTION_DT);
        Ok(())
    }

    /// Finishes active animations, renders a frame, and moves keyboard focus to the single live
    /// accessible element matching `role` and computed accessible `name`.
    pub fn try_focus_by_role(&mut self, role: &str, name: &str) -> Result<(), RoleQueryError> {
        self.try_focus_by_role_within(None, role, name)
    }

    /// [`Self::try_focus_by_role`] restricted to `within` (a live key or `/`-separated key path)
    /// and its descendants.
    pub fn try_focus_by_role_in(
        &mut self,
        within: &str,
        role: &str,
        name: &str,
    ) -> Result<(), RoleQueryError> {
        self.try_focus_by_role_within(Some(within), role, name)
    }

    /// Calls [`Self::try_focus_by_role`] and panics with its error message if the target cannot be
    /// focused.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn focus_by_role(&mut self, role: &str, name: &str) {
        if let Err(err) = self.try_focus_by_role(role, name) {
            panic!("{err}");
        }
    }

    /// Calls [`Self::try_focus_by_role_in`] and panics with its error message if the target cannot
    /// be focused.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn focus_by_role_in(&mut self, within: &str, role: &str, name: &str) {
        if let Err(err) = self.try_focus_by_role_in(within, role, name) {
            panic!("{err}");
        }
    }

    #[inline(always)]
    pub fn presented(&self, key: &str) -> Option<([f32; 4], f32)> { self.core().presented(key) }

    /// Visible surfaces drawn strictly on top of `key`'s subtree on the last built frame, in
    /// paint order (back-to-front) and view points (convertible with [`Self::to_window`]).
    ///
    /// Follows Rune's true paint order ([`El::raise`](crate::El::raise),
    /// [`El::paint_order`](crate::El::paint_order), sticky headers, anchored overlays, and
    /// matched flights), followed by any painted [`El::help`](crate::El::help) tooltips and any
    /// active in-app drag preview. Reports filled surfaces (fills, gradients, images,
    /// video/native surfaces, `backdrop_blur`, `system_material`, `effect`, custom shaders, and
    /// terminal grids) while skipping transparent containers, glyphs, icons, borders, outlines,
    /// and shadows, and omits surfaces wholly contained inside an earlier opaque occluder.
    ///
    /// Intended for cutting out opaque overlays and tinting under translucent scrims on host
    /// views placed above the canvas (such as a web DOM `<iframe>` from
    /// [`App::on_frame_drawn`](crate::App::on_frame_drawn) or a native web view).
    #[inline(always)]
    pub fn drawn_above(&self, key: &str) -> Vec<Occluder> { self.core().drawn_above(key) }

    #[inline(always)]
    pub fn element_at(&self, x: f32, y: f32) -> Option<Picked> { self.core().element_at(x, y) }

    #[inline(always)]
    pub fn element_at_with(&self, x: f32, y: f32, pick: Pick) -> Option<Picked> { self.core().element_at_with(x, y, pick) }

    #[inline(always)]
    pub fn element_at_in(&self, within: &str, x: f32, y: f32) -> Option<Picked> { self.core().element_at_in(within, x, y) }

    #[inline(always)]
    pub fn element_at_in_with(&self, within: &str, x: f32, y: f32, pick: Pick) -> Option<Picked> { self.core().element_at_in_with(within, x, y, pick) }

    /// Every element drawn at window point (`x`, `y`) in points as of the last frame, topmost
    /// first, with the geometry, clipping and visibility rules of [`Runtime::element_at`].
    /// Running handlers can use [`Tx::elements_at`](crate::Tx::elements_at) or
    /// [`Tx::elements_at_any`](crate::Tx::elements_at_any).
    ///
    /// ```
    /// use rune::{Env, Runtime, col, el};
    ///
    /// let mut rt = Runtime::new(
    ///     (),
    ///     |_: &(), _| col().key("board").size(200.0, 100.0)
    ///         .child(el().key("slot").size(100.0, 50.0))
    ///         .child(el().key("card").pin(Some(0.0), Some(0.0), None, None).size(100.0, 50.0)),
    ///     (200.0, 100.0),
    ///     Env::new(true, 1.0),
    /// );
    /// rt.frame(0.0);
    /// let keys: Vec<_> = rt.elements_at(25.0, 25.0)
    ///     .into_iter()
    ///     .filter_map(|p| p.key().map(str::to_owned))
    ///     .collect();
    /// assert_eq!(keys, ["card", "slot", "board"]);
    /// ```
    #[inline(always)]
    pub fn elements_at(&self, x: f32, y: f32) -> Vec<Picked> { self.core().elements_at(x, y) }

    /// [`Runtime::elements_at`] with options, as [`Runtime::element_at_with`].
    #[inline(always)]
    pub fn elements_at_with(&self, x: f32, y: f32, pick: Pick) -> Vec<Picked> { self.core().elements_at_with(x, y, pick) }

    /// [`Runtime::elements_at`] restricted to `within` and its descendants, topmost first.
    /// `within` accepts a key or key path; a missing scope returns an empty `Vec`.
    #[inline(always)]
    pub fn elements_at_in(&self, within: &str, x: f32, y: f32) -> Vec<Picked> { self.core().elements_at_in(within, x, y) }

    /// [`Runtime::elements_at_in`] with options, as [`Runtime::element_at_with`].
    #[inline(always)]
    pub fn elements_at_in_with(&self, within: &str, x: f32, y: f32, pick: Pick) -> Vec<Picked> { self.core().elements_at_in_with(within, x, y, pick) }

    /// Hit-test window point (`x`, `y`) in points to a UTF-8 byte offset in the mounted,
    /// non-exiting, non-secure text or text field named `key` (key or key path), as of the last
    /// presented frame. Returns `None` when `key` is missing, exiting, not a text or text field,
    /// or secure. Running handlers can call [`Tx::text_offset_at`](crate::Tx::text_offset_at).
    ///
    /// ```
    /// use rune::{Env, Runtime, TextStyle, col, text};
    ///
    /// let mut rt = Runtime::new(
    ///     (),
    ///     |_: &(), _| col().size(200.0, 60.0).child(text("hello world").key("t").font(TextStyle::new(14.0, 400.0))),
    ///     (200.0, 60.0),
    ///     Env::new(true, 1.0),
    /// );
    /// rt.frame(0.0);
    /// let (x, y) = rt.find("t").unwrap();
    /// let offset = rt.text_offset_at("t", x, y).unwrap();
    /// assert!(offset <= "hello world".len() && "hello world".is_char_boundary(offset));
    /// ```
    #[inline(always)]
    pub fn text_offset_at(&self, key: &str, x: f32, y: f32) -> Option<usize> { self.core().text_offset_at(key, x, y) }

    /// Hit-test window point (`x`, `y`) in points against live, drawn, non-secure text elements
    /// and text fields inside the subtree rooted at `within` (key or key path), as of the last
    /// presented frame. When `nearest` is `true` and no text directly contains (`x`, `y`), falls
    /// back to the nearest visible text band in reading order. Running handlers can call
    /// [`Tx::text_at_in`](crate::Tx::text_at_in).
    #[inline(always)]
    pub fn text_at_in(&self, within: &str, x: f32, y: f32, nearest: bool) -> Option<TextHit> {
        self.core().text_at_in(within, x, y, nearest)
    }

    /// Hit-test window horizontal coordinate `x` (in points) on the first (`top == true`) or
    /// last (`top == false`) visual line of the mounted, non-exiting, non-secure text or text
    /// field named `key`, preserving `El::scale`, `El::rotate`, scrolling, and single-line
    /// horizontal scroll. Running handlers can call
    /// [`Tx::text_offset_on_edge_line`](crate::Tx::text_offset_on_edge_line).
    #[inline(always)]
    pub fn text_offset_on_edge_line(&self, key: &str, top: bool, x: f32) -> Option<usize> {
        self.core().text_offset_on_edge_line(key, top, x)
    }

    /// The trailing visual caret rect `[x, y, w, h]` in window points of the last grapheme that
    /// has started to appear inside the mounted, non-exiting, non-secure text element or
    /// container subtree named `key` (key or key path).
    ///
    /// Advances frame-by-frame while streaming reveal plays (even when no new text chunk arrives)
    /// and settles at the end of the text once reveal completes or under reduced motion. Running
    /// handlers can use [`Tx::read_reveal_caret`](crate::Tx::read_reveal_caret), and views can
    /// bind a zero-commit live rect with [`El::reveal_caret_into`](crate::El::reveal_caret_into).
    #[inline(always)]
    pub fn reveal_caret(&self, key: &str) -> Option<[f32; 4]> { self.core().reveal_caret(key) }

    /// The visual line holding byte `byte` of the text field named `key`, focused or not, from
    /// the last layout: its box in window points and the first bytes of it and the lines
    /// beside it. `None` when `key` is missing, exiting, not a text field, or secure. Running
    /// handlers can use [`Tx::text_line`] without holding a `Runtime`; [`Self::text_offset_at`]
    /// goes the other way, from a point to a byte.
    ///
    /// ```
    /// use rune::{Env, Runtime, TextEdit, TextStyle, col, text_input};
    ///
    /// let edit = TextEdit::new("one\ntwo\nthree");
    /// let mut rt = Runtime::new(
    ///     edit,
    ///     |e: &TextEdit, _| col().size(200.0, 120.0).child(text_input(e, TextStyle::new(14.0, 400.0)).key("f").w_full()),
    ///     (200.0, 120.0),
    ///     Env::new(true, 1.0),
    /// );
    /// rt.frame(0.0);
    /// let two = rt.text_line("f", 5).unwrap();
    /// assert_eq!((two.start, two.prev, two.next), (4, Some(0), Some(8)));
    /// let one = rt.text_line("f", 0).unwrap();
    /// assert!(two.rect[1] > one.rect[1]);
    /// ```
    #[inline(always)]
    pub fn text_line(&self, key: &str, byte: usize) -> Option<crate::TextLine> { self.core().text_line(key, byte) }

    /// Wrap-aware caret box and visual-row byte bounds for model byte `byte` with `affinity` in
    /// the text field named `key` (focused or not), in unclipped window points after scrolling,
    /// from the last layout. Accounts for concealed ranges, replacement pills, and IME preedit.
    /// Returns `None` when `key` is missing, exiting, unmounted, not a text field, secure, uses
    /// `El::text_geometry`, or has not been laid out yet. Inside handlers, call
    /// [`Tx::text_caret_geometry`](crate::Tx::text_caret_geometry).
    #[inline(always)]
    pub fn text_caret_geometry(
        &self,
        key: &str,
        byte: usize,
        affinity: crate::text::Affinity,
    ) -> Option<crate::TextCaretGeometry> {
        self.core().text_caret_geometry(key, byte, affinity)
    }

    /// Unclipped window-point boxes `[x, y, w, h]` (one per visual row, in reading order, after
    /// scrolling) covering model byte `range` of the text field named `key` (focused or not),
    /// from the last layout. Accounts for concealed ranges, replacement pills, and IME preedit.
    /// Returns an empty `Vec` for empty or reversed ranges, concealed-only ranges, missing or
    /// secure fields, or fields using `El::text_geometry`. Inside handlers, call
    /// [`Tx::text_range_rects`](crate::Tx::text_range_rects).
    #[inline(always)]
    pub fn text_range_rects(&self, key: &str, range: std::ops::Range<usize>) -> Vec<[f32; 4]> {
        self.core().text_range_rects(key, range)
    }

    /// 0-based visual line `(line, total)` holding the caret of the text field named `key`
    /// (focused or not), accounting for soft wrapping, explicit newlines, IME preedit, and
    /// [`Affinity`](crate::text::Affinity). Returns `None` when `key` is empty, missing,
    /// exiting, unmounted, not a text field, secure, or not yet laid out. Inside key handlers,
    /// call [`Tx::input_visual_line`](crate::Tx::input_visual_line) synchronously.
    #[inline(always)]
    pub fn input_visual_line(&self, key: &str) -> Option<(usize, usize)> { self.core().input_visual_line(key) }

    /// Whether the caret of the text field named `key` (focused or not) sits on its first (`top`)
    /// or last (`!top`) visual line. Returns `None` whenever [`Self::input_visual_line`] returns
    /// `None`. Inside key handlers, call
    /// [`Tx::input_at_visual_edge`](crate::Tx::input_at_visual_edge) synchronously.
    #[inline(always)]
    pub fn input_at_visual_edge(&self, key: &str, top: bool) -> Option<bool> { self.core().input_at_visual_edge(key, top) }

    /// Caret line `[x, y, w, h]` in window points of the text field named `key` (focused or not,
    /// including non-empty selections at the active focus byte), matching
    /// [`Cx::caret`](crate::Cx::caret). Inside key handlers, call
    /// [`Tx::input_caret`](crate::Tx::input_caret) synchronously.
    #[inline(always)]
    pub fn input_caret(&self, key: &str) -> Option<[f32; 4]> { self.core().input_caret(key) }

    #[inline(always)]
    pub fn contains(&self, key: &str, x: f32, y: f32) -> bool { self.core().contains(key, x, y) }

    #[inline(always)]
    pub fn contains_with(&self, key: &str, x: f32, y: f32, pick: Pick) -> bool { self.core().contains_with(key, x, y, pick) }

    #[inline(always)]
    pub fn presented_pose(&self, key: &str) -> Option<Pose> { self.core().presented_pose(key) }

    /// Extended display, border-gradient, and scroll/accessibility details for the presented
    /// element keyed `key` (or key path / suffix, matching [`Self::presented_pose`]).
    #[inline(always)]
    pub fn element_details(&self, key: &str) -> Option<ElementDetails> { self.core().element_details(key) }

    /// The authored key of the non-exiting presented focused element, or the focused inline link's
    /// id, matching `rt.elements().into_iter().find(|e| e.focused && !e.exiting).and_then(|e| e.key)`
    /// without building the inspection list.
    ///
    /// Returns `None` when nothing has focus, the focused control has no key, the focused element
    /// is exiting or not presented (such as an unmounted virtual field), or a focused inline link
    /// has no presented line box.
    ///
    /// ```
    /// use rune::{Cx, El, Env, Runtime, col, el};
    ///
    /// fn view(_: &(), _: &mut Cx<()>) -> El {
    ///     col().size(120.0, 40.0).child(el().key("save").size(80.0, 32.0).focusable(true))
    /// }
    ///
    /// let mut rt = Runtime::new((), view, (120.0, 40.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// assert_eq!(rt.presented_focus_key(), None);
    /// let (x, y) = rt.find("save").unwrap();
    /// rt.pointer_down(x, y);
    /// rt.pointer_up(x, y);
    /// rt.frame(0.0);
    /// assert_eq!(rt.presented_focus_key(), Some("save"));
    /// ```
    #[inline(always)]
    pub fn presented_focus_key(&self) -> Option<&str> { self.core().presented_focus_key() }

    /// On-demand horizontal layout overflow inspection over the live committed element tree.
    ///
    /// Reports [`OverflowKind::Escape`] (outermost element extending more than `1.0` pt past its
    /// parent, skipping scroll/clip/overlay/portal/zero-width/mark exemptions),
    /// [`OverflowKind::UnwrappedText`] (unwrapped, untruncated, unclamped text wider than its
    /// content box), and [`OverflowKind::UnbreakableWord`] (wrapped text or multi-line input with
    /// a line wider than its box; single-line inputs are exempt). The same warning messages are
    /// appended to headless `--tree` `"warnings"`.
    #[inline(always)]
    pub fn overflow_warnings(&self) -> Vec<OverflowWarning> { self.core().overflow_warnings() }

    /// Opt-in check for editable text fields left at the 280 pt default width inside an explicit
    /// `role="group"` field container (such as `Field`) whose content width differs from 280 pt,
    /// or inside a vertical flex column at least 560 pt wide. Kept separate from
    /// [`Self::overflow_warnings`] and default `--tree` `"warnings"`.
    #[inline(always)]
    pub fn default_width_warnings(&self) -> Vec<String> { self.core().default_width_warnings() }

    #[inline(always)]
    #[doc(hidden)] pub fn backdrop_dark(&self) -> Option<bool> { self.core().backdrop_dark() }

    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[inline(always)]
    #[doc(hidden)] pub fn surface_dark(&self) -> bool { self.core().surface_dark() }

    /// Returns `(text_ptr_addr, text_capacity)` for the first live mounted input node matching
    /// `key_or_path`, reading `NodeCold` immutably without cloning CoW-shared `InputSpec` buffers.
    #[doc(hidden)]
    #[inline(always)]
    pub fn input_snapshot_buffer(&self, key_or_path: &str) -> Option<(usize, usize)> {
        self.core().input_snapshot_buffer(key_or_path)
    }
}
