//! Presented-frame element picking, text hit-testing and line queries on [`Tx`].

use std::cell::Cell;
use std::rc::Rc;

use crate::el::{PickFn, PickRead, TextLineFn, TextOffsetFn};
use crate::Tx;

impl Tx {
    /// Pick from the last presented frame, with the geometry and visibility rules of
    /// [`Runtime::element_at`](crate::Runtime::element_at). Runs `f` after this handler,
    /// before its view commit. Pass `PointerEvent::window_x` and `window_y`, not local points.
    /// No picking data is copied or maintained when this is unused. Queries made by `f`
    /// itself wait until the next frame.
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

    fn pick_read<S: 'static>(&mut self, within: Option<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(&mut S, Option<crate::Picked>, &mut Tx) + 'static) {
        let f: PickFn = Box::new(move |s, picked, tx| {
            if let Some(s) = s.cast::<S>() { f(s, picked, tx); }
        });
        self.cold_mut().pick_reads.push(PickRead::Element { within, x, y, pick, f: Rc::new(std::cell::Cell::new(Some(f))) });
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
}
