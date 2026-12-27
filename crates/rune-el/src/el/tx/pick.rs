//! Presented-frame element picking, text hit-testing, line queries, virtual-list scroll anchor reads, and scroll-offset snapshots on [`Tx`].

use std::cell::Cell;
use std::rc::Rc;

use crate::states::StateAccess;
use crate::Tx;

#[doc(hidden)] pub type PickFn = Box<dyn FnOnce(crate::states::States<'_>, Option<crate::Picked>, &mut Tx)>;
pub type PickStackFn = Box<dyn FnOnce(crate::states::States<'_>, Vec<crate::Picked>, &mut Tx)>;
#[doc(hidden)] pub type TextOffsetFn = Box<dyn FnOnce(crate::states::States<'_>, Option<usize>, &mut Tx)>;
pub type TextHitFn = Box<dyn FnOnce(crate::states::States<'_>, Option<crate::TextHit>, &mut Tx)>;
#[doc(hidden)] pub type TextLineFn = Box<dyn FnOnce(crate::states::States<'_>, Option<crate::TextLine>, &mut Tx)>;
#[doc(hidden)] pub type TextCaretGeometryFn = Box<dyn FnOnce(crate::states::States<'_>, Option<crate::TextCaretGeometry>, &mut Tx)>;
#[doc(hidden)] pub type TextRangeRectsFn = Box<dyn FnOnce(crate::states::States<'_>, Vec<[f32; 4]>, &mut Tx)>;
pub type ElementsReadFn = Box<dyn FnOnce(crate::states::States<'_>, &[crate::ElementInfo], &mut Tx)>;
#[doc(hidden)] pub type LinksReadFn = Box<dyn FnOnce(crate::states::States<'_>, Vec<crate::ShownLink>, &mut Tx)>;
#[doc(hidden)] pub type FrameDamageReadFn = Box<dyn FnOnce(crate::states::States<'_>, &crate::FrameDamage, &mut Tx)>;
pub type LayoutReadFn = Box<dyn FnOnce(crate::states::States<'_>, Option<[f32; 4]>, &mut Tx)>;
#[doc(hidden)] pub type PresentedReadFn = Box<dyn FnOnce(crate::states::States<'_>, Option<([f32; 4], f32)>, &mut Tx)>;
pub type AnchorReadFn = Box<dyn FnOnce(crate::states::States<'_>, Option<(String, f32)>, &mut Tx)>;
#[doc(hidden)] pub type AnchorsReadFn = Box<dyn FnOnce(crate::states::States<'_>, Vec<crate::ScrollAnchor>, &mut Tx)>;
pub type ScrollOffsetReadFn = Box<dyn FnOnce(crate::states::States<'_>, Option<crate::ScrollPos>, &mut Tx)>;

#[derive(Clone)]
#[doc(hidden)] pub enum PickRead {
    Element {
        within: Option<String>,
        x: f32,
        y: f32,
        pick: crate::Pick,
        f: Rc<std::cell::Cell<Option<PickFn>>>,
    },
    Stack {
        within: Option<String>,
        x: f32,
        y: f32,
        pick: crate::Pick,
        f: Rc<std::cell::Cell<Option<PickStackFn>>>,
    },
    TextOffset {
        key: String,
        x: f32,
        y: f32,
        f: Rc<std::cell::Cell<Option<TextOffsetFn>>>,
    },
    TextAtIn {
        within: String,
        x: f32,
        y: f32,
        nearest: bool,
        f: Rc<std::cell::Cell<Option<TextHitFn>>>,
    },
    TextOffsetOnEdgeLine {
        key: String,
        top: bool,
        x: f32,
        f: Rc<std::cell::Cell<Option<TextOffsetFn>>>,
    },
    TextLine {
        key: String,
        byte: usize,
        f: Rc<std::cell::Cell<Option<TextLineFn>>>,
    },
    TextCaretGeometry { key: String, byte: usize, affinity: crate::text::Affinity, f: Rc<std::cell::Cell<Option<TextCaretGeometryFn>>> },
    TextRangeRects { key: String, range: std::ops::Range<usize>, f: Rc<std::cell::Cell<Option<TextRangeRectsFn>>> },
    Elements {
        f: Rc<std::cell::Cell<Option<ElementsReadFn>>>,
    },
    Links {
        prefix: String,
        f: Rc<std::cell::Cell<Option<LinksReadFn>>>,
    },
    FrameDamage {
        f: Rc<std::cell::Cell<Option<FrameDamageReadFn>>>,
    },
    Layout {
        key: String,
        f: Rc<std::cell::Cell<Option<LayoutReadFn>>>,
    },
    Presented {
        key: String,
        f: Rc<std::cell::Cell<Option<PresentedReadFn>>>,
    },
    RevealCaret { key: String, f: Rc<std::cell::Cell<Option<LayoutReadFn>>> },
    Anchor { key: String, f: Rc<std::cell::Cell<Option<AnchorReadFn>>> },
    Anchors { key: String, limit: usize, f: Rc<std::cell::Cell<Option<AnchorsReadFn>>> },
    ScrollOffset { key: String, f: Rc<std::cell::Cell<Option<ScrollOffsetReadFn>>> },
    StaticHtml { opts: crate::StaticHtmlOptions, f: Rc<std::cell::Cell<Option<crate::runtime::web_export::StaticHtmlReadFn>>> },
}

impl std::fmt::Debug for PickRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Element { .. } => f.write_str("PickRead::Element"),
            Self::Stack { .. } => f.write_str("PickRead::Stack"),
            Self::TextOffset { .. } => f.write_str("PickRead::TextOffset"),
            Self::TextAtIn { .. } => f.write_str("PickRead::TextAtIn"),
            Self::TextOffsetOnEdgeLine { .. } => f.write_str("PickRead::TextOffsetOnEdgeLine"),
            Self::TextLine { .. } => f.write_str("PickRead::TextLine"),
            Self::TextCaretGeometry { .. } => f.write_str("PickRead::TextCaretGeometry"),
            Self::TextRangeRects { .. } => f.write_str("PickRead::TextRangeRects"),
            Self::Elements { .. } => f.write_str("PickRead::Elements"),
            Self::Links { .. } => f.write_str("PickRead::Links"),
            Self::FrameDamage { .. } => f.write_str("PickRead::FrameDamage"),
            Self::Layout { .. } => f.write_str("PickRead::Layout"),
            Self::Presented { .. } => f.write_str("PickRead::Presented"),
            Self::RevealCaret { .. } => f.write_str("PickRead::RevealCaret"),
            Self::Anchor { .. } => f.write_str("PickRead::Anchor"),
            Self::Anchors { .. } => f.write_str("PickRead::Anchors"),
            Self::ScrollOffset { .. } => f.write_str("PickRead::ScrollOffset"),
            Self::StaticHtml { .. } => f.write_str("PickRead::StaticHtml"),
        }
    }
}

impl Tx {
    /// Pick from the last presented frame, with the geometry and visibility rules of
    /// [`Runtime::element_at`](crate::Runtime::element_at). Runs `f` after this handler,
    /// before its view commit. Pass `PointerEvent::window_x` and `window_y`, not local points.
    /// No picking data is copied or maintained when this is unused. Call [`Tx::live_only`]
    /// inside `f` when nothing the view reads changed so the read does not trigger a view commit.
    /// Queries made by `f` itself wait until the next frame.
    #[inline] pub fn element_at<S: 'static>(&mut self, x: f32, y: f32, f: impl FnOnce(&mut S, Option<crate::Picked>, &mut Tx) + 'static) {
        self.pick_read(None, x, y, crate::Pick::default(), f);
    }

    /// [`Tx::element_at`] with options ([`Pick`](crate::Pick)): transparent layers,
    /// [`crate::Pick::interactive`] hit targets, or [`crate::Pick::drop_targets`].
    #[inline] pub fn element_at_with<S: 'static>(&mut self, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(&mut S, Option<crate::Picked>, &mut Tx) + 'static) {
        self.pick_read(None, x, y, pick, f);
    }

    /// [`Tx::element_at`] restricted to `within` and its descendants. The scope accepts a
    /// key or key path like [`Cx::layout`](crate::Cx::layout); other drawn subtrees do not
    /// occlude this query. A missing scope returns `None`.
    #[inline] pub fn element_at_in<S: 'static>(&mut self, within: impl Into<String>, x: f32, y: f32, f: impl FnOnce(&mut S, Option<crate::Picked>, &mut Tx) + 'static) {
        self.pick_read(Some(within.into()), x, y, crate::Pick::default(), f);
    }

    /// [`Tx::element_at_in`] with options ([`Pick`](crate::Pick)).
    #[inline] pub fn element_at_in_with<S: 'static>(&mut self, within: impl Into<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(&mut S, Option<crate::Picked>, &mut Tx) + 'static) {
        self.pick_read(Some(within.into()), x, y, pick, f);
    }

    /// [`Self::element_at`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can pick presented elements without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    #[inline] pub fn element_at_erased(&mut self, x: f32, y: f32, f: impl FnOnce(StateAccess<'_>, Option<crate::Picked>, &mut Tx) + 'static) {
        self.pick_read_erased(None, x, y, crate::Pick::default(), f);
    }

    /// [`Self::element_at_with`] delivering the active state via [`StateAccess`].
    #[inline] pub fn element_at_with_erased(&mut self, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(StateAccess<'_>, Option<crate::Picked>, &mut Tx) + 'static) {
        self.pick_read_erased(None, x, y, pick, f);
    }

    /// [`Self::element_at_in`] delivering the active state via [`StateAccess`].
    #[inline] pub fn element_at_in_erased(&mut self, within: impl Into<String>, x: f32, y: f32, f: impl FnOnce(StateAccess<'_>, Option<crate::Picked>, &mut Tx) + 'static) {
        self.pick_read_erased(Some(within.into()), x, y, crate::Pick::default(), f);
    }

    /// [`Self::element_at_in_with`] delivering the active state via [`StateAccess`].
    #[inline] pub fn element_at_in_with_erased(&mut self, within: impl Into<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(StateAccess<'_>, Option<crate::Picked>, &mut Tx) + 'static) {
        self.pick_read_erased(Some(within.into()), x, y, pick, f);
    }

    #[inline(never)]
    fn push_pick_element(&mut self, within: Option<String>, x: f32, y: f32, pick: crate::Pick, f: PickFn) {
        self.cold_mut().pick_reads.push(PickRead::Element { within, x, y, pick, f: Rc::new(Cell::new(Some(f))) });
    }

    #[inline(never)]
    fn push_pick_stack(&mut self, within: Option<String>, x: f32, y: f32, pick: crate::Pick, f: PickStackFn) {
        self.cold_mut().pick_reads.push(PickRead::Stack { within, x, y, pick, f: Rc::new(Cell::new(Some(f))) });
    }

    #[inline(never)]
    fn push_text_offset(&mut self, key: String, x: f32, y: f32, f: TextOffsetFn) {
        self.cold_mut().pick_reads.push(PickRead::TextOffset { key, x, y, f: Rc::new(Cell::new(Some(f))) });
    }

    #[inline(never)]
    fn push_text_at_in(&mut self, within: String, x: f32, y: f32, nearest: bool, f: TextHitFn) {
        self.cold_mut().pick_reads.push(PickRead::TextAtIn { within, x, y, nearest, f: Rc::new(Cell::new(Some(f))) });
    }

    #[inline(never)]
    fn push_text_offset_on_edge_line(&mut self, key: String, top: bool, x: f32, f: TextOffsetFn) {
        self.cold_mut().pick_reads.push(PickRead::TextOffsetOnEdgeLine { key, top, x, f: Rc::new(Cell::new(Some(f))) });
    }

    #[inline(never)]
    fn push_text_line(&mut self, key: String, byte: usize, f: TextLineFn) {
        self.cold_mut().pick_reads.push(PickRead::TextLine { key, byte, f: Rc::new(Cell::new(Some(f))) });
    }

    #[inline(never)]
    fn push_read_anchor(&mut self, key: String, f: AnchorReadFn) {
        self.cold_mut().pick_reads.push(PickRead::Anchor { key, f: Rc::new(Cell::new(Some(f))) });
    }

    #[inline(never)]
    fn push_read_anchors(&mut self, key: String, limit: usize, f: AnchorsReadFn) {
        self.cold_mut().pick_reads.push(PickRead::Anchors { key, limit, f: Rc::new(Cell::new(Some(f))) });
    }

    #[inline(never)]
    fn push_read_scroll_offset(&mut self, key: String, f: ScrollOffsetReadFn) {
        self.cold_mut().pick_reads.push(PickRead::ScrollOffset { key, f: Rc::new(Cell::new(Some(f))) });
    }

    #[inline] fn pick_read<S: 'static>(&mut self, within: Option<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(&mut S, Option<crate::Picked>, &mut Tx) + 'static) {
        self.push_pick_element(within, x, y, pick, Box::new(move |s, picked, tx| {
            if let Some(s) = s.cast::<S>() { f(s, picked, tx); }
        }));
    }

    #[inline] fn pick_read_erased(&mut self, within: Option<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(StateAccess<'_>, Option<crate::Picked>, &mut Tx) + 'static) {
        self.push_pick_element(within, x, y, pick, Box::new(move |s, picked, tx| f(StateAccess::new(s), picked, tx)));
    }

    /// Pick every element at window point (`x`, `y`) from the last presented frame, topmost first,
    /// with the geometry and visibility rules of
    /// [`Runtime::elements_at`](crate::Runtime::elements_at). Runs `f` after this handler, before
    /// its view commit, like [`Tx::element_at`]. Pass `PointerEvent::window_x` and `window_y`,
    /// not local points. Queries made by `f` itself wait until the next frame.
    #[inline] pub fn elements_at<S: 'static>(&mut self, x: f32, y: f32, f: impl FnOnce(&mut S, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read(None, x, y, crate::Pick::default(), f);
    }

    /// [`Tx::elements_at`] with options ([`Pick`](crate::Pick)): transparent layers,
    /// [`crate::Pick::interactive`] hit targets, or [`crate::Pick::drop_targets`].
    #[inline] pub fn elements_at_with<S: 'static>(&mut self, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(&mut S, Vec<crate::Picked>, &mut Tx) + 'static) {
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
    #[inline] pub fn elements_at_in<S: 'static>(&mut self, within: impl Into<String>, x: f32, y: f32, f: impl FnOnce(&mut S, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read(Some(within.into()), x, y, crate::Pick::default(), f);
    }

    /// [`Tx::elements_at_in`] with options ([`Pick`](crate::Pick)).
    #[inline] pub fn elements_at_in_with<S: 'static>(&mut self, within: impl Into<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(&mut S, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read(Some(within.into()), x, y, pick, f);
    }

    /// [`Tx::elements_at`] for a component or handler that does not name the app's state type
    /// (matching [`El::on_drag_any`](crate::El::on_drag_any)).
    #[inline] pub fn elements_at_any(&mut self, x: f32, y: f32, f: impl FnOnce(Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read_any(None, x, y, crate::Pick::default(), f);
    }

    /// [`Tx::elements_at_with`] without naming the app's state type.
    #[inline] pub fn elements_at_with_any(&mut self, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read_any(None, x, y, pick, f);
    }

    /// [`Tx::elements_at_in`] without naming the app's state type.
    #[inline] pub fn elements_at_in_any(&mut self, within: impl Into<String>, x: f32, y: f32, f: impl FnOnce(Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read_any(Some(within.into()), x, y, crate::Pick::default(), f);
    }

    /// [`Tx::elements_at_in_with`] without naming the app's state type.
    #[inline] pub fn elements_at_in_with_any(&mut self, within: impl Into<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read_any(Some(within.into()), x, y, pick, f);
    }

    #[inline] fn pick_stack_read<S: 'static>(&mut self, within: Option<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(&mut S, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.push_pick_stack(within, x, y, pick, Box::new(move |s, picked, tx| {
            if let Some(s) = s.cast::<S>() { f(s, picked, tx); }
        }));
    }

    /// [`Self::elements_at`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can inspect the full presented element stack without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    #[inline] pub fn elements_at_erased(&mut self, x: f32, y: f32, f: impl FnOnce(StateAccess<'_>, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read_erased(None, x, y, crate::Pick::default(), f);
    }

    /// [`Self::elements_at_with`] delivering the active state via [`StateAccess`].
    #[inline] pub fn elements_at_with_erased(&mut self, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(StateAccess<'_>, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read_erased(None, x, y, pick, f);
    }

    /// [`Self::elements_at_in`] delivering the active state via [`StateAccess`].
    #[inline] pub fn elements_at_in_erased(&mut self, within: impl Into<String>, x: f32, y: f32, f: impl FnOnce(StateAccess<'_>, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read_erased(Some(within.into()), x, y, crate::Pick::default(), f);
    }

    /// [`Self::elements_at_in_with`] delivering the active state via [`StateAccess`].
    #[inline] pub fn elements_at_in_with_erased(&mut self, within: impl Into<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(StateAccess<'_>, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.pick_stack_read_erased(Some(within.into()), x, y, pick, f);
    }

    #[inline] fn pick_stack_read_erased(&mut self, within: Option<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(StateAccess<'_>, Vec<crate::Picked>, &mut Tx) + 'static) {
        self.push_pick_stack(within, x, y, pick, Box::new(move |s, picked, tx| f(StateAccess::new(s), picked, tx)));
    }

    #[inline] fn pick_stack_read_any(&mut self, within: Option<String>, x: f32, y: f32, pick: crate::Pick, f: impl FnOnce(Vec<crate::Picked>, &mut Tx) + 'static) {
        self.push_pick_stack(within, x, y, pick, Box::new(move |_, picked, tx| f(picked, tx)));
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
    #[inline] pub fn text_offset_at<S: 'static>(
        &mut self,
        key: impl Into<String>,
        x: f32,
        y: f32,
        f: impl FnOnce(&mut S, Option<usize>, &mut Tx) + 'static,
    ) {
        self.push_text_offset(key.into(), x, y, Box::new(move |s, offset, tx| {
            if let Some(s) = s.cast::<S>() { f(s, offset, tx); }
        }));
    }

    /// [`Self::text_offset_at`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can hit-test text byte offsets without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    #[inline] pub fn text_offset_at_erased(
        &mut self,
        key: impl Into<String>,
        x: f32,
        y: f32,
        f: impl FnOnce(StateAccess<'_>, Option<usize>, &mut Tx) + 'static,
    ) {
        self.push_text_offset(key.into(), x, y, Box::new(move |s, offset, tx| f(StateAccess::new(s), offset, tx)));
    }

    /// Hit-test window point (`x`, `y`) against text elements and text fields inside the
    /// subtree rooted at `within` (key or key path) from the last presented frame, matching
    /// [`Runtime::text_at_in`](crate::Runtime::text_at_in). Runs `f` after this handler, before
    /// its view commit, so cross-block drag selection resolves element and byte offset in the
    /// same frame.
    ///
    /// Pass window points (e.g. [`Drag::window_point`](crate::Drag::window_point) or
    /// [`PointerEvent::window_x`](crate::PointerEvent::window_x)/`window_y`). When `nearest`
    /// is `true`, points outside direct text boxes fall back to the nearest visible text band in
    /// reading order. Queries queued by `f` itself wait until the next frame.
    #[inline] pub fn text_at_in<S: 'static>(
        &mut self,
        within: impl Into<String>,
        x: f32,
        y: f32,
        nearest: bool,
        f: impl FnOnce(&mut S, Option<crate::TextHit>, &mut Tx) + 'static,
    ) {
        self.push_text_at_in(within.into(), x, y, nearest, Box::new(move |s, hit, tx| {
            if let Some(s) = s.cast::<S>() { f(s, hit, tx); }
        }));
    }

    /// [`Self::text_at_in`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can hit-test subtree text without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    #[inline] pub fn text_at_in_erased(
        &mut self,
        within: impl Into<String>,
        x: f32,
        y: f32,
        nearest: bool,
        f: impl FnOnce(StateAccess<'_>, Option<crate::TextHit>, &mut Tx) + 'static,
    ) {
        self.push_text_at_in(within.into(), x, y, nearest, Box::new(move |s, hit, tx| f(StateAccess::new(s), hit, tx)));
    }

    /// Hit-test window horizontal coordinate `x` (in points) on the first (`top == true`) or
    /// last (`top == false`) visual line of the text or text field named `key`, matching
    /// [`Runtime::text_offset_on_edge_line`](crate::Runtime::text_offset_on_edge_line). Runs `f`
    /// after this handler, before its view commit.
    ///
    /// Pair with [`Tx::input_caret`](crate::Tx::input_caret) inside `on_input_key` so `Up` /
    /// `Down` navigation across stacked multi-line text fields lands on the matching column in a
    /// single commit without an intermediate frame. Queries queued by `f` itself wait until the
    /// next frame.
    #[inline] pub fn text_offset_on_edge_line<S: 'static>(
        &mut self,
        key: impl Into<String>,
        top: bool,
        x: f32,
        f: impl FnOnce(&mut S, Option<usize>, &mut Tx) + 'static,
    ) {
        self.push_text_offset_on_edge_line(key.into(), top, x, Box::new(move |s, offset, tx| {
            if let Some(s) = s.cast::<S>() { f(s, offset, tx); }
        }));
    }

    /// [`Self::text_offset_on_edge_line`] delivering the active state via [`StateAccess`] so
    /// non-generic handlers can resolve edge-line text offsets without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    #[inline] pub fn text_offset_on_edge_line_erased(
        &mut self,
        key: impl Into<String>,
        top: bool,
        x: f32,
        f: impl FnOnce(StateAccess<'_>, Option<usize>, &mut Tx) + 'static,
    ) {
        self.push_text_offset_on_edge_line(key.into(), top, x, Box::new(move |s, offset, tx| f(StateAccess::new(s), offset, tx)));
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
    #[inline] pub fn text_line<S: 'static>(
        &mut self,
        key: impl Into<String>,
        byte: usize,
        f: impl FnOnce(&mut S, Option<crate::TextLine>, &mut Tx) + 'static,
    ) {
        self.push_text_line(key.into(), byte, Box::new(move |s, line, tx| {
            if let Some(s) = s.cast::<S>() { f(s, line, tx); }
        }));
    }

    /// [`Self::text_line`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can inspect visual line geometry without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    #[inline] pub fn text_line_erased(
        &mut self,
        key: impl Into<String>,
        byte: usize,
        f: impl FnOnce(StateAccess<'_>, Option<crate::TextLine>, &mut Tx) + 'static,
    ) {
        self.push_text_line(key.into(), byte, Box::new(move |s, line, tx| f(StateAccess::new(s), line, tx)));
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
    #[inline] pub fn read_anchor<S: 'static>(
        &mut self,
        list_key: impl Into<String>,
        f: impl FnOnce(&mut S, Option<(String, f32)>, &mut Tx) + 'static,
    ) {
        self.push_read_anchor(list_key.into(), Box::new(move |s, anchor, tx| {
            if let Some(s) = s.cast::<S>() { f(s, anchor, tx); }
        }));
    }

    /// [`Self::read_anchor`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can read a virtual list's scroll anchor without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    #[inline] pub fn read_anchor_erased(
        &mut self,
        list_key: impl Into<String>,
        f: impl FnOnce(StateAccess<'_>, Option<(String, f32)>, &mut Tx) + 'static,
    ) {
        self.push_read_anchor(list_key.into(), Box::new(move |s, anchor, tx| f(StateAccess::new(s), anchor, tx)));
    }

    /// Read up to `limit` anchor-eligible visible items of the live virtual list named `list_key`
    /// (a bare key or scoped key path such as `"pane/rows"`), ordered from the viewport's leading
    /// edge forward, as wide `f64` [`crate::ScrollAnchor`] values.
    ///
    /// Capturing several visible anchors (for example `limit = 8`) lets callers persist a fallback
    /// chain and restore the next surviving row with [`Tx::scroll_to_anchor`](crate::Tx::scroll_to_anchor)
    /// when the primary anchor row is deleted or filtered out before reload, preserving its exact
    /// viewport-relative position (`anchor.viewport_relative_start()`) without snapping back to the
    /// top.
    ///
    /// Returned anchors carry raw row keys (without ancestor path segments, matching
    /// [`Self::read_anchor`]). When multiple panes or lists in the same window share identical row
    /// keys, qualify the anchor key with the target list's scope (for example
    /// `ScrollAnchor::new(format!("{scope}/{}", anchor.key), anchor.local_offset)`) before calling
    /// [`Tx::scroll_to_anchor`](crate::Tx::scroll_to_anchor) so restoration targets the intended
    /// pane without moving sibling panes.
    ///
    /// Covers [`El::virtual_rows`](crate::El::virtual_rows),
    /// [`El::virtual_cols`](crate::El::virtual_cols),
    /// [`El::virtual_grid`](crate::El::virtual_grid), and
    /// [`El::virtualize`](crate::El::virtualize). Element `0` matches [`Self::read_anchor`]
    /// whenever a visible anchor exists (at full `f64` precision); zero-extent rows and rows opted
    /// out with [`El::no_scroll_anchor`](crate::El::no_scroll_anchor) are skipped, and in a 2D
    /// `virtual_grid` all anchor-eligible items in each visible row are emitted in order up to
    /// `limit`.
    ///
    /// Runs `f` after this handler, before its view commit, with zero per-frame scroll cost, so it
    /// captures an outgoing list's anchors before a tab or view switch unmounts it and runs
    /// synchronously inside [`App::on_close`](crate::App::on_close) and
    /// [`App::on_quit`](crate::App::on_quit). `f` receives an empty `Vec` when `limit == 0`, or
    /// when `list_key` is missing, exiting, not a virtual list, opted out of anchoring via
    /// `El::no_scroll_anchor`, empty, or has no anchor-eligible visible row inside its viewport.
    /// Call [`Tx::live_only`] inside `f` when nothing the view reads changed so the read does not
    /// trigger a view commit. Queries queued by `f` itself wait until the next frame.
    ///
    /// ```
    /// use rune::{Cx, El, Env, GrowthSpec, Runtime, ScrollAnchor, ScrollSpec, col, el};
    ///
    /// #[derive(Default)]
    /// struct State { anchors: Vec<ScrollAnchor> }
    ///
    /// fn view(_: &State, _: &mut Cx<State>) -> El {
    ///     col().key("scroll").size(120.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
    ///         col().key("rows").w_full().growth(GrowthSpec::default()).virtual_rows(
    ///             20,
    ///             80.0,
    ///             |_: &State, i| format!("row-{i}").into(),
    ///             |_: &State, _| el().w_full().h(80.0),
    ///         ),
    ///     )
    /// }
    ///
    /// let mut rt = Runtime::new(State::default(), view, (120.0, 200.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 20.0));
    /// rt.frame(0.0);
    /// rt.update(|_, tx| {
    ///     tx.read_anchors("rows", 3, |s: &mut State, anchors, _| s.anchors = anchors);
    /// });
    /// assert_eq!(
    ///     rt.state.anchors,
    ///     vec![
    ///         ScrollAnchor::from_viewport_offset("row-0", -20.0),
    ///         ScrollAnchor::from_viewport_offset("row-1", 60.0),
    ///         ScrollAnchor::from_viewport_offset("row-2", 140.0),
    ///     ],
    /// );
    /// ```
    #[inline] pub fn read_anchors<S: 'static>(
        &mut self,
        list_key: impl Into<String>,
        limit: usize,
        f: impl FnOnce(&mut S, Vec<crate::ScrollAnchor>, &mut Tx) + 'static,
    ) {
        self.push_read_anchors(list_key.into(), limit, Box::new(move |s, anchors, tx| {
            if let Some(s) = s.cast::<S>() { f(s, anchors, tx); }
        }));
    }

    /// [`Self::read_anchors`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can read a virtual list's visible scroll anchors without naming `S`.
    ///
    /// Returned [`crate::ScrollAnchor`] values carry raw row keys (see [`Self::read_anchors`] for
    /// qualifying keys with `"{scope}/{key}"` when restoring across multi-pane views that share
    /// row keys). Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was
    /// dropped.
    #[inline] pub fn read_anchors_erased(
        &mut self,
        list_key: impl Into<String>,
        limit: usize,
        f: impl FnOnce(StateAccess<'_>, Vec<crate::ScrollAnchor>, &mut Tx) + 'static,
    ) {
        self.push_read_anchors(list_key.into(), limit, Box::new(move |s, anchors, tx| f(StateAccess::new(s), anchors, tx)));
    }

    /// Read the current scroll position ([`crate::ScrollPos`]) of the live scroll viewport named
    /// `key` (a bare key, scoped key path, or a descendant inside one, symmetric with
    /// [`Tx::scroll_to_y`](crate::Tx::scroll_to_y)).
    ///
    /// Runs `f` after this handler, before its view commit, with zero per-frame scroll cost and
    /// without blocking `PoseOnly` retained-layer scrolling, so it captures an outgoing viewport's
    /// scroll position before a tab or view switch unmounts it and runs synchronously inside
    /// [`App::on_close`](crate::App::on_close) and [`App::on_quit`](crate::App::on_quit). The
    /// snapshot carries `source: ScrollSource::None` (`offset`, `max`, `viewport`, `drawn`, and
    /// `direction` match [`El::on_scroll_offset`](crate::El::on_scroll_offset)). `f` receives
    /// `None` when `key` is missing, unmounted, exiting, or has no enclosing scroll viewport.
    /// Call [`Tx::live_only`] inside `f` when nothing the view reads changed so the read does not
    /// trigger a view commit. Queries queued by `f` itself wait until the next frame.
    ///
    /// ```
    /// use rune::{Cx, El, Env, Runtime, ScrollPos, ScrollSpec, col, el};
    ///
    /// #[derive(Default)]
    /// struct State { pos: Option<ScrollPos> }
    ///
    /// fn view(_: &State, _: &mut Cx<State>) -> El {
    ///     col().key("scroll").size(120.0, 100.0).scroll(ScrollSpec { stick_bottom: false })
    ///         .child(el().w_full().h(400.0))
    /// }
    ///
    /// let mut rt = Runtime::new(State::default(), view, (120.0, 100.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 55.0));
    /// rt.frame(0.0);
    /// rt.update(|_, tx| {
    ///     tx.read_scroll_offset("scroll", |s: &mut State, pos, _| s.pos = pos);
    /// });
    /// assert_eq!(rt.state.pos.unwrap().offset, [0.0, 55.0]);
    /// ```
    #[inline] pub fn read_scroll_offset<S: 'static>(
        &mut self,
        key: impl Into<String>,
        f: impl FnOnce(&mut S, Option<crate::ScrollPos>, &mut Tx) + 'static,
    ) {
        self.push_read_scroll_offset(key.into(), Box::new(move |s, pos, tx| {
            if let Some(s) = s.cast::<S>() { f(s, pos, tx); }
        }));
    }

    /// [`Self::read_scroll_offset`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can read a scroll viewport's position without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    #[inline] pub fn read_scroll_offset_erased(
        &mut self,
        key: impl Into<String>,
        f: impl FnOnce(StateAccess<'_>, Option<crate::ScrollPos>, &mut Tx) + 'static,
    ) {
        self.push_read_scroll_offset(key.into(), Box::new(move |s, pos, tx| f(StateAccess::new(s), pos, tx)));
    }
}
