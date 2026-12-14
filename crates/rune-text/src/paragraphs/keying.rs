//! Paragraph boundary keying and prefix/suffix key reuse across edits and streaming appends.

use std::hash::{Hash, Hasher};

use super::types::Top2Width;
use super::*;

/// A paragraph found in a text: its bytes, direction, key and isolated pills, and for a run of
/// waiting lines its height, width and line count.
pub(super) type Found = (usize, usize, Flow, u64, Box<[(u32, u32)]>, Option<(f32, f32, u32)>);

/// What lets lines wait as runs while they're keyed: printable ASCII's measures at the field's
/// width, and whether the lines are an edit's (whose ends are shaped at once, as the caret's
/// window) or a waiting run's keyed again at another width.
#[derive(Clone, Copy)]
pub(super) struct Runs<'a> {
    pub(super) ascii: &'a AsciiLine,
    pub(super) max_width: Option<f32>,
    pub(super) edit: bool,
    pub(super) eager: (usize, usize),
}

/// Hashes layout-affecting spans overlapping `a..b` onto `h`.
pub(super) fn hash_layout_spans(layout_spans: &[Span], a: usize, b: usize, isolates: &[(u32, u32)], disjoint: bool, h: &mut hash::KeyHasher) {
    for s in spans_in(layout_spans, a, b, isolates, disjoint) {
        if s.start < s.end && s.affects_layout() { s.hash_layout(h); }
    }
}

/// Key of a waiting run whose text slice is `words` covering document bytes `a..b`.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_key_words(words: &str, a: usize, b: usize, style_key: u64, flow: Flow, lines: u32, layout_spans: &[Span], disjoint: bool) -> u64 {
    let mut h = hash::KeyHasher::default();
    (words, style_key, flow == Flow::Rtl, lines, "run").hash(&mut h);
    hash_layout_spans(layout_spans, a, b, &[], disjoint, &mut h);
    h.finish()
}

/// Key of a waiting run covering `a..b` of `content` with `lines` lines.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_key(content: &str, a: usize, b: usize, style_key: u64, flow: Flow, lines: u32, layout_spans: &[Span], disjoint: bool) -> u64 {
    run_key_words(&content[a..b], a, b, style_key, flow, lines, layout_spans, disjoint)
}

/// Start byte of the line after one ending at `end` (`\r\n` or `\n`).
pub(super) fn next_line_start(b: &[u8], end: usize) -> usize {
    if b.get(end) == Some(&b'\r') { end + 2 } else { end + 1 }
}

/// `\n` bytes in `s`, counted eight at a time via carry-free MSB-masked SWAR.
pub(super) fn count_newlines(s: &[u8]) -> usize {
    let (chunks, rem) = s.as_chunks::<8>();
    let mut n = 0usize;
    for &c in chunks {
        let xor = u64::from_le_bytes(c) ^ 0x0a0a_0a0a_0a0a_0a0a;
        let eq_lo = (xor & 0x7f7f_7f7f_7f7f_7f7f).wrapping_add(0x7f7f_7f7f_7f7f_7f7f);
        let eq = !(eq_lo | xor | 0x7f7f_7f7f_7f7f_7f7f);
        n += eq.count_ones() as usize;
    }
    n + rem.iter().filter(|&&b| b == b'\n').count()
}

/// Keys the paragraphs of `spec`'s content bytes `a..z` (a paragraph's start to a paragraph's
/// end) onto `found`. A paragraph with no strong character reads the way the one before it
/// does, the first `start_flow`; with `forced`, every paragraph reads that way. With `runs`, more
/// than [`LAZY_MIN`] lines of an edit (or any number of a run keyed again) put the plain ASCII
/// lines that fit on one line, away from the edit's ends, in runs: one record per run, keyed by
/// its bytes, its height the sum of its lines'.
#[allow(clippy::too_many_arguments)]
pub(super) fn key_paragraphs(spec: &TextInput<'_>, layout_spans: &[Span], style_key: u64, disjoint_spans: bool, a: usize, z: usize, start_flow: Flow, forced: Option<Flow>, runs: Option<Runs<'_>>, scan: &mut Option<LineScan>, found: &mut Vec<Found>) {
    // The other width's keying of these bytes, this layout pass, read them already.
    let key = [spec.content.as_ptr().addr(), spec.content.len(), a, z];
    let cache = scan.take_if(|s| runs.is_some() && s.key == key);
    let lines = match (&cache, runs) {
        (Some(c), _) => c.ends.len(),
        (None, Some(_)) => count_newlines(&spec.content.as_bytes()[a..z]) + 1,
        (None, None) => 0,
    };
    let runs = runs.filter(|r| !r.edit || lines > LAZY_MIN || (!spec.wrap_anywhere && r.ascii.narrow(r.max_width)));
    let mut record = (runs.is_some() && cache.is_none()).then(|| LineScan { key, ends: Vec::with_capacity(lines), flags: Vec::with_capacity(lines) });
    let mut split = spec.content[a..z].split('\n');
    // The run being gathered: its first byte, last byte, height, width, lines and last flow.
    let mut run: Option<(usize, usize, f32, f32, u32, Flow)> = None;
    let close = |run: &mut Option<(usize, usize, f32, f32, u32, Flow)>, found: &mut Vec<Found>| {
        if let Some((a, b, height, w, n, flow)) = run.take() {
            let key = run_key(spec.content, a, b, style_key, flow, n, layout_spans, disjoint_spans);
            found.push((a, b, flow, key, Box::default(), Some((height, w, n))));
        }
    };
    let mut span_cursor = if disjoint_spans && !layout_spans.is_empty() {
        layout_spans.partition_point(|s| (s.end as usize) <= a)
    } else {
        0
    };
    let mut start = a;
    for j in 0.. {
        let (raw, known) = match &cache {
            Some(c) if j < c.ends.len() => (&spec.content[start..a + c.ends[j] as usize], Some(c.flags[j])),
            Some(_) => break,
            None => match split.next() {
                Some(words) => (words, None),
                None => break,
            },
        };
        let raw_len = raw.len();
        let words = if start + raw_len < z { raw.strip_suffix('\r').unwrap_or(raw) } else { raw };
        let (a, b, k) = (start, start + words.len(), found.len());
        start += raw_len + 1;
        let last_flow = run.map(|r| r.5).or_else(|| found.last().map(|f| f.2)).unwrap_or(start_flow);
        if let Some(r) = runs {
            // A measure of the narrowest width is never shown: none of its lines needs shaping.
            let near = r.edit && !(!spec.wrap_anywhere && r.ascii.narrow(r.max_width)) && (j < r.eager.0 || j + r.eager.1 >= lines);
            let has_span = if layout_spans.is_empty() {
                false
            } else if disjoint_spans {
                while span_cursor < layout_spans.len() && (layout_spans[span_cursor].end as usize) <= a {
                    span_cursor += 1;
                }
                layout_spans.get(span_cursor).is_some_and(|s| (s.start as usize) < b && a < s.end as usize)
            } else {
                layout_spans.iter().any(|s| (s.start as usize) < b && a < s.end as usize)
            };
            let floor = run.map_or(0.0, |r| r.3);
            let printable = known.map(|f| f & PRINTABLE != 0);
            // Printable ASCII: its letters are its only strong characters, all left to right.
            let letter = || known.map_or_else(|| words.bytes().any(|b| b.is_ascii_alphabetic()), |f| f & LETTER != 0);
            let flow = forced.or_else(|| letter().then_some(Flow::Ltr)).unwrap_or(last_flow);
            let fits = if near || has_span || words.is_empty() || printable == Some(false) || (spec.by_line && flow == Flow::Rtl) {
                None
            } else if !spec.wrap_anywhere && r.ascii.narrow(r.max_width) {
                spec.hanging_indent.is_none().then(|| r.ascii.narrowest(words, floor)).flatten()
            } else {
                r.ascii.one_line(words, r.max_width, floor, printable == Some(true))
            };
            if let Some(rec) = &mut record {
                let shown = fits.is_some() || (!words.is_empty() && lazy::printable(words.as_bytes()));
                rec.ends.push((start - 1 - key[2]) as u32);
                rec.flags.push(if shown { PRINTABLE | if letter() { LETTER } else { 0 } } else { 0 });
            }
            if let Some((height, w)) = fits {
                match &mut run {
                    Some(run) => { run.1 = b; run.2 += height; run.3 = run.3.max(w); run.4 += 1; run.5 = flow; }
                    None => run = Some((a, b, height, w, 1, flow)),
                }
                // A run holds at most RUN_LINES: an edit inside one keys only its run again.
                if run.is_some_and(|r| r.4 as usize >= RUN_LINES) {
                    close(&mut run, found);
                }
                continue;
            }
            close(&mut run, found);
        }
        let isolates: Box<[(u32, u32)]> = spec.pills.iter().filter(|p| inside(p, a, b)).map(|p| (p.start - a as u32, p.end - a as u32)).collect();
        let flow = forced.or_else(|| flow_of(words, &isolates)).unwrap_or(last_flow);
        let blk = spec.blocks.get(k).copied().unwrap_or(Block::Paragraph);
        let mut h = hash::KeyHasher::default();
        (words, style_key, flow == Flow::Rtl, blk).hash(&mut h);
        if blk == Block::Code && !spec.code_block.is_default() {
            let digits = if spec.code_block.line_numbers { crate::code_run_digits(spec.blocks, k) } else { 0 };
            (spec.code_block.pad_x_bits(), spec.code_block.line_numbers, digits).hash(&mut h);
        }
        hash_layout_spans(layout_spans, a, b, &isolates, disjoint_spans, &mut h);
        for p in pills_in(spec.pills, a, b, &isolates) {
            hash::hash_pill_layout(&p, &mut h);
        }
        for sb in span_boxes_in(spec.span_boxes, a, b, &isolates) {
            if sb.style.has_padding() {
                (sb.start, sb.end, sb.style.pad_left().to_bits(), sb.style.pad_right().to_bits()).hash(&mut h);
            }
        }
        for r in no_wrap_ranges_in(spec.no_wrap_ranges, a, b, &isolates) {
            (0x6e6f_7772_6170_0001u64, r.0, r.1).hash(&mut h);
        }
        for ss in span_styles_in(spec.span_styles, a, b, &isolates) {
            (0x7370_616e_7374_7901u64, ss).hash(&mut h);
        }
        if !spec.line_widgets.is_empty() {
            let next_a = if start <= z { Some(start) } else { None };
            for w in spec.line_widgets {
                let at = w.at as usize;
                let in_para = at >= a && next_a.map_or(at <= b, |na| at < na);
                if in_para {
                    (0x6c69_6e65_7769_6467u64, at.min(b) - a, w.height.to_bits()).hash(&mut h);
                }
            }
        }
        found.push((a, b, flow, h.finish(), isolates, None));
    }
    close(&mut run, found);
    *scan = record.or(cache);
}

/// A line of a [`LineScan`] is printable ASCII (not empty), and holds a letter.
const PRINTABLE: u8 = 1;
const LETTER: u8 = 2;

/// A text's lines between two of its bytes as one width's keying read them (`key_paragraphs`):
/// where each ends and what it holds, so the other width's keying of a long paste, in the same
/// layout pass, reads these instead of the bytes. `key` is the text's address and length and the
/// two bytes; `TextSystem::forget_diff` drops it when a pass begins.
pub(crate) struct LineScan {
    key: [usize; 4],
    ends: Vec<u32>,
    flags: Vec<u8>,
}

/// Fast 64-bit FxHash matching `rune_edit::secure::fx_hash_bytes` to verify document identity
/// across `LastEdit` splice hints without retaining a duplicate `Rc<str>` copy.
#[inline]
pub(super) fn fx_hash_bytes(bytes: &[u8]) -> u64 {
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
pub(super) struct EditSplice {
    pub(super) prev_rev: u64,
    pub(super) new_rev: u64,
    pub(super) prev_hash: u64,
    pub(super) new_hash: u64,
    pub(super) at: u32,
    pub(super) removed: u32,
    pub(super) inserted: u32,
}

/// Model identity, revision, content hash, and optional single-range splice hint registered for a
/// direct-display `TextEdit` buffer `(ptr, len)` just before layout.
#[derive(Clone, Copy)]
pub(super) struct EditHint {
    ptr: usize,
    len: usize,
    pub(super) model_id: u64,
    pub(super) rev: u64,
    pub(super) text_hash: u64,
    /// Optional `TextInput::shape_key` bound to this exact certified `(ptr, len, text_hash)`
    /// snapshot in the same commit; when matched, `reuse_bounds` skips re-hashing `content`.
    pub(super) certified_shape_key: Option<u64>,
    pub(super) last_edit: Option<EditSplice>,
}

const EDIT_HINT_SLOTS: usize = 4;

thread_local! {
    static EDIT_HINTS: std::cell::RefCell<([Option<EditHint>; EDIT_HINT_SLOTS], usize)> =
        const { std::cell::RefCell::new(([None; EDIT_HINT_SLOTS], 0)) };
}

pub(super) fn note_edit_hint(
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
    EDIT_HINTS
        .try_with(|cell| {
            let Ok(mut state) = cell.try_borrow_mut() else {
                return;
            };
            if let Some(slot) = state.0.iter_mut().find(|s| s.is_some_and(|h| h.ptr == ptr)) {
                *slot = Some(hint);
                return;
            }
            let idx = state.1 % EDIT_HINT_SLOTS;
            state.0[idx] = Some(hint);
            state.1 = (idx + 1) % EDIT_HINT_SLOTS;
        })
        .ok();
}

pub(super) fn certify_edit_hint_shape(ptr: usize, len: usize, text_hash: u64, shape_key: u64) {
    EDIT_HINTS
        .try_with(|cell| {
            let Ok(mut state) = cell.try_borrow_mut() else {
                return;
            };
            if let Some(slot) = state
                .0
                .iter_mut()
                .flatten()
                .find(|h| h.ptr == ptr && h.len == len && h.text_hash == text_hash)
            {
                slot.certified_shape_key = Some(shape_key);
            }
        })
        .ok();
}

pub(super) fn clear_edit_hints() {
    EDIT_HINTS
        .try_with(|cell| {
            if let Ok(mut state) = cell.try_borrow_mut() {
                state.0 = [None; EDIT_HINT_SLOTS];
                state.1 = 0;
            }
        })
        .ok();
}

pub(super) fn lookup_edit_hint(content: &str) -> Option<EditHint> {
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
/// `(model_id, rev, text_hash)` without copying `content` into an `Rc<str>`; non-editor callers
/// retain `content` for `common_start`/`common_end` fallback diffs.
#[derive(Clone)]
pub(crate) struct Keyed {
    pub(super) content: Option<Rc<str>>,
    pub(super) model_id: Option<u64>,
    pub(super) rev: std::cell::Cell<Option<u64>>,
    pub(super) text_hash: u64,
    pub(super) doc_len: usize,
    pub(super) spans: Option<Rc<[Span]>>,
    pub(super) disjoint_spans: bool,
    pub(super) style_key: u64,
    pub(super) start_flow: Flow,
    pub(super) width_top2: Top2Width,
    pub(super) full_width_top2: Top2Width,
    /// True when every paragraph boundary `y` is an exact integer below `2^24`, so
    /// `f64::from(ps[k].y)` matches the cumulative `f64` sum of `ps[..k]` bit-for-bit.
    pub(super) exact_int_y: bool,
    pub(super) primary_face: Option<fallback_retain::PrimaryFace>,
    pub(super) unclean_shaped: u32,
    pub(super) cost_units: std::cell::Cell<u32>,
}

impl Keyed {
    /// Builds [`Keyed`] for a layout pass, skipping the full-document `Rc<str>` copy whenever a
    /// `TextEdit` `(model_id, rev, text_hash)` hint is known, and sharing `content` / `spans`
    /// with `last` when equal.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        last: Option<&ParagraphLayout>,
        content: &str,
        hint: Option<EditHint>,
        layout_spans: &[Span],
        disjoint_spans: bool,
        style_key: u64,
        start_flow: Flow,
        width_top2: Top2Width,
        full_width_top2: Top2Width,
        exact_int_y: bool,
    ) -> Self {
        let last_keyed = last.and_then(|l| l.keyed.as_ref());
        let (model_id, rev, text_hash, content_rc) = match hint {
            Some(h) => (Some(h.model_id), Some(h.rev), h.text_hash, None),
            None => (
                None,
                None,
                0,
                Some(
                    last_keyed
                        .and_then(|k| k.content.as_ref())
                        .filter(|c| ***c == *content)
                        .cloned()
                        .unwrap_or_else(|| Rc::from(content)),
                ),
            ),
        };
        let spans = (!layout_spans.is_empty()).then(|| {
            last_keyed
                .and_then(|k| k.spans.as_ref())
                .filter(|s| s.as_ref() == layout_spans)
                .cloned()
                .unwrap_or_else(|| Rc::from(layout_spans))
        });
        Self {
            content: content_rc,
            model_id,
            rev: std::cell::Cell::new(rev),
            text_hash,
            doc_len: content.len(),
            spans,
            disjoint_spans,
            style_key,
            start_flow,
            width_top2,
            full_width_top2,
            exact_int_y,
            primary_face: None,
            unclean_shaped: 0,
            cost_units: std::cell::Cell::new(0),
        }
    }

    #[inline]
    pub(super) fn set_metrics(&mut self, width_top2: Top2Width, full_width_top2: Top2Width, exact_int_y: bool) {
        self.width_top2 = width_top2;
        self.full_width_top2 = full_width_top2;
        self.exact_int_y = exact_int_y;
    }

    #[inline]
    pub(super) fn set_fallback_summary(&mut self, primary_face: Option<fallback_retain::PrimaryFace>, unclean_shaped: u32) {
        self.primary_face = primary_face;
        self.unclean_shaped = unclean_shaped;
    }

    /// Refreshes the tracked `TextEdit` revision watermark when a cache hit serves an unchanged
    /// layout at a newer revision of the same `(model_id, doc_len, text_hash)` (e.g. after
    /// `D0 -> D1 -> D0` Backspace/Undo), so a follow-up `D0 -> D2` edit still splices in O(1).
    pub(super) fn refresh_hint_rev(&self, content: &str, incoming_shape_key: Option<u64>, hint: EditHint) {
        if self.model_id != Some(hint.model_id)
            || self.doc_len != content.len()
            || self.text_hash != hint.text_hash
            || self.rev.get() == Some(hint.rev)
        {
            return;
        }
        let certified = matches!(
            (hint.certified_shape_key, incoming_shape_key),
            (Some(cert), Some(sk)) if cert == sk
        );
        if certified || fx_hash_bytes(content.as_bytes()) == hint.text_hash {
            self.rev.set(Some(hint.rev));
        }
    }
}

/// Stack-inline splice bounds of `prev.paragraphs` kept whole before (`..head_len`) and after
/// (`tail_start..`, shifted by `byte_delta`) an edit, with the flow entering the tail.
#[derive(Clone, Copy)]
pub(super) struct ReuseBounds {
    pub(super) head_len: usize,
    pub(super) tail_start: usize,
    pub(super) byte_delta: isize,
    pub(super) entering: Flow,
    /// True when the retained prefix and suffix bytes were already proven equal to `prev`'s
    /// content, either via a same-commit `certified_shape_key == incoming_shape_key` match or via
    /// direct byte comparison against `LazyContent` (`common_prefix_suffix` / `eq_str`).
    pub(super) certified: bool,
}

fn diff_cached(old: &[u8], new: &[u8], last: &mut Option<([usize; 4], usize, usize)>) -> (usize, usize) {
    let texts = [old.as_ptr().addr(), old.len(), new.as_ptr().addr(), new.len()];
    match *last {
        Some((t, p, s)) if t == texts => (p, s),
        _ => {
            let prefix = common_start(old, new);
            let suffix = common_end(old, new);
            *last = Some((texts, prefix, suffix));
            (prefix, suffix)
        }
    }
}

/// Computes [`ReuseBounds`] for `prev`'s paragraphs that `content` keeps byte for byte (newline
/// and layout spans included), requiring verified `(model_id, prev_rev, prev_hash, new_hash)` and
/// UTF-8 char-boundary checks before trusting `LastEdit` splice bounds, and falling back to
/// direct `LazyContent` byte comparison (for unhinted display/IME transitions, revision jumps, or
/// exact rebreaks), `common_start`/`common_end` against `keyed.content`, or full re-key on any
/// mismatch.
#[allow(clippy::too_many_arguments)]
pub(super) fn reuse_bounds(
    prev: &ParagraphLayout,
    content: &str,
    hint: Option<EditHint>,
    lazy_content: Option<&lazy::LazyContent>,
    rebreak_any: bool,
    incoming_shape_key: Option<u64>,
    layout_spans: &[Span],
    layout_disjoint: bool,
    style_key: u64,
    start_flow: Flow,
    last: &mut Option<([usize; 4], usize, usize)>,
) -> Option<ReuseBounds> {
    let keyed = prev.keyed.as_ref().filter(|k| k.style_key == style_key && k.start_flow == start_flow)?;
    let old_len = keyed.doc_len;
    let new_bytes = content.as_bytes();
    let new_len = new_bytes.len();
    let old_spans = keyed.spans.as_deref().unwrap_or(&[]);

    // Validate any incoming `EditHint` once so fast/fallback paths never hash `new_bytes` twice.
    let valid_hint = (|| -> Option<(EditHint, bool)> {
        let h = hint?;
        // Skip full-document re-hashing when this exact `(ptr, len, text_hash)` snapshot was
        // already certified with the matching `shape_key` in this commit; otherwise re-verify live
        // bytes so stale address reuse or out-of-band `pub TextEdit.text` writes never pass.
        let certified = matches!(
            (h.certified_shape_key, incoming_shape_key),
            (Some(cert), Some(sk)) if cert == sk
        );
        if !certified && fx_hash_bytes(new_bytes) != h.text_hash {
            return None;
        }
        Some((h, certified))
    })();

    let verified_hint = valid_hint.and_then(|(h, certified)| {
        let (prev_model, prev_rev) = (keyed.model_id?, keyed.rev.get()?);
        (prev_model == h.model_id).then_some((prev_rev, h, certified))
    });

    let hint_diff = verified_hint.and_then(|(prev_rev, h, certified)| -> Option<(usize, usize, bool)> {
        if h.rev == prev_rev && keyed.text_hash == h.text_hash && old_len == new_len {
            return Some((old_len, old_len, certified));
        }
        let ed = h.last_edit?;
        if ed.prev_rev != prev_rev
            || ed.new_rev != h.rev
            || ed.prev_hash != keyed.text_hash
            || ed.new_hash != h.text_hash
        {
            return None;
        }
        let (at, removed, inserted) = (ed.at as usize, ed.removed as usize, ed.inserted as usize);
        let after_removed = at.checked_add(removed)?;
        let after_inserted = at.checked_add(inserted)?;
        if after_removed > old_len
            || after_inserted > new_len
            || old_len - removed + inserted != new_len
            || !content.is_char_boundary(at)
            || !content.is_char_boundary(after_inserted)
        {
            return None;
        }
        Some((at, old_len - after_removed, certified))
    });

    let can_diff_lazy = match hint {
        None => true,
        Some(_) => {
            verified_hint.is_some_and(|(prev_rev, h, _)| h.rev != prev_rev)
                || (keyed.model_id.is_none() && valid_hint.is_some())
        }
    };

    let (raw_prefix, raw_suffix, certified) = if let Some((p, s, c)) = hint_diff {
        (p, s, c)
    } else if can_diff_lazy
        && let Some(lazy_old) = lazy_content
        && lazy_old.len() == old_len
    {
        let (p, s) = lazy_old.common_prefix_suffix(new_bytes);
        (p, s, true)
    } else if let Some(old) = keyed.content.as_deref() {
        let (p, s) = diff_cached(old.as_bytes(), new_bytes, last);
        (p, s, false)
    } else if rebreak_any
        && let Some(lazy_old) = lazy_content
        && lazy_old.len() == old_len
        && old_len == new_len
        && hint.is_none_or(|h| h.text_hash == keyed.text_hash)
        && lazy_old.eq_str(content)
    {
        (old_len, old_len, true)
    } else {
        return None;
    };

    let (mut prefix, suffix) = bound_by_spans(
        old_spans,
        keyed.disjoint_spans,
        old_len,
        layout_spans,
        layout_disjoint,
        new_len,
        raw_prefix,
        raw_suffix,
    );
    let mut suffix = suffix.min(old_len.min(new_len) - prefix);
    while prefix > 0 && !content.is_char_boundary(prefix) {
        prefix -= 1;
    }
    while suffix > 0 && !content.is_char_boundary(new_len - suffix) {
        suffix -= 1;
    }
    let ps = &prev.paragraphs;
    // Before the edit: paragraph `i` ends before `prefix` iff its following line starts at `<= prefix`.
    // `ps[i + 1].start_byte()` equals `next_line_start(old, ps[i].end_byte())` without reading `old`.
    let h = {
        let mut lo = 0usize;
        let mut hi = ps.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let after_mid = ps.get(mid + 1).map_or(old_len + 1, |q| q.start_byte());
            if after_mid <= prefix {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    };
    let t = ps.partition_point(|p| p.start_byte() + suffix <= old_len);
    let byte_delta = isize::try_from(new_len).ok()?.checked_sub(isize::try_from(old_len).ok()?)?;
    let at = if h > 0 {
        let prev_end = ps[h - 1].end_byte();
        let next_start = ps.get(h).map_or(old_len + 1, |q| q.start_byte());
        if prev_end >= new_len
            || next_start > new_len
            || !content.is_char_boundary(prev_end)
            || !content.is_char_boundary(next_start)
            || next_line_start(new_bytes, prev_end) != next_start
        {
            return None;
        }
        next_start
    } else {
        0
    };
    let dirty_end = if t < ps.len() {
        let t_new = usize::try_from(isize::try_from(ps[t].start_byte()).ok()?.checked_add(byte_delta)?).ok()?;
        let t_end_new = usize::try_from(isize::try_from(ps[t].end_byte()).ok()?.checked_add(byte_delta)?).ok()?;
        if t_new < 1
            || t_new > new_len
            || t_end_new > new_len
            || new_bytes[t_new - 1] != b'\n'
            || !content.is_char_boundary(t_new)
            || !content.is_char_boundary(t_end_new)
        {
            return None;
        }
        let sep = if t_new >= 2 && new_bytes.get(t_new - 2) == Some(&b'\r') { 2 } else { 1 };
        t_new.checked_sub(sep)?
    } else {
        new_len
    };
    if dirty_end < at || !content.is_char_boundary(at) || !content.is_char_boundary(dirty_end) {
        return None;
    }
    if let Some(lazy_old) = lazy_content.or_else(|| prev.lazy.as_deref().map(|l| &l.content)) {
        let ok = if certified {
            lazy_old.boundary_windows_match(old_len, prefix, old_len - suffix, new_bytes)
        } else {
            lazy_old.len() == old_len
                && lazy_old.bytes_eq(0..prefix, &new_bytes[..prefix])
                && lazy_old.bytes_eq(old_len - suffix..old_len, &new_bytes[new_len - suffix..new_len])
        };
        if !ok {
            return None;
        }
    }
    Some(ReuseBounds {
        head_len: h,
        tail_start: t,
        byte_delta,
        entering: t.checked_sub(1).map_or(start_flow, |i| ps[i].flow()),
        certified,
    })
}

/// Narrows `prefix` and `suffix` so every paragraph strictly inside `..prefix` or
/// `len - suffix..` sees the exact same sequence of layout spans in `old_spans` and `new_spans`.
#[allow(clippy::too_many_arguments)]
fn bound_by_spans(
    old_spans: &[Span],
    old_disjoint: bool,
    old_len: usize,
    new_spans: &[Span],
    new_disjoint: bool,
    new_len: usize,
    mut prefix: usize,
    mut suffix: usize,
) -> (usize, usize) {
    if old_spans.is_empty() && new_spans.is_empty() {
        return (prefix, suffix);
    }
    let lo = old_spans.iter().zip(new_spans).take_while(|(a, b)| {
        a.start == b.start && a.end == b.end && a.layout_attr_key() == b.layout_attr_key()
    }).count();
    let hi = old_spans[lo..].iter().rev().zip(new_spans[lo..].iter().rev()).take_while(|(a, b)| {
        old_len.checked_sub(a.start as usize).zip(new_len.checked_sub(b.start as usize)).is_some_and(|(os, ns)| os == ns)
            && old_len.checked_sub(a.end as usize).zip(new_len.checked_sub(b.end as usize)).is_some_and(|(oe, ne)| oe == ne)
            && a.layout_attr_key() == b.layout_attr_key()
    }).count();
    let old_rem = old_spans.len() - hi;
    let new_rem = new_spans.len() - hi;
    let shifted = old_len != new_len;
    let min_start = |spans: &[Span], disjoint: bool| -> Option<usize> {
        if disjoint {
            spans.first().map(|s| s.start as usize)
        } else {
            spans.iter().map(|s| s.start as usize).min()
        }
    };
    let max_end = |spans: &[Span], disjoint: bool| -> Option<usize> {
        if disjoint {
            spans.last().map(|s| s.end as usize)
        } else {
            spans.iter().map(|s| s.end as usize).max()
        }
    };
    // When the length changed, suffix-aligned spans shifted relative to the start (invalidating
    // prefix reuse where they reach) and prefix-aligned spans did not shift (invalidating suffix
    // reuse where they reach); when the length is unchanged, only the unmatched middle differs.
    let (old_pref, new_pref) = if shifted {
        (&old_spans[lo..], &new_spans[lo..])
    } else {
        (&old_spans[lo..old_rem], &new_spans[lo..new_rem])
    };
    if let Some(s) = min_start(old_pref, old_disjoint) {
        prefix = prefix.min(s);
    }
    if let Some(s) = min_start(new_pref, new_disjoint) {
        prefix = prefix.min(s);
    }
    let (old_suf, new_suf) = if shifted {
        (&old_spans[..old_rem], &new_spans[..new_rem])
    } else {
        (&old_spans[lo..old_rem], &new_spans[lo..new_rem])
    };
    if let Some(e) = max_end(old_suf, old_disjoint) {
        suffix = suffix.min(old_len.saturating_sub(e));
    }
    if let Some(e) = max_end(new_suf, new_disjoint) {
        suffix = suffix.min(new_len.saturating_sub(e));
    }
    (prefix, suffix)
}

/// How many bytes two texts share from their start: compared 4 KB at a time (one memcmp each;
/// a 1.7 MB paste in a few dozen), then byte by byte inside the first block that differs.
pub fn common_start(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut at = 0;
    while at + 4096 <= n && a[at..at + 4096] == b[at..at + 4096] { at += 4096; }
    at + a[at..n].iter().zip(&b[at..n]).take_while(|(x, y)| x == y).count()
}

/// How many bytes two texts share at their end, as `common_start` counts.
pub fn common_end(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut at = 0;
    while at + 4096 <= n && a[a.len() - at - 4096..a.len() - at] == b[b.len() - at - 4096..b.len() - at] { at += 4096; }
    at + a[..a.len() - at].iter().rev().zip(b[..b.len() - at].iter().rev()).take(n - at).take_while(|(x, y)| x == y).count()
}

/// A paragraph's direction: its first strong character's outside its pills, or None with none.
pub(super) fn flow_of(words: &str, isolates: &[(u32, u32)]) -> Option<Flow> {
    let mut at = 0;
    for &(a, b) in isolates.iter().chain([&(words.len() as u32, words.len() as u32)]) {
        if let Some(d) = words.get(at..a as usize).and_then(Direction::of) {
            return Some(if d == Direction::Rtl { Flow::Rtl } else { Flow::Ltr });
        }
        at = at.max(b as usize);
    }
    None
}

/// `words` with each isolated pill's label between FSI and PDI.
pub(super) fn with_isolates(words: &str, isolates: &[(u32, u32)]) -> String {
    let mut out = String::with_capacity(words.len() + 2 * ISOLATE * isolates.len());
    let mut at = 0;
    for &(a, b) in isolates {
        out.push_str(&words[at..a as usize]);
        out.push('\u{2068}');
        out.push_str(&words[a as usize..b as usize]);
        out.push('\u{2069}');
        at = b as usize;
    }
    out.push_str(&words[at..]);
    out
}
