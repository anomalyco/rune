//! Rich-copy metadata and display-to-model range mapping for demoted read-only `text_input`s.

use std::ops::Range;

use super::{TextSpec, wipe_string};

/// Rich-copy metadata kept on a demoted read-only `text_input` so selection copy preserves
/// display-transformed model bytes, pre-evaluated `El::pill_copy_text` payloads (retaining no
/// closures at rest), and rich HTML markup.
#[derive(Clone)]
#[doc(hidden)] pub struct RichCopySpec {
    pub edit: crate::edit::TextEdit,
    #[doc(hidden)] pub pill_replacements: Vec<(usize, usize, String)>,
    /// Sorted, disjoint byte ranges in `TextSpec::content` (pre-`apply_case`) of bidi isolate
    /// marks inserted by `TextSpec::apply_isolates` (absent from `edit`'s display text).
    #[doc(hidden)] pub isolate_marks: Vec<(u32, u32)>,
}

impl RichCopySpec {
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        let mut bytes = self
            .edit
            .text
            .capacity()
            .saturating_add(
                self.pill_replacements
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(usize, usize, String)>()),
            )
            .saturating_add(
                self.isolate_marks
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(u32, u32)>()),
            );
        for (_, _, s) in &self.pill_replacements {
            bytes = bytes.saturating_add(s.capacity());
        }
        bytes
    }
}

/// Wipes the copied model text and pre-evaluated pill strings owned by a `RichCopySpec`.
#[doc(hidden)] pub fn wipe_rich_copy_spec(spec: &mut RichCopySpec) {
    wipe_string(&mut spec.edit.text);
    for (_, _, rep) in &mut spec.pill_replacements {
        wipe_string(rep);
    }
    spec.pill_replacements.clear();
    spec.isolate_marks.clear();
}

/// Subtracts sorted byte ranges of `apply_isolates` marks strictly before `d`, mapping pre-case
/// `TextSpec::content` byte offsets back to `TextEdit` display byte offsets.
fn strip_inserted_offset(d: usize, inserted: &[(u32, u32)]) -> usize {
    let mut removed = 0usize;
    let mut prev_end = 0usize;
    for &(ia, ib) in inserted {
        let (ia, ib) = ((ia as usize).max(prev_end), ib as usize);
        if ia >= d {
            break;
        }
        if ib > ia {
            let end = ib.min(d);
            removed += end - ia;
            prev_end = end;
        }
    }
    d.saturating_sub(removed)
}

/// Appends model byte range `range` of `rich` as plain text into `out` up to `max_bytes` total
/// bytes on a UTF-8 character boundary, substituting each wholly contained pre-evaluated pill
/// payload. Returns `true` when output was truncated.
fn push_rich_copy_plain_capped(
    out: &mut String,
    rich: &RichCopySpec,
    range: Range<usize>,
    max_bytes: usize,
) -> bool {
    let text = rich.edit.text.as_str();
    let len = text.len();
    let a = text.floor_char_boundary(range.start.min(len));
    let b = text.floor_char_boundary(range.end.min(len));
    if b <= a {
        return false;
    }
    if rich.pill_replacements.is_empty() {
        return super::ranges::push_str_capped(out, &text[a..b], max_bytes);
    }
    let mut at = a;
    for (pa, pb, rep) in &rich.pill_replacements {
        let (pa, pb) = (*pa, *pb);
        if pb <= a {
            continue;
        }
        if pa >= b {
            break;
        }
        if pa < at || pb > b {
            continue;
        }
        if super::ranges::push_str_capped(out, &text[at..pa], max_bytes)
            || super::ranges::push_str_capped(out, rep, max_bytes)
        {
            return true;
        }
        at = pb;
    }
    at < b && super::ranges::push_str_capped(out, &text[at..b], max_bytes)
}

/// Resolves pre-case byte bounds `(pa, pb)` and the matching `uncopied` table for `start..end`.
fn pre_case_bounds(
    spec: &TextSpec,
    start: usize,
    end: usize,
) -> Option<(usize, usize, &[(u32, u32)])> {
    let len = spec.content_str().len();
    let (a, b) = (start.min(len), end.min(len));
    if b <= a {
        return Some((0, 0, &[]));
    }
    if let Some(src) = &spec.cold.source {
        let (sa, sb) = src.source_range(a as u32, b as u32)?;
        let uncopied = if !spec.cold.source_uncopied.is_empty() {
            spec.cold.source_uncopied.as_slice()
        } else {
            spec.cold.uncopied.as_slice()
        };
        Some((sa as usize, sb as usize, uncopied))
    } else {
        Some((a, b, spec.cold.uncopied.as_slice()))
    }
}

/// Splits `da..db` (in `TextEdit` display space) around authored `uncopied` exclusions (ignoring
/// `apply_isolates` marks, which collapse to empty ranges under `strip_inserted_offset`).
fn display_segments_excluding_authored(
    da: usize,
    db: usize,
    uncopied: &[(u32, u32)],
    isolate_marks: &[(u32, u32)],
) -> Vec<Range<usize>> {
    if db <= da {
        return Vec::new();
    }
    let mut cuts: Vec<(usize, usize)> = Vec::new();
    for &(ua, ub) in uncopied {
        let ea = strip_inserted_offset(ua as usize, isolate_marks);
        let eb = strip_inserted_offset(ub as usize, isolate_marks);
        if eb > ea && eb > da && ea < db {
            cuts.push((ea.max(da), eb.min(db)));
        }
    }
    if cuts.is_empty() {
        return vec![da..db];
    }
    rune_core::sort::small_sort_unstable_by(&mut cuts, |a, b| a < b);
    let mut segs = Vec::with_capacity(cuts.len() + 1);
    let mut at = da;
    for (ca, cb) in cuts {
        if cb <= at {
            continue;
        }
        if ca > at {
            segs.push(at..ca);
        }
        at = cb;
    }
    if at < db {
        segs.push(at..db);
    }
    segs
}

impl TextSpec {
    /// Copies `start..end` of a demoted rich `text_input` as plain text, excluding authored
    /// `El::uncopied` bytes while preserving isolate-mark alignment, `DisplayMap` transforms, and
    /// pre-evaluated pill copy payloads.
    #[doc(hidden)] pub fn copy_edit_plain(&self, start: usize, end: usize) -> Option<String> {
        self.copy_edit_plain_capped(start, end, usize::MAX).map(|(s, _)| s)
    }

    pub(super) fn copy_edit_plain_capped(
        &self,
        start: usize,
        end: usize,
        max_bytes: usize,
    ) -> Option<(String, bool)> {
        if self.redacted {
            return None;
        }
        let rich = self.cold.copy_edit.as_deref()?;
        let (pa, pb, uncopied) = pre_case_bounds(self, start, end)?;
        let da = strip_inserted_offset(pa, &rich.isolate_marks);
        let db = strip_inserted_offset(pb, &rich.isolate_marks);
        let segs = display_segments_excluding_authored(da, db, uncopied, &rich.isolate_marks);
        if segs.is_empty() {
            return Some((String::new(), false));
        }
        let dm = rich.edit.display_map_cow();
        let mut out = String::with_capacity(db.saturating_sub(da).min(max_bytes));
        let mut prev_mb = 0usize;
        for seg in segs {
            let ma = dm.display_to_model_start(seg.start).max(prev_mb);
            let mb = dm.display_to_model(seg.end).max(ma);
            prev_mb = mb;
            if push_rich_copy_plain_capped(&mut out, rich, ma..mb, max_bytes) {
                return Some((out, true));
            }
        }
        Some((out, false))
    }

    /// Maps display byte range `start..end` onto a single contiguous model byte range of
    /// `self.cold.copy_edit` for rich HTML export. Returns `None` when an interior authored
    /// `El::uncopied` range splits the slice so `copy_html` falls back to inline segment HTML.
    #[doc(hidden)] pub fn copy_edit_model_range(
        &self,
        start: usize,
        end: usize,
    ) -> Option<(&RichCopySpec, Range<usize>)> {
        if self.redacted {
            return None;
        }
        let rich = self.cold.copy_edit.as_deref()?;
        let (pa, pb, uncopied) = pre_case_bounds(self, start, end)?;
        let da = strip_inserted_offset(pa, &rich.isolate_marks);
        let db = strip_inserted_offset(pb, &rich.isolate_marks);
        let segs = display_segments_excluding_authored(da, db, uncopied, &rich.isolate_marks);
        match segs.as_slice() {
            [] => Some((rich, 0..0)),
            [seg] => {
                let dm = rich.edit.display_map_cow();
                let ma = dm.display_to_model_start(seg.start);
                let mb = dm.display_to_model(seg.end).max(ma);
                Some((rich, ma..mb))
            }
            _ => None,
        }
    }
}
