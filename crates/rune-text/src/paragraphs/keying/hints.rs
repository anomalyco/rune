//! Thread-local edit/preedit splice hints and compact [`Keyed`] metadata for incremental paragraph
//! layout without retaining duplicate `Rc<str>` document copies.

use std::rc::Rc;

use super::super::types::{ShiftTable, Top2Width};
use super::super::{Alignment, Flow, ParagraphLayout, Span};
use super::ReuseBounds;

/// Hard byte cap on wide `!can_shape` single-line paragraphs spared during bounded eviction.
pub(in crate::paragraphs) const RESIZE_PROTECT_MAX_BYTES: usize = 64 * 1024;
/// Hard paragraph cap on wide `!can_shape` single-line paragraphs spared during bounded eviction.
pub(in crate::paragraphs) const RESIZE_PROTECT_MAX_PARAS: usize = 1_024;

/// Fast 64-bit FxHash matching `rune_edit::secure::fx_hash_bytes` to verify document identity
/// across `LastEdit` and IME preedit splice hints without retaining a duplicate `Rc<str>` copy.
#[inline]
pub(crate) fn fx_hash_bytes(bytes: &[u8]) -> u64 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let mut h = 0u64;
    let (chunks, rem) = bytes.as_chunks::<8>();
    for &chunk in chunks {
        h = (h.rotate_left(5) ^ u64::from_le_bytes(chunk)).wrapping_mul(K);
    }
    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        h = (h.rotate_left(5) ^ u64::from_le_bytes(tail)).wrapping_mul(K);
    }
    (h.rotate_left(5) ^ bytes.len() as u64).wrapping_mul(K)
}

/// Byte-level splice bounds and pre/post content hashes recorded by an upstream `TextEdit` edit.
#[derive(Clone, Copy)]
pub(crate) struct EditSplice {
    pub(crate) prev_rev: u64,
    pub(crate) new_rev: u64,
    pub(crate) prev_hash: u64,
    pub(crate) new_hash: u64,
    pub(crate) at: u32,
    pub(crate) removed: u32,
    pub(crate) inserted: u32,
}

/// Active IME preedit splice layered over a `TextEdit`'s committed base text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DisplaySplice {
    pub(crate) display_hash: u64,
    pub(crate) at: u32,
    pub(crate) removed: u32,
    pub(crate) inserted: u32,
}

/// Model identity, revision, content hash, optional IME preedit splice, and optional single-range
/// edit splice hint registered for a `TextEdit` buffer `(ptr, len)` just before layout.
#[derive(Clone, Copy)]
pub(crate) struct EditHint {
    ptr: usize,
    len: usize,
    pub(crate) model_id: u64,
    pub(crate) rev: u64,
    pub(crate) text_hash: u64,
    pub(crate) preedit: Option<DisplaySplice>,
    /// Optional `TextInput::shape_key` bound to this exact certified `(ptr, len, content_hash)`
    /// snapshot in the same commit; when matched, `reuse_bounds` skips re-hashing `content`.
    pub(crate) certified_shape_key: Option<u64>,
    pub(crate) last_edit: Option<EditSplice>,
}

impl EditHint {
    /// Expected FxHash of the live layout `content` slice (`display_hash` during IME preedit,
    /// committed `text_hash` otherwise).
    #[inline]
    pub(crate) fn content_hash(self) -> u64 {
        self.preedit.map_or(self.text_hash, |p| p.display_hash)
    }
}

const EDIT_HINT_SLOTS: usize = 8;

thread_local! {
    static EDIT_HINTS: std::cell::RefCell<([Option<EditHint>; EDIT_HINT_SLOTS], usize)> =
        const { std::cell::RefCell::new(([None; EDIT_HINT_SLOTS], 0)) };
}

fn insert_edit_hint(hint: EditHint) {
    EDIT_HINTS
        .try_with(|cell| {
            let Ok(mut state) = cell.try_borrow_mut() else {
                return;
            };
            if let Some(slot) = state.0.iter_mut().find(|s| s.is_some_and(|h| h.ptr == hint.ptr)) {
                *slot = Some(hint);
                return;
            }
            if let Some(slot) = state.0.iter_mut().find(|s| s.is_none()) {
                *slot = Some(hint);
                return;
            }
            let idx = state.1 % EDIT_HINT_SLOTS;
            state.0[idx] = Some(hint);
            state.1 = (idx + 1) % EDIT_HINT_SLOTS;
        })
        .ok();
}

pub(in crate::paragraphs) fn note_edit_hint(
    ptr: usize,
    len: usize,
    model_id: u64,
    rev: u64,
    text_hash: u64,
    last_edit: Option<(u64, u64, u64, u64, u32, u32, u32)>,
) {
    let hint = EditHint {
        ptr,
        len,
        model_id,
        rev,
        text_hash,
        preedit: None,
        certified_shape_key: None,
        last_edit: last_edit.map(|(prev_rev, new_rev, prev_hash, new_hash, at, removed, inserted)| EditSplice {
            prev_rev,
            new_rev,
            prev_hash,
            new_hash,
            at,
            removed,
            inserted,
        }),
    };
    insert_edit_hint(hint);
}

pub(in crate::paragraphs) fn note_preedit_hint(
    ptr: usize,
    len: usize,
    model_id: u64,
    rev: u64,
    text_hash: u64,
    preedit: (u64, u32, u32, u32),
    last_edit: Option<(u64, u64, u64, u64, u32, u32, u32)>,
) {
    let (display_hash, at, removed, inserted) = preedit;
    let hint = EditHint {
        ptr,
        len,
        model_id,
        rev,
        text_hash,
        preedit: Some(DisplaySplice { display_hash, at, removed, inserted }),
        certified_shape_key: None,
        last_edit: last_edit.map(|(prev_rev, new_rev, prev_hash, new_hash, at, removed, inserted)| EditSplice {
            prev_rev,
            new_rev,
            prev_hash,
            new_hash,
            at,
            removed,
            inserted,
        }),
    };
    insert_edit_hint(hint);
}

pub(in crate::paragraphs) fn certify_edit_hint_shape(ptr: usize, len: usize, content_hash: u64, shape_key: u64) {
    EDIT_HINTS
        .try_with(|cell| {
            let Ok(mut state) = cell.try_borrow_mut() else {
                return;
            };
            if let Some(slot) = state
                .0
                .iter_mut()
                .flatten()
                .find(|h| h.ptr == ptr && h.len == len && h.content_hash() == content_hash)
            {
                slot.certified_shape_key = Some(shape_key);
            }
        })
        .ok();
}

pub(in crate::paragraphs) fn hint_content_hash(content: &str) -> Option<u64> {
    lookup_edit_hint(content).map(EditHint::content_hash)
}

pub(in crate::paragraphs) fn evict_model_edit_hints(model_id: u64) {
    EDIT_HINTS
        .try_with(|cell| {
            let Ok(mut state) = cell.try_borrow_mut() else {
                return;
            };
            for slot in &mut state.0 {
                if slot.is_some_and(|h| h.model_id == model_id) {
                    *slot = None;
                }
            }
        })
        .ok();
}

#[cfg(test)]
pub(in crate::paragraphs) fn clear_edit_hints() {
    EDIT_HINTS
        .try_with(|cell| {
            if let Ok(mut state) = cell.try_borrow_mut() {
                state.0 = [None; EDIT_HINT_SLOTS];
                state.1 = 0;
            }
        })
        .ok();
}

pub(crate) fn lookup_edit_hint(content: &str) -> Option<EditHint> {
    let ptr = content.as_ptr().addr();
    let len = content.len();
    EDIT_HINTS
        .try_with(|cell| {
            let Ok(state) = cell.try_borrow() else {
                return None;
            };
            state.0.iter().copied().flatten().find(|h| h.ptr == ptr && h.len == len)
        })
        .ok()
        .flatten()
}

/// A text's key inputs that aren't per paragraph, so an edit keys only the paragraphs it touched
/// and takes the others' keys as they were. Interactive `TextEdit` fields carry
/// `(model_id, rev, text_hash, preedit)` without copying `content` into an `Rc<str>`; non-editor
/// callers retain `content` for `common_start`/`common_end` fallback diffs.
#[derive(Clone)]
pub(crate) struct Keyed {
    pub(in crate::paragraphs) content: Option<Rc<str>>,
    pub(in crate::paragraphs) model_id: Option<u64>,
    pub(in crate::paragraphs) rev: std::cell::Cell<Option<u64>>,
    pub(in crate::paragraphs) text_hash: u64,
    pub(in crate::paragraphs) preedit: Option<DisplaySplice>,
    pub(in crate::paragraphs) doc_len: usize,
    pub(in crate::paragraphs) spans: Option<Rc<[Span]>>,
    pub(in crate::paragraphs) disjoint_spans: bool,
    pub(in crate::paragraphs) style_key: u64,
    pub(in crate::paragraphs) start_flow: Flow,
    pub(in crate::paragraphs) forced: Option<Flow>,
    pub(in crate::paragraphs) width_top2: Top2Width,
    pub(in crate::paragraphs) full_width_top2: Top2Width,
    /// True when every paragraph boundary `y` is an exact integer below `2^24`, so
    /// `f64::from(ps[k].y)` matches the cumulative `f64` sum of `ps[..k]` bit-for-bit.
    pub(in crate::paragraphs) exact_int_y: bool,
    pub(in crate::paragraphs) shifts: ShiftTable,
    pub(in crate::paragraphs) primary_face: Option<super::super::fallback_retain::PrimaryFace>,
    pub(in crate::paragraphs) unclean_shaped: u32,
    pub(in crate::paragraphs) cost_units: std::cell::Cell<u32>,
    /// Exact `(shaped_bytes, shaped_count)` for O(1) settled/lazy `cache_cost` transitions.
    pub(in crate::paragraphs) cost_shaped: std::cell::Cell<Option<(usize, usize)>>,
    pub(crate) tracked_bytes: std::cell::Cell<u32>,
    pub(in crate::paragraphs) cache_key: u64,
    pub(in crate::paragraphs) lazy_meta: Option<Rc<LazyMeta>>,
    pub(in crate::paragraphs) evict_state: std::cell::Cell<Option<((u64, u32, u32, u64, u32), usize, u32, u16)>>,
    /// Narrowest finite positive `max_width` observed across consecutive pure width-change
    /// rebreaks; cleared on edits or unbounded (`Duration::MAX`) eviction (`trim_unused`/`rest`).
    pub(in crate::paragraphs) recent_narrow_width: std::cell::Cell<Option<f32>>,
}

/// Immutable style and wrap configuration retained on `Keyed` for deferrable inputs so
/// off-screen eviction can re-attach `Rc<Lazy>` after a layout has been fully settled.
#[derive(Clone)]
pub(in crate::paragraphs) struct LazyMeta {
    pub(in crate::paragraphs) style: crate::TextStyle,
    pub(in crate::paragraphs) forced: Option<Flow>,
    pub(in crate::paragraphs) element_features: Box<[([u8; 4], u16)]>,
    pub(in crate::paragraphs) mono_tab_columns: std::num::NonZeroU8,
    pub(in crate::paragraphs) wrap_anywhere: bool,
    pub(in crate::paragraphs) byte_order: bool,
    pub(in crate::paragraphs) by_line: bool,
    pub(in crate::paragraphs) allow_fixed_wrap: bool,
}

impl Keyed {
    /// Builds [`Keyed`] for a layout pass, skipping the full-document `Rc<str>` copy whenever a
    /// `TextEdit` direct or preedit hint is known, and sharing `content` / `spans` with `last`
    /// when equal.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::paragraphs) fn new(
        last: Option<&ParagraphLayout>,
        content: &str,
        hint: Option<EditHint>,
        layout_spans: &[Span],
        disjoint_spans: bool,
        style_key: u64,
        start_flow: Flow,
        forced: Option<Flow>,
        width_top2: Top2Width,
        full_width_top2: Top2Width,
        exact_int_y: bool,
    ) -> Self {
        let last_keyed = last.and_then(|l| l.keyed.as_ref());
        let (model_id, rev, text_hash, preedit, content_rc) = match hint {
            Some(h) => (Some(h.model_id), Some(h.rev), h.text_hash, h.preedit, None),
            None => (
                None,
                None,
                0,
                None,
                Some(
                    last_keyed
                        .and_then(|k| k.content.as_ref())
                        .or_else(|| {
                            last.and_then(|l| l.lazy.as_deref())
                                .and_then(|lz| lz.content.as_whole_rc())
                        })
                        .filter(|c| ***c == *content)
                        .cloned()
                        .unwrap_or_else(|| Rc::from(content)),
                ),
            ),
        };
        let spans = (!layout_spans.is_empty()).then(|| {
            last_keyed
                .and_then(|k| k.spans.as_ref())
                .or_else(|| last.and_then(|l| l.lazy.as_deref()).map(|lz| &lz.spans))
                .filter(|s| s.as_ref() == layout_spans)
                .cloned()
                .unwrap_or_else(|| Rc::from(layout_spans))
        });
        Self {
            content: content_rc,
            model_id,
            rev: std::cell::Cell::new(rev),
            text_hash,
            preedit,
            doc_len: content.len(),
            spans,
            disjoint_spans,
            style_key,
            start_flow,
            forced,
            width_top2,
            full_width_top2,
            exact_int_y,
            shifts: ShiftTable::Empty,
            primary_face: None,
            unclean_shaped: 0,
            cost_units: std::cell::Cell::new(0),
            cost_shaped: std::cell::Cell::new(None),
            tracked_bytes: std::cell::Cell::new(0),
            cache_key: 0,
            lazy_meta: None,
            evict_state: std::cell::Cell::new(None),
            recent_narrow_width: std::cell::Cell::new(None),
        }
    }

    /// Attaches cache key and reusable immutable style metadata so off-screen eviction can
    /// re-attach `Rc<Lazy>` even after all paragraphs have been shaped.
    pub(in crate::paragraphs) fn set_evict_meta(
        &mut self,
        prev_meta: Option<&Rc<LazyMeta>>,
        cache_key: u64,
        spec: &crate::TextInput<'_>,
        forced: Option<Flow>,
        allow_fixed_wrap: bool,
    ) {
        self.cache_key = cache_key;
        self.lazy_meta = prev_meta
            .filter(|m| {
                m.style == spec.style
                    && m.forced == forced
                    && m.by_line == spec.by_line
                    && m.allow_fixed_wrap == allow_fixed_wrap
                    && m.wrap_anywhere == spec.wrap_anywhere
                    && m.mono_tab_columns == spec.mono_tab_columns
                    && m.byte_order == spec.is_byte_order()
                    && &*m.element_features == spec.element_features
            })
            .cloned()
            .or_else(|| {
                Some(Rc::new(LazyMeta {
                    style: spec.style,
                    forced,
                    element_features: Box::from(spec.element_features),
                    mono_tab_columns: spec.mono_tab_columns,
                    wrap_anywhere: spec.wrap_anywhere,
                    byte_order: spec.is_byte_order(),
                    by_line: spec.by_line,
                    allow_fixed_wrap,
                }))
            });
    }

    /// Selects the best unchanged layout snapshot matching `whole` for sharing `Rc<str>` /
    /// `Rc<[Span]>`: prefers `last_paragraphs` when it carries `keyed` or `lazy`, else `prev`.
    #[inline]
    pub(in crate::paragraphs) fn snapshot_source<'a>(
        last_paragraphs: Option<&'a ParagraphLayout>,
        prev: Option<&'a ParagraphLayout>,
        whole: u64,
    ) -> Option<&'a ParagraphLayout> {
        last_paragraphs
            .filter(|o| o.whole == whole && (o.keyed.is_some() || o.lazy.is_some()))
            .or_else(|| prev.filter(|p| p.whole == whole))
    }

    /// Returns a verified whole-document `Rc<str>` matching `content` from `keyed`,
    /// `last_paragraphs.lazy`, or `prev.lazy` so pending resizes reuse the buffer directly
    /// without running `LazyContent::splice_checked`.
    #[inline]
    pub(in crate::paragraphs) fn reuse_whole_rc<'a>(
        keyed: Option<&'a Keyed>,
        last_paragraphs: Option<&'a ParagraphLayout>,
        prev: Option<&'a ParagraphLayout>,
        whole: u64,
        content: &str,
    ) -> Option<&'a Rc<str>> {
        keyed.and_then(|k| k.content.as_ref()).or_else(|| {
            last_paragraphs
                .filter(|o| o.whole == whole)
                .and_then(|o| o.lazy.as_deref())
                .and_then(|pl| pl.content.as_whole_rc())
                .or_else(|| {
                    prev.filter(|p| p.whole == whole)
                        .and_then(|p| p.lazy.as_deref())
                        .and_then(|pl| pl.content.as_whole_rc())
                })
                .filter(|c| ***c == *content)
        })
    }

    #[inline]
    pub(in crate::paragraphs) fn set_metrics(&mut self, width_top2: Top2Width, full_width_top2: Top2Width, exact_int_y: bool) {
        self.width_top2 = width_top2;
        self.full_width_top2 = full_width_top2;
        self.exact_int_y = exact_int_y;
    }

    #[inline]
    pub(in crate::paragraphs) fn set_shifts(&mut self, shifts: ShiftTable) {
        self.shifts = shifts;
    }

    #[inline]
    pub(in crate::paragraphs) fn set_fallback_summary(&mut self, primary_face: Option<super::super::fallback_retain::PrimaryFace>, unclean_shaped: u32) {
        self.primary_face = primary_face;
        self.unclean_shaped = unclean_shaped;
    }

    /// Updates [`Self::recent_narrow_width`] across a pure width-change rebreak to
    /// `min(prev_narrow, prev_max_width, max_width)` over finite positive widths.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(in crate::paragraphs) fn inherit_narrow_width(
        &self,
        prev: &ParagraphLayout,
        bounds: ReuseBounds,
        old_len: usize,
        whole: u64,
        shaped_epoch: u64,
        rebreak: bool,
        rebreak_first: bool,
        max_width: Option<f32>,
        align: Alignment,
        hanging_indent: crate::HangingIndent,
    ) {
        if !rebreak
            || rebreak_first
            || prev.max_width == max_width
            || prev.align != align
            || prev.hanging_indent != hanging_indent
            || prev.whole != whole
            || prev.shaped_epoch.get() != shaped_epoch
            || bounds.byte_delta != 0
            || bounds.tail_start != old_len
            || bounds.head_len.saturating_add(1) < old_len
        {
            return;
        }
        let mut narrow = prev.keyed.as_ref().and_then(|pk| pk.recent_narrow_width.get());
        for w in [prev.max_width, max_width].into_iter().flatten() {
            if w.is_finite() && w > 0.0 {
                narrow = Some(narrow.map_or(w, |cur| cur.min(w)));
            }
        }
        self.recent_narrow_width.set(narrow);
    }

    /// Refreshes the tracked `TextEdit` revision watermark when a cache hit serves an unchanged
    /// layout at a newer revision of the same `(model_id, doc_len, text_hash, preedit)` (e.g.
    /// after `D0 -> D1 -> D0` Backspace/Undo), so a follow-up `D0 -> D2` edit still splices in O(1).
    pub(in crate::paragraphs) fn refresh_hint_rev(&self, content: &str, incoming_shape_key: Option<u64>, hint: EditHint) {
        if self.model_id != Some(hint.model_id)
            || self.doc_len != content.len()
            || self.text_hash != hint.text_hash
            || self.preedit != hint.preedit
            || self.rev.get() == Some(hint.rev)
        {
            return;
        }
        let certified = matches!(
            (hint.certified_shape_key, incoming_shape_key),
            (Some(cert), Some(sk)) if cert == sk
        );
        if certified || fx_hash_bytes(content.as_bytes()) == hint.content_hash() {
            self.rev.set(Some(hint.rev));
        }
    }
}

/// Validates an incoming [`EditHint`] against `content` and `incoming_shape_key`, returning
/// `(hint, certified)` only when either a same-commit `certified_shape_key` matches or live bytes
/// match `hint.content_hash()`, and any `preedit` splice coordinates satisfy checked arithmetic
/// and UTF-8 char boundaries in `content`.
pub(in crate::paragraphs) fn validate_hint(
    hint: Option<EditHint>,
    content: &str,
    incoming_shape_key: Option<u64>,
) -> Option<(EditHint, bool)> {
    let h = hint?;
    let new_bytes = content.as_bytes();
    let new_len = new_bytes.len();
    // Skip full-document re-hashing when this exact `(ptr, len, content_hash)` snapshot was
    // already certified with the matching `shape_key` in this commit; otherwise re-verify live
    // bytes so stale address reuse or out-of-band `pub TextEdit.text` writes never pass.
    let certified = matches!(
        (h.certified_shape_key, incoming_shape_key),
        (Some(cert), Some(sk)) if cert == sk
    );
    if !certified && fx_hash_bytes(new_bytes) != h.content_hash() {
        return None;
    }
    if let Some(dp) = h.preedit {
        let (at, removed, inserted) = (dp.at as usize, dp.removed as usize, dp.inserted as usize);
        let after_inserted = at.checked_add(inserted)?;
        let after_removed = at.checked_add(removed)?;
        let base_len = new_len.checked_sub(inserted)?.checked_add(removed)?;
        if after_inserted > new_len
            || after_removed > base_len
            || !content.is_char_boundary(at)
            || !content.is_char_boundary(after_inserted)
        {
            return None;
        }
    }
    Some((h, certified))
}
