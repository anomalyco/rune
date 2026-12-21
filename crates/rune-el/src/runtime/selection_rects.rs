//! `Cx::selection_rects`: the line boxes of the [`El::selectable`](crate::El::selectable)
//! text selection, for a view that places something over it (a Quote button). It is a layout
//! read like `Cx::layout`, under a key no element can have, so it settles, replays from
//! `memo` and re-runs the view the same way; the boxes ride along with the rects the view is
//! given.
use std::rc::Rc;
use super::{Cx, cx, element_path, layout_read};

/// The layout-read key `Cx::selection_rects` reads under.
#[doc(hidden)] pub const SELECTION: &str = "\u{1}selection";

/// The prefix of a `Cx::field_selection_rects` layout-read key, which no element key starts with.
const FIELD_SELECTION: &str = "\u{1}field_selection:";

/// The layout-read key `Cx::field_selection_rects(key)` is noted under.
#[doc(hidden)] pub fn field_selection_key(key: &str) -> String {
    [FIELD_SELECTION, key].concat()
}

/// The prefix of a `Cx::field_selection_bounds` layout-read key; matching user keys are escaped
/// by `layout_read::encode_user_key` so they never collide with or trigger bounds reads.
const FIELD_SELECTION_BOUNDS: &str = "\u{1}field_selection_bounds:";

/// The layout-read key `Cx::field_selection_bounds(key)` is noted under.
#[doc(hidden)] pub fn field_selection_bounds_key(key: &str) -> String {
    [FIELD_SELECTION_BOUNDS, key].concat()
}

/// The field key a `Cx::field_selection_rects` read key stands for, or `None` for other reads.
#[doc(hidden)] pub fn field_selection_read_key(key: &str) -> Option<&str> {
    key.strip_prefix(FIELD_SELECTION)
}

/// The field key a `Cx::field_selection_bounds` read key stands for, or `None` for other reads.
#[doc(hidden)] pub fn field_selection_bounds_read_key(key: &str) -> Option<&str> {
    key.strip_prefix(FIELD_SELECTION_BOUNDS)
}

/// Whether `key` is either a `Cx::field_selection_rects` or `Cx::field_selection_bounds` read key.
#[inline]
#[doc(hidden)] pub fn is_field_selection_read_key(key: &str) -> bool {
    field_selection_read_key(key).is_some() || field_selection_bounds_read_key(key).is_some()
}

/// The focused non-secure text field's path and selection line boxes, when any view read
/// `Cx::field_selection_rects`.
#[doc(hidden)] pub type FieldSelection = Option<(Rc<str>, Rc<[[f32; 4]]>)>;

/// The focused non-secure text field's path and unclipped selection union `[x, y, w, h]`, when
/// any view read `Cx::field_selection_bounds`.
#[doc(hidden)] pub type FieldSelectionBounds = Option<(Rc<str>, [f32; 4])>;

/// Whether focused field path `path` matches `key`, mirroring [`Cx::caret`] (the field's own
/// key or an ancestor's key) plus key paths such as `"composer/input"`.
#[doc(hidden)] pub fn field_path_matches(path: &str, key: &str) -> bool {
    if key.is_empty() { return false; }
    path == key
        || path.split('/').any(|seg| element_path::segment_matches_key(seg, key))
        || (key.contains('/') && element_path::keyed_suffix_matches(path, key))
}

/// The selection line boxes of `sel` when its focused field matches `key`, else empty.
#[doc(hidden)] pub fn field_selection_of<'a>(sel: &'a FieldSelection, key: &str) -> &'a [[f32; 4]] {
    match sel {
        Some((path, boxes)) if field_path_matches(path, key) => boxes,
        _ => &[],
    }
}

/// The selection bounding rect of `sel` when its focused field matches `key`, else `None`.
#[doc(hidden)] pub fn field_selection_bounds_of(sel: &FieldSelectionBounds, key: &str) -> Option<[f32; 4]> {
    match sel {
        Some((path, bounds)) if field_path_matches(path, key) => Some(*bounds),
        _ => None,
    }
}

/// The active focused field's path and unclipped selection union stored in `LayoutRects::rects`.
#[doc(hidden)] pub fn seen_field_selection_bounds(
    rects: &layout_read::LayoutRects,
) -> Option<(&str, [f32; 4])> {
    rects.rects.iter().find_map(|(k, v)| {
        let path = field_selection_bounds_read_key(k)?;
        Some((path, (*v)?))
    })
}

/// The selection bounding rect stored in `rects` when its focused field matches `key`, else `None`.
#[doc(hidden)] pub fn seen_field_selection_bounds_for(
    rects: &layout_read::LayoutRects,
    key: &str,
) -> Option<[f32; 4]> {
    let (path, bounds) = seen_field_selection_bounds(rects)?;
    field_path_matches(path, key).then_some(bounds)
}

/// Replaces the single active `field_selection_bounds` entry inside `rects.rects`, avoiding a
/// copy-on-write clone when the stored `(path, bounds)` is already bit-identical.
#[doc(hidden)] pub fn set_field_selection_bounds(
    rects: &mut layout_read::LayoutRects,
    next: FieldSelectionBounds,
) {
    let unchanged = match (seen_field_selection_bounds(rects), next.as_ref()) {
        (None, None) => true,
        (Some((sp, sb)), Some((np, nb))) => {
            sp == &**np && sb.map(f32::to_bits) == nb.map(f32::to_bits)
        }
        _ => false,
    };
    if unchanged {
        return;
    }
    let map = Rc::make_mut(&mut rects.rects);
    map.retain(|k, _| field_selection_bounds_read_key(k).is_none());
    if let Some((path, bounds)) = next {
        map.insert(field_selection_bounds_key(&path), Some(bounds));
    }
}

impl cx::CxCore {
    #[doc(hidden)] pub fn selection_rects(&self) -> Vec<[f32; 4]> {
        layout_read::note_read(&mut self.layout_reads.borrow_mut(), SELECTION, None);
        crate::memo::read_selection(&self.layout.selection);
        self.layout.selection.to_vec()
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[doc(hidden)] pub fn field_selection_rects(&self, key: &str) -> Vec<[f32; 4]> {
        let read_key = field_selection_key(key);
        layout_read::note_read_at(
            &mut self.layout_reads.borrow_mut(),
            &read_key,
            None,
            layout_read::debug_caller(),
        );
        let boxes = match &self.layout.field_selection {
            Some((path, boxes)) if field_path_matches(path, key) => boxes.clone(),
            _ => Rc::default(),
        };
        crate::memo::read_field_selection(key, &boxes);
        boxes.to_vec()
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[doc(hidden)] pub fn field_selection_bounds(&self, key: &str) -> Option<[f32; 4]> {
        let read_key = field_selection_bounds_key(key);
        layout_read::note_read_at(
            &mut self.layout_reads.borrow_mut(),
            &read_key,
            None,
            layout_read::debug_caller(),
        );
        let bounds = seen_field_selection_bounds_for(&self.layout, key);
        crate::memo::read_layout(&read_key, bounds);
        bounds
    }
}

impl<S> Cx<S> {
    /// The line boxes of the text selection, `[x, y, w, h]` each in window points after
    /// scrolling, in reading order: one per line of each selected text, as its highlight draws
    /// them. Empty (and allocating nothing) when nothing is selected or only a caret is placed.
    /// Boxes aren't clipped to their scroll viewport, so a view can tell when the selection has
    /// scrolled out of sight. Only mounted texts have boxes: the rows of a virtual list that
    /// scrolled away have none. Like [`Cx::layout`], boxes are layout points: an ancestor's
    /// [`El::scale`](crate::El::scale) isn't applied.
    ///
    /// A view that reads it re-runs when a box appears, goes, or moves by more than half a
    /// point: in the same commit when layout moved it, the next frame when the selection
    /// changed or scrolling moved it. While a drag changes the selection that's every frame,
    /// so a toolbar that waits for the release
    /// ([`SelectionChange::dragging`](crate::SelectionChange::dragging)) should only read it
    /// once shown. A `memo` that reads it is rebuilt when the boxes move.
    #[inline(always)]
    pub fn selection_rects(&self) -> Vec<[f32; 4]> {
        self.core.selection_rects()
    }

    /// The focused (or in-window field-menu-held) text field's selection line boxes, `[x, y, w, h]`
    /// each in window points after scrolling (including single-line horizontal scroll), in reading
    /// order, when that field is keyed `key`, sits inside `key`, or matches key path `key`.
    ///
    /// Empty (and allocating nothing) when the field is unfocused outside an open in-window field
    /// menu, has only a caret, is composing an IME preedit, or is secure. Like [`Cx::selection_rects`]
    /// and [`Cx::caret`], boxes are unclipped layout points (an ancestor's [`El::scale`](crate::El::scale) isn't applied).
    ///
    /// A view that reads it re-runs when a box appears, goes, or moves by more than half a point:
    /// in the same commit when layout or an edit moved it, and the next frame when scrolling
    /// moved it. A `memo` that reads it is rebuilt when the boxes move.
    ///
    /// ```
    /// use rune::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, text_input};
    ///
    /// fn view(edit: &TextEdit, cx: &mut Cx<TextEdit>) -> El {
    ///     let _boxes = cx.field_selection_rects("composer");
    ///     col().size(240.0, 80.0).child(
    ///         text_input(edit, TextStyle::new(14.0, 400.0)).key("composer").w_full(),
    ///     )
    /// }
    ///
    /// let mut edit = TextEdit::new("hello world");
    /// edit.focused = true;
    /// edit.set_selection(0, 5);
    /// let mut rt = Runtime::new(edit, view, (240.0, 80.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// ```
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline(always)]
    pub fn field_selection_rects(&self, key: &str) -> Vec<[f32; 4]> {
        self.core.field_selection_rects(key)
    }

    /// The bounding rectangle `[x, y, w, h]` in window points covering the union of the focused
    /// (or in-window field-menu-held) text field's selection line boxes after scrolling (including
    /// single-line horizontal scroll), when that field is keyed `key`, sits inside `key`, or
    /// matches key path `key`.
    ///
    /// Returns `None` (without materializing the per-line box list) when the field is unfocused
    /// outside an open in-window field menu, has only a caret, is composing an IME preedit, or is
    /// secure. Like [`Cx::field_selection_rects`], the union is unclipped layout points (an
    /// ancestor's [`El::scale`](crate::El::scale) isn't applied), projected from device-pixel
    /// layout bounds so scrolling stays O(1) and moving one endpoint reuses the unchanged interior.
    ///
    /// Tracked independently from [`Cx::field_selection_rects`]: a view (or `memo`) that reads it
    /// re-runs only when the union appears, disappears, or any edge/size moves by more than half a
    /// point.
    ///
    /// ```
    /// use rune::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, text_input};
    ///
    /// fn view(edit: &TextEdit, cx: &mut Cx<TextEdit>) -> El {
    ///     let _bounds = cx.field_selection_bounds("composer");
    ///     col().size(240.0, 80.0).child(
    ///         text_input(edit, TextStyle::new(14.0, 400.0)).key("composer").w_full(),
    ///     )
    /// }
    ///
    /// let mut edit = TextEdit::new("hello world");
    /// edit.focused = true;
    /// edit.set_selection(0, 5);
    /// let mut rt = Runtime::new(edit, view, (240.0, 80.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// ```
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline(always)]
    pub fn field_selection_bounds(&self, key: &str) -> Option<[f32; 4]> {
        self.core.field_selection_bounds(key)
    }
}

/// Bytes `a..b` of the text at a path.
#[doc(hidden)] pub type SelectedRange = (String, usize, usize);

/// Whether any box of `a` and `b` differs by more than half a point, or one has a box the
/// other lacks.
#[doc(hidden)] pub fn boxes_moved(a: &[[f32; 4]], b: &[[f32; 4]]) -> bool {
    a.len() != b.len()
        || (!std::ptr::eq(a.as_ptr(), b.as_ptr())
            && a.iter().zip(b).any(|(x, y)| layout_read::moved(Some(*x), Some(*y))))
}
