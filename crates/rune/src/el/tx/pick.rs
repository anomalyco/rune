//! Presented-frame element picking, text hit-testing, line queries and virtual-list scroll anchor reads on [`Tx`].

use std::cell::Cell;
use std::rc::Rc;

use crate::el::{AnchorReadFn, PickFn, PickRead, PickStackFn, TextLineFn, TextOffsetFn};
use crate::states::StateAccess;
use crate::Tx;

impl Tx {
    /// Pick from the last presented frame, with the geometry and visibility rules of
    /// [`Runtime::element_at`](crate::Runtime::element_at). Runs `f` after this handler,
    /// before its view commit. Pass `PointerEvent::window_x` and `window_y`, not local points.
    /// No picking data is copied or maintained when this is unused. Call [`Tx::live_only`]
    /// inside `f` when nothing the view reads changed so the read does not trigger a view commit.
    /// Queries made by `f` itself wait until the next frame.
    pub fn element_at<S: 'static>(&mut self, x: f32, y: f32, f: impl FnOnce(&mut S, Option<crate::Picked>, &mut Tx) + 'static) {
        self.pick_read(None, x, y, crate::Pick::default(), f);
    }

    /// [`Tx::element_at`] with options ([`Pick`](crate::Pick)): transparent layers,
    /// [`crate::Pick::interactive`] hit targets, or [`crate::Pick::drop_targets`].
    pub fn element_at_with<S: 'static>(&mut self, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(&mut S, Option<crate::Picked>, &mut Tx) + 'static) {
        self.pick_read(None, x, y, pick, f);
    }

    /// [`Tx::element_at`] restricted to `within` and its descendants. The scope accepts a
    /// key or key path like [`Cx::layout`](crate::Cx::layout); other drawn subtrees do not
    /// occlude this query. A missing scope returns `None`.
    pub fn element_at_in<S: 'static>(&mut self, within: impl Into<String>, x: f32, y: f32, f: impl FnOnce(&mut S, Option<crate::Picked>, &mut Tx) + 'static) {
        self.pick_read(Some(within.into()), x, y, crate::Pick::default(), f);
    }

    /// [`Tx::element_at_in`] with options ([`Pick`](crate::Pick)).
    pub fn element_at_in_with<S: 'static>(&mut self, within: impl Into<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(&mut S, Option<crate::Picked>, &mut Tx) + 'static) {
        self.pick_read(Some(within.into()), x, y, pick, f);
    }

    /// [`Self::element_at`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can pick presented elements without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn element_at_erased(&mut self, x: f32, y: f32, f: impl FnOnce(StateAccess<'_>, Option<crate::Picked>, &mut Tx) + 'static) {
        self.pick_read_erased(None, x, y, crate::Pick::default(), f);
    }

    /// [`Self::element_at_with`] delivering the active state via [`StateAccess`].
    pub fn element_at_with_erased(&mut self, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(StateAccess<'_>, Option<crate::Picked>, &mut Tx) + 'static) {
        self.pick_read_erased(None, x, y, pick, f);
    }

    /// [`Self::element_at_in`] delivering the active state via [`StateAccess`].
    pub fn element_at_in_erased(&mut self, within: impl Into<String>, x: f32, y: f32, f: impl FnOnce(StateAccess<'_>, Option<crate::Picked>, &mut Tx) + 'static) {
        self.pick_read_erased(Some(within.into()), x, y, crate::Pick::default(), f);
    }

    /// [`Self::element_at_in_with`] delivering the active state via [`StateAccess`].
    pub fn element_at_in_with_erased(&mut self, within: impl Into<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(StateAccess<'_>, Option<crate::Picked>, &mut Tx) + 'static) {
        self.pick_read_erased(Some(within.into()), x, y, pick, f);
    }

    fn pick_read<S: 'static>(&mut self, within: Option<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(&mut S, Option<crate::Picked>, &mut Tx) + 'static) {
        let f: PickFn = Box::new(move |s, picked, tx| {
            if let Some(s) = s.cast::<S>() { f(s, picked, tx); }
        });
        self.cold_mut().pick_reads.push(PickRead::Element { within, x, y, pick, f: Rc::new(Cell::new(Some(f))) });
    }

    fn pick_read_erased(&mut self, within: Option<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(StateAccess<'_>, Option<crate::Picked>, &mut Tx) + 'static) {
        let f: PickFn = Box::new(move |s, picked, tx| f(StateAccess::new(s), picked, tx));
        self.cold_mut().pick_reads.push(PickRead::Element { within, x, y, pick, f: Rc::new(Cell::new(Some(f))) });
    }

    /// Pick every element at window point (`x`, `y`) from the last presented frame, topmost first,
    /// with the geometry and visibility rules of
    /// [`Runtime::elements_at`](crate::Runtime::elements_at). Runs `f` after this handler, before
    /// its view commit, like [`Tx::element_at`]. Pass `PointerEvent::window_x` and `window_y`,
    /// not local points. Queries made by `f` itself wait until the next frame.
    pub fn elements_at<S: 'static>(&mut self, x: f32, y: f32, f: impl FnOnce(&mut S, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read(None, x, y, crate::Pick::default(), f);
    }

    /// [`Tx::elements_at`] with options ([`Pick`](crate::Pick)): transparent layers,
    /// [`crate::Pick::interactive`] hit targets, or [`crate::Pick::drop_targets`].
    pub fn elements_at_with<S: 'static>(&mut self, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(&mut S, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read(None, x, y, pick, f);
    }

    /// [`Tx::elements_at`] restricted to `within` and its descendants, topmost first. The scope
    /// accepts a key or key path like [`Cx::layout`](crate::Cx::layout); other drawn subtrees do
    /// not appear in the result. A missing scope yields an empty `Vec`.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, Tx, col, el};
    /// # #[derive(Default)] struct S { keys: Vec<String> }
    /// # fn view(_: &S, _: &mut Cx<S>) -> El {
    /// col().key("board").size(200.0, 100.0)
    ///     .child(el().key("slot").size(100.0, 50.0))
    ///     .child(el().key("card").pin(Some(0.0), Some(0.0), None, None).size(100.0, 50.0)
    ///         .on_press(|_: &mut S, tx: &mut Tx| {
    ///             tx.elements_at_in("board", 25.0, 25.0, |s: &mut S, stack, _| {
    ///                 s.keys = stack.into_iter().filter_map(|p| p.key().map(str::to_owned)).collect();
    ///             });
    ///         }))
    /// # }
    /// # let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # rt.pointer_down(25.0, 25.0);
    /// # rt.pointer_up(25.0, 25.0);
    /// # rt.frame(0.0);
    /// # assert_eq!(rt.state.keys, ["card", "slot", "board"]);
    /// ```
    pub fn elements_at_in<S: 'static>(&mut self, within: impl Into<String>, x: f32, y: f32, f: impl FnOnce(&mut S, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read(Some(within.into()), x, y, crate::Pick::default(), f);
    }

    /// [`Tx::elements_at_in`] with options ([`Pick`](crate::Pick)).
    pub fn elements_at_in_with<S: 'static>(&mut self, within: impl Into<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(&mut S, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read(Some(within.into()), x, y, pick, f);
    }

    /// [`Tx::elements_at`] for a component or handler that does not name the app's state type
    /// (matching [`El::on_drag_any`](crate::El::on_drag_any)).
    pub fn elements_at_any(&mut self, x: f32, y: f32, f: impl FnOnce(Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read_any(None, x, y, crate::Pick::default(), f);
    }

    /// [`Tx::elements_at_with`] without naming the app's state type.
    pub fn elements_at_with_any(&mut self, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read_any(None, x, y, pick, f);
    }

    /// [`Tx::elements_at_in`] without naming the app's state type.
    pub fn elements_at_in_any(&mut self, within: impl Into<String>, x: f32, y: f32, f: impl FnOnce(Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read_any(Some(within.into()), x, y, crate::Pick::default(), f);
    }

    /// [`Tx::elements_at_in_with`] without naming the app's state type.
    pub fn elements_at_in_with_any(&mut self, within: impl Into<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read_any(Some(within.into()), x, y, pick, f);
    }

    fn pick_stack_read<S: 'static>(&mut self, within: Option<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(&mut S, Vec<crate::Picked>, &mut Tx) + 'static) {
        let f: PickStackFn = Box::new(move |s, picked, tx| {
            if let Some(s) = s.cast::<S>() { f(s, picked, tx); }
        });
        self.cold_mut().pick_reads.push(PickRead::Stack { within, x, y, pick, f: Rc::new(Cell::new(Some(f))) });
    }

    /// [`Self::elements_at`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can inspect the full presented element stack without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn elements_at_erased(&mut self, x: f32, y: f32, f: impl FnOnce(StateAccess<'_>, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read_erased(None, x, y, crate::Pick::default(), f);
    }

    /// [`Self::elements_at_with`] delivering the active state via [`StateAccess`].
    pub fn elements_at_with_erased(&mut self, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(StateAccess<'_>, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read_erased(None, x, y, pick, f);
    }

    /// [`Self::elements_at_in`] delivering the active state via [`StateAccess`].
    pub fn elements_at_in_erased(&mut self, within: impl Into<String>, x: f32, y: f32, f: impl FnOnce(StateAccess<'_>, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read_erased(Some(within.into()), x, y, crate::Pick::default(), f);
    }

    /// [`Self::elements_at_in_with`] delivering the active state via [`StateAccess`].
    pub fn elements_at_in_with_erased(&mut self, within: impl Into<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(StateAccess<'_>, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read_erased(Some(within.into()), x, y, pick, f);
    }

    fn pick_stack_read_erased(&mut self, within: Option<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(StateAccess<'_>, Vec<crate::Picked>, &mut Tx) + 'static) {
        let f: PickStackFn = Box::new(move |s, picked, tx| f(StateAccess::new(s), picked, tx));
        self.cold_mut().pick_reads.push(PickRead::Stack { within, x, y, pick, f: Rc::new(Cell::new(Some(f))) });
    }

    fn pick_stack_read_any(&mut self, within: Option<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(Vec<crate::Picked>, &mut Tx) + 'static) {
        let f: PickStackFn = Box::new(move |_, picked, tx| f(picked, tx));
        self.cold_mut().pick_reads.push(PickRead::Stack { within, x, y, pick, f: Rc::new(Cell::new(Some(f))) });
    }

    /// Hit-test window point (`x`, `y`) in points to a UTF-8 byte offset in the text or text
    /// field named `key` (a key or key path, as [`Runtime::text_offset_at`] resolves it) from
    /// the last presented frame. Runs `f` after this handler, before its view commit.
    ///
    /// Pass window points (`PointerPress::x`/`y` from `on_secondary_press`, or
    /// [`PointerEvent::window_x`](crate::PointerEvent::window_x)/`window_y` from local handlers),
    /// not local points. `f` receives `None` when `key` is missing, exiting, not a text or text
    /// field, or secure. Queries queued by `f` itself wait until the next frame.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, text_input};
    /// # #[derive(Default)] struct S { edit: TextEdit, clicked: Option<usize> }
    /// # fn view(s: &S, _: &mut Cx<S>) -> El {
    /// col().size(240.0, 80.0).child(
    ///     text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("field").w_full()
    ///         .on_edit(|s: &mut S| &mut s.edit)
    ///         .on_secondary_press(|_: &mut S, p, tx| {
    ///             tx.text_offset_at("field", p.x, p.y, |s: &mut S, at, _| {
    ///                 s.clicked = at;
    ///             });
    ///         }),
    /// )
    /// # }
    /// # let mut rt = Runtime::new(S { edit: TextEdit::new("hello world"), clicked: None }, view, (240.0, 80.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # let (x, y) = rt.find("field").unwrap();
    /// # rt.secondary_down(x, y);
    /// # rt.secondary_up(x, y);
    /// # rt.frame(0.0);
    /// # assert!(rt.state.clicked.is_some());
    /// ```
    ///
    /// [`Runtime::text_offset_at`]: crate::Runtime::text_offset_at
    pub fn text_offset_at<S: 'static>(
        &mut self,
        key: impl Into<String>,
        x: f32,
        y: f32,
        f: impl FnOnce(&mut S, Option<usize>, &mut Tx) + 'static,
    ) {
        let f: TextOffsetFn = Box::new(move |s, offset, tx| {
            if let Some(s) = s.cast::<S>() { f(s, offset, tx); }
        });
        self.cold_mut().pick_reads.push(PickRead::TextOffset {
            key: key.into(),
            x,
            y,
            f: Rc::new(Cell::new(Some(f))),
        });
    }

    /// [`Self::text_offset_at`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can hit-test text byte offsets without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn text_offset_at_erased(
        &mut self,
        key: impl Into<String>,
        x: f32,
        y: f32,
        f: impl FnOnce(StateAccess<'_>, Option<usize>, &mut Tx) + 'static,
    ) {
        let f: TextOffsetFn = Box::new(move |s, offset, tx| f(StateAccess::new(s), offset, tx));
        self.cold_mut().pick_reads.push(PickRead::TextOffset {
            key: key.into(),
            x,
            y,
            f: Rc::new(Cell::new(Some(f))),
        });
    }

    /// The visual line holding byte `byte` of the text field named `key` (focused or not), as
    /// [`Runtime::text_line`] reads it from the last layout: its box in window points and the
    /// first bytes of it and the lines beside it. Runs `f` after this handler, before its view
    /// commit. `f` receives `None` when `key` is missing, exiting, not a text field, or secure.
    /// Queries queued by `f` itself wait until the next frame.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, TextEdit, TextLine, TextStyle, col, text_input};
    /// # #[derive(Default)] struct S { edit: TextEdit, line: Option<TextLine> }
    /// # fn view(s: &S, _: &mut Cx<S>) -> El {
    /// col().size(240.0, 80.0).child(
    ///     text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("field").w_full()
    ///         .on_edit(|s: &mut S| &mut s.edit)
    ///         .on_secondary_press(|s: &mut S, _, tx| {
    ///             tx.text_line("field", s.edit.focus, |s: &mut S, line, _| s.line = line);
    ///         }),
    /// )
    /// # }
    /// # let mut rt = Runtime::new(S { edit: TextEdit::new("one\ntwo"), line: None }, view, (240.0, 80.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # let (x, y) = rt.find("field").unwrap();
    /// # rt.secondary_down(x, y);
    /// # rt.secondary_up(x, y);
    /// # rt.frame(0.0);
    /// # assert!(rt.state.line.is_some());
    /// ```
    ///
    /// [`Runtime::text_line`]: crate::Runtime::text_line
    pub fn text_line<S: 'static>(
        &mut self,
        key: impl Into<String>,
        byte: usize,
        f: impl FnOnce(&mut S, Option<crate::TextLine>, &mut Tx) + 'static,
    ) {
        let f: TextLineFn = Box::new(move |s, line, tx| {
            if let Some(s) = s.cast::<S>() { f(s, line, tx); }
        });
        self.cold_mut().pick_reads.push(PickRead::TextLine {
            key: key.into(),
            byte,
            f: Rc::new(Cell::new(Some(f))),
        });
    }

    /// [`Self::text_line`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can inspect visual line geometry without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn text_line_erased(
        &mut self,
        key: impl Into<String>,
        byte: usize,
        f: impl FnOnce(StateAccess<'_>, Option<crate::TextLine>, &mut Tx) + 'static,
    ) {
        let f: TextLineFn = Box::new(move |s, line, tx| f(StateAccess::new(s), line, tx));
        self.cold_mut().pick_reads.push(PickRead::TextLine {
            key: key.into(),
            byte,
            f: Rc::new(Cell::new(Some(f))),
        });
    }

    /// Read the current scroll anchor `(raw_row_key, offset)` of the live virtual list named
    /// `list_key` (a bare key or scoped key path such as `"pane/rows"`), covering
    /// [`El::virtual_rows`](crate::El::virtual_rows),
    /// [`El::virtual_cols`](crate::El::virtual_cols),
    /// [`El::virtual_grid`](crate::El::virtual_grid), and
    /// [`El::virtualize`](crate::El::virtualize).
    ///
    /// The returned key is the raw row key produced by the list (without ancestor path segments).
    /// The returned `offset` is the row's start edge relative to its scroll viewport's start edge
    /// (`list.top + row_start - scroll_offset`), negative when partially scrolled off the start
    /// edge. For vertical lists and grids this matches
    /// [`Tx::scroll_key_to`](crate::Tx::scroll_key_to) directly for exact round-tripping; for
    /// horizontal lists it is measured from the viewport's left edge. Rows opted out with
    /// [`El::no_scroll_anchor`](crate::El::no_scroll_anchor) are skipped.
    ///
    /// Runs `f` after this handler, before its view commit, with zero per-frame scroll cost, so it
    /// captures an outgoing list's position before a tab or view switch unmounts it and runs
    /// synchronously inside [`App::on_close`](crate::App::on_close) and
    /// [`App::on_quit`](crate::App::on_quit). `f` receives `None` when `list_key` is missing,
    /// exiting, not a virtual list, opted out of anchoring via `El::no_scroll_anchor`, empty, or
    /// has no anchor-eligible visible row inside its viewport. Queries queued by `f` itself wait
    /// until the next frame.
    ///
    /// ```
    /// use rune::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el};
    ///
    /// #[derive(Default)]
    /// struct State { anchor: Option<(String, f32)> }
    ///
    /// fn view(_: &State, _: &mut Cx<State>) -> El {
    ///     col().key("scroll").size(120.0, 100.0).scroll(ScrollSpec { stick_bottom: false }).child(
    ///         col().key("rows").w_full().growth(GrowthSpec::default()).virtual_rows(
    ///             20,
    ///             40.0,
    ///             |_: &State, i| format!("row-{i}").into(),
    ///             |_: &State, _| el().w_full().h(40.0),
    ///         ),
    ///     )
    /// }
    ///
    /// let mut rt = Runtime::new(State::default(), view, (120.0, 100.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 55.0));
    /// rt.frame(0.0);
    /// rt.update(|_, tx| {
    ///     tx.read_anchor("rows", |s: &mut State, anchor, _| s.anchor = anchor);
    /// });
    /// assert_eq!(rt.state.anchor, Some(("row-1".into(), -15.0)));
    /// ```
    pub fn read_anchor<S: 'static>(
        &mut self,
        list_key: impl Into<String>,
        f: impl FnOnce(&mut S, Option<(String, f32)>, &mut Tx) + 'static,
    ) {
        let f: AnchorReadFn = Box::new(move |s, anchor, tx| {
            if let Some(s) = s.cast::<S>() { f(s, anchor, tx); }
        });
        self.cold_mut().pick_reads.push(PickRead::Anchor {
            key: list_key.into(),
            f: Rc::new(Cell::new(Some(f))),
        });
    }

    /// [`Self::read_anchor`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can read a virtual list's scroll anchor without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn read_anchor_erased(
        &mut self,
        list_key: impl Into<String>,
        f: impl FnOnce(StateAccess<'_>, Option<(String, f32)>, &mut Tx) + 'static,
    ) {
        let f: AnchorReadFn = Box::new(move |s, anchor, tx| f(StateAccess::new(s), anchor, tx));
        self.cold_mut().pick_reads.push(PickRead::Anchor {
            key: list_key.into(),
            f: Rc::new(Cell::new(Some(f))),
        });
    }
}

#[cfg(test)]
#[path = "pick_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "pick_live_only_tests.rs"]
mod live_only_tests;
