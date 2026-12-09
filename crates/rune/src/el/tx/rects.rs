//! Keyed rect reads on [`Tx`]: where one element or highlight is laid out, where it was last
//! drawn, and batched post-layout highlight reads scoped to a vertical scroll viewport.

use std::cell::Cell;
use std::rc::Rc;

use crate::el::{LayoutReadFn, PickRead, PresentedReadFn};
use crate::runtime::HighlightReadRequest;
use crate::states::StateAccess;
use crate::{HighlightLayoutBatch, HighlightLayoutQuery, Tx};

impl Tx {
    /// Read the laid-out rect `[x, y, w, h]` of the element or keyed
    /// [`TextHighlight`](crate::TextHighlight) named `key` (a key or key path, as
    /// [`Cx::layout`](crate::Cx::layout) resolves it) in window points, after its viewports'
    /// scrolling, as [`El::on_layout`](crate::El::on_layout) handlers hear it. This is where
    /// layout puts it, not a frame of its spring: read [`Tx::read_presented`] for that. For a
    /// keyed `TextHighlight`, this returns the scrolled union rect across its line boxes.
    ///
    /// Runs `f` after this handler, before its view commit, like [`Tx::element_at`], so it
    /// still sees an element or highlight this handler removes from the model: a handler that
    /// deletes rows can read where they stand and start an effect from there. To read batched
    /// highlight geometry *after* the current frame's commit, layout, and scroll pass instead,
    /// use [`Tx::read_highlights_after_layout`] or [`Tx::read_highlights_after_layout_with`].
    /// Nothing is noted as a layout read, so nothing re-runs when the rect later moves. `f`
    /// receives `None` when no element or highlight matches `key`. Queries queued by `f` itself
    /// wait until the next frame.
    ///
    /// ```
    /// use rune::{Color, Cx, El, Env, Runtime, Tx, col, el};
    ///
    /// #[derive(Default)]
    /// struct State { rows: Vec<u32>, from: Option<[f32; 4]> }
    ///
    /// fn view(s: &State, _: &mut Cx<State>) -> El {
    ///     col().children(s.rows.iter().map(|&n| {
    ///         el().key(format!("row-{n}")).size(100.0, 20.0).fill(Color::WHITE).on_press(move |s: &mut State, tx: &mut Tx| {
    ///             s.rows.retain(|&r| r != n);
    ///             tx.read_layout(format!("row-{n}"), |s: &mut State, rect, _| s.from = rect);
    ///         })
    ///     }))
    /// }
    ///
    /// let mut rt = Runtime::new(State { rows: vec![1, 2, 3], from: None }, view, (100.0, 100.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// let (x, y) = rt.find("row-2").unwrap();
    /// rt.pointer_down(x, y);
    /// rt.pointer_up(x, y);
    /// rt.frame(0.0);
    /// assert_eq!(rt.state.rows, [1, 3]);
    /// assert_eq!(rt.state.from, Some([0.0, 20.0, 100.0, 20.0]));
    /// ```
    pub fn read_layout<S: 'static>(&mut self, key: impl Into<String>, f: impl FnOnce(&mut S, Option<[f32; 4]>, &mut Tx) + 'static) {
        let f: LayoutReadFn = Box::new(move |s, rect, tx| {
            if let Some(s) = s.cast::<S>() { f(s, rect, tx); }
        });
        self.cold_mut().pick_reads.push(PickRead::Layout { key: key.into(), f: Rc::new(Cell::new(Some(f))) });
    }

    /// [`Self::read_layout`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can query laid-out geometry without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn read_layout_erased(
        &mut self,
        key: impl Into<String>,
        f: impl FnOnce(StateAccess<'_>, Option<[f32; 4]>, &mut Tx) + 'static,
    ) {
        let f: LayoutReadFn = Box::new(move |s, rect, tx| f(StateAccess::new(s), rect, tx));
        self.cold_mut().pick_reads.push(PickRead::Layout { key: key.into(), f: Rc::new(Cell::new(Some(f))) });
    }

    /// Read the rect `[x, y, w, h]` in window points and the effective opacity (ancestors
    /// included) of the element named `key` (a key or key path) as the last presented frame drew
    /// it, exiting or not: [`Runtime::presented`](crate::Runtime::presented) from a handler.
    /// Mid-animation this is the spring's current frame, not where layout is taking it.
    ///
    /// Runs `f` after this handler, before its view commit, like [`Tx::read_layout`]. `f`
    /// receives `None` when no element matches `key`. Queries queued by `f` itself wait until
    /// the next frame.
    pub fn read_presented<S: 'static>(&mut self, key: impl Into<String>, f: impl FnOnce(&mut S, Option<([f32; 4], f32)>, &mut Tx) + 'static) {
        let f: PresentedReadFn = Box::new(move |s, drawn, tx| {
            if let Some(s) = s.cast::<S>() { f(s, drawn, tx); }
        });
        self.cold_mut().pick_reads.push(PickRead::Presented { key: key.into(), f: Rc::new(Cell::new(Some(f))) });
    }

    /// [`Self::read_presented`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can query last-presented geometry without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn read_presented_erased(
        &mut self,
        key: impl Into<String>,
        f: impl FnOnce(StateAccess<'_>, Option<([f32; 4], f32)>, &mut Tx) + 'static,
    ) {
        let f: PresentedReadFn = Box::new(move |s, drawn, tx| f(StateAccess::new(s), drawn, tx));
        self.cold_mut().pick_reads.push(PickRead::Presented { key: key.into(), f: Rc::new(Cell::new(Some(f))) });
    }

    /// Read the trailing visual caret rect `[x, y, w, h]` in window points of the last grapheme
    /// that has started to appear inside the mounted, non-exiting, non-secure text or container
    /// named `key` (a key or key path): [`Runtime::reveal_caret`](crate::Runtime::reveal_caret)
    /// from a handler.
    ///
    /// Runs `f` after this handler, before its view commit, like [`Tx::read_layout`]. `f`
    /// receives `None` when `key` is missing, exiting, secure, or contains no laid-out text.
    /// Queries queued by `f` itself wait until the next frame.
    pub fn read_reveal_caret<S: 'static>(
        &mut self,
        key: impl Into<String>,
        f: impl FnOnce(&mut S, Option<[f32; 4]>, &mut Tx) + 'static,
    ) {
        let f: LayoutReadFn = Box::new(move |s, rect, tx| {
            if let Some(s) = s.cast::<S>() { f(s, rect, tx); }
        });
        self.cold_mut().pick_reads.push(PickRead::RevealCaret { key: key.into(), f: Rc::new(Cell::new(Some(f))) });
    }

    /// [`Self::read_reveal_caret`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can query reveal caret geometry without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn read_reveal_caret_erased(
        &mut self,
        key: impl Into<String>,
        f: impl FnOnce(StateAccess<'_>, Option<[f32; 4]>, &mut Tx) + 'static,
    ) {
        let f: LayoutReadFn = Box::new(move |s, rect, tx| f(StateAccess::new(s), rect, tx));
        self.cold_mut().pick_reads.push(PickRead::RevealCaret { key: key.into(), f: Rc::new(Cell::new(Some(f))) });
    }

    /// Read the post-layout geometry of keyed [`TextHighlight`](crate::TextHighlight) ranges
    /// mounted inside the vertical scroll viewport named `viewport`, in one batched pass after
    /// this frame's commit, layout, and scroll pass finish.
    ///
    /// Mounted highlights scrolled above or below the viewport's visible fold still report
    /// `Some(...)` (with negative `y` or `y >= viewport_h` in `viewport_rect`) so callers can
    /// pick the nearest match below the viewport top or compute scrollbar tick positions.
    /// Unmounted, exiting, secure, empty/elided, or out-of-viewport keys report `None`.
    ///
    /// Reads reuse the already-shaped text layouts and share a single key index across the batch
    /// (zero extra work when unused). State mutations and requests queued by `f` take effect on
    /// the next frame; call [`Tx::live_only`] inside `f` when nothing the view reads changed.
    /// To also capture a pre-commit `previous_key` anchor across text updates, use
    /// [`Self::read_highlights_after_layout_with`].
    ///
    /// ```
    /// use rune::{Color, Cx, El, Env, HighlightLayoutBatch, Runtime, ScrollSpec, TextHighlight, TextStyle, col, text};
    ///
    /// #[derive(Default)]
    /// struct State { batch: Option<HighlightLayoutBatch> }
    ///
    /// fn view(_: &State, _: &mut Cx<State>) -> El {
    ///     let body = col().w_full().children((0..10).map(|i| {
    ///         text(format!("row {i} match"))
    ///             .font(TextStyle::new(14.0, 400.0).lh(20.0))
    ///             .h(20.0)
    ///             .text_highlight(TextHighlight::new(6..11, Color::WHITE).key(format!("m-{i}")))
    ///     }));
    ///     col().size(160.0, 60.0).child(
    ///         col().key("scroll").size(160.0, 60.0).scroll(ScrollSpec { stick_bottom: false }).child(body),
    ///     )
    /// }
    ///
    /// let mut rt = Runtime::new(State::default(), view, (160.0, 60.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// rt.update(|_, tx| {
    ///     tx.scroll_to_instant("scroll", 0.0, 40.0);
    ///     tx.read_highlights_after_layout("scroll", ["m-0", "m-2", "m-8"], |s: &mut State, batch, tx| {
    ///         s.batch = Some(batch);
    ///         tx.live_only();
    ///     });
    /// });
    /// rt.frame(0.0);
    /// let batch = rt.state.batch.as_ref().unwrap();
    /// assert_eq!(batch.scroll_offset, [0.0, 40.0]);
    /// assert!(batch.highlights[0].as_ref().unwrap().bottom() <= 0.0);
    /// assert!(batch.highlights[1].as_ref().unwrap().top() >= 0.0);
    /// assert!(batch.highlights[2].as_ref().unwrap().top() >= 60.0);
    /// ```
    pub fn read_highlights_after_layout<S: 'static, K: Into<String>>(
        &mut self,
        viewport: impl Into<String>,
        keys: impl IntoIterator<Item = K>,
        f: impl FnOnce(&mut S, HighlightLayoutBatch, &mut Tx) + 'static,
    ) {
        self.read_highlights_after_layout_with(HighlightLayoutQuery::new(viewport, keys), f);
    }

    /// [`Self::read_highlights_after_layout`] delivering the active state via [`StateAccess`] so
    /// non-generic handlers can inspect post-layout highlight batches without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn read_highlights_after_layout_erased<K: Into<String>>(
        &mut self,
        viewport: impl Into<String>,
        keys: impl IntoIterator<Item = K>,
        f: impl FnOnce(StateAccess<'_>, HighlightLayoutBatch, &mut Tx) + 'static,
    ) {
        self.read_highlights_after_layout_with_erased(HighlightLayoutQuery::new(viewport, keys), f);
    }

    /// [`Self::read_highlights_after_layout`] using a [`HighlightLayoutQuery`], allowing an
    /// optional [`HighlightLayoutQuery::previous_key`] anchor captured *before* the current
    /// frame's commit so a surviving highlight at the same mounted text owner
    /// ([`NodeId`](crate::NodeId)) and authored UTF-8 byte start can be matched across edits.
    pub fn read_highlights_after_layout_with<S: 'static>(
        &mut self,
        query: HighlightLayoutQuery,
        f: impl FnOnce(&mut S, HighlightLayoutBatch, &mut Tx) + 'static,
    ) {
        let cb: crate::runtime::selection::highlight_reads::HighlightReadFn =
            Box::new(move |s, batch, tx| {
                if let Some(s) = s.cast::<S>() {
                    f(s, batch, tx);
                }
            });
        self.cold_mut().highlight_reads.push(HighlightReadRequest::new(query, cb));
    }

    /// [`Self::read_highlights_after_layout_with`] delivering the active state via
    /// [`StateAccess`] so non-generic handlers can inspect post-layout highlight batches without
    /// naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn read_highlights_after_layout_with_erased(
        &mut self,
        query: HighlightLayoutQuery,
        f: impl FnOnce(StateAccess<'_>, HighlightLayoutBatch, &mut Tx) + 'static,
    ) {
        let cb: crate::runtime::selection::highlight_reads::HighlightReadFn =
            Box::new(move |s, batch, tx| f(StateAccess::new(s), batch, tx));
        self.cold_mut().highlight_reads.push(HighlightReadRequest::new(query, cb));
    }
}

#[cfg(test)]
#[path = "rects_tests.rs"]
mod tests;