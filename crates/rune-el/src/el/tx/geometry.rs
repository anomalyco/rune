//! Wrap-aware caret and byte-range geometry queries for `text_input` elements on [`Tx`].

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use super::pick::{PickRead, TextCaretGeometryFn, TextRangeRectsFn};
use crate::Tx;
use crate::states::StateAccess;

impl Tx {
    #[inline(never)]
    fn push_text_caret_geometry(
        &mut self,
        key: String,
        byte: usize,
        affinity: crate::text::Affinity,
        f: TextCaretGeometryFn,
    ) {
        self.cold_mut().pick_reads.push(PickRead::TextCaretGeometry {
            key,
            byte,
            affinity,
            f: Rc::new(Cell::new(Some(f))),
        });
    }

    #[inline(never)]
    fn push_text_range_rects(&mut self, key: String, range: Range<usize>, f: TextRangeRectsFn) {
        self.cold_mut().pick_reads.push(PickRead::TextRangeRects {
            key,
            range,
            f: Rc::new(Cell::new(Some(f))),
        });
    }

    /// Read the wrap-aware caret box and visual-row byte bounds for model byte `byte` with
    /// `affinity` in the text field named `key` (focused or not), from the last layout.
    ///
    /// Runs `f` after this handler, before its view commit, in unclipped window points after
    /// scrolling, matching `Runtime::text_caret_geometry`. Receives `None` when `key` is missing,
    /// exiting, unmounted, not a text field, secure, uses `El::text_geometry`, or is not yet laid
    /// out. Call [`Tx::live_only`] inside `f` when nothing the view reads changed.
    #[inline]
    pub fn text_caret_geometry<S: 'static>(
        &mut self,
        key: impl Into<String>,
        byte: usize,
        affinity: crate::text::Affinity,
        f: impl FnOnce(&mut S, Option<crate::TextCaretGeometry>, &mut Tx) + 'static,
    ) {
        self.push_text_caret_geometry(
            key.into(),
            byte,
            affinity,
            Box::new(move |s, geom, tx| {
                if let Some(s) = s.cast::<S>() {
                    f(s, geom, tx);
                }
            }),
        );
    }

    /// [`Self::text_caret_geometry`] delivering the active state via [`StateAccess`] so
    /// non-generic handlers can query caret geometry without naming `S`.
    #[inline]
    pub fn text_caret_geometry_erased(
        &mut self,
        key: impl Into<String>,
        byte: usize,
        affinity: crate::text::Affinity,
        f: impl FnOnce(StateAccess<'_>, Option<crate::TextCaretGeometry>, &mut Tx) + 'static,
    ) {
        self.push_text_caret_geometry(
            key.into(),
            byte,
            affinity,
            Box::new(move |s, geom, tx| f(StateAccess::new(s), geom, tx)),
        );
    }

    /// Read the unclipped window-point boxes `[x, y, w, h]` (one per visual row, in reading order,
    /// after scrolling) covering model byte `range` of the text field named `key` (focused or
    /// not), from the last layout.
    ///
    /// Runs `f` after this handler, before its view commit, matching `Runtime::text_range_rects`.
    /// Receives an empty `Vec` for empty or reversed ranges, hidden/concealed-only ranges,
    /// missing or secure fields, or fields using `El::text_geometry`. Call [`Tx::live_only`]
    /// inside `f` when nothing the view reads changed.
    #[inline]
    pub fn text_range_rects<S: 'static>(
        &mut self,
        key: impl Into<String>,
        range: Range<usize>,
        f: impl FnOnce(&mut S, Vec<[f32; 4]>, &mut Tx) + 'static,
    ) {
        self.push_text_range_rects(
            key.into(),
            range,
            Box::new(move |s, rects, tx| {
                if let Some(s) = s.cast::<S>() {
                    f(s, rects, tx);
                }
            }),
        );
    }

    /// [`Self::text_range_rects`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can query range boxes without naming `S`.
    #[inline]
    pub fn text_range_rects_erased(
        &mut self,
        key: impl Into<String>,
        range: Range<usize>,
        f: impl FnOnce(StateAccess<'_>, Vec<[f32; 4]>, &mut Tx) + 'static,
    ) {
        self.push_text_range_rects(
            key.into(),
            range,
            Box::new(move |s, rects, tx| f(StateAccess::new(s), rects, tx)),
        );
    }
}
