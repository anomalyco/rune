//! `El::dir_by_paragraph`: each paragraph of a text in the direction of its own words, as CSS's
//! `unicode-bidi: plaintext` lays a block's paragraphs out.
use std::cell::{Cell, RefCell};

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};

use super::*;

impl El {
    /// Lays out each newline-ended line as its own `Layout`, reusing
    /// unchanged lines across commits (shaping only changed lines; per-commit keying reuses
    /// unchanged prefix and suffix keys even when layout spans are present, and long
    /// plain/colour-only ASCII interiors in a
    /// start-aligned, LTR, fixed-pitch monospace face wait as runs even when other lines carry
    /// layout spans; if the monospace slot resolves to a proportional fallback—such as on a host
    /// with no monospace font installed and none bundled—lines shape eagerly instead) while staying
    /// one selectable text element in its own direction.
    ///
    /// Works on both wrapped and unwrapped (`El::nowrap`) multi-line text. Silently falls back to a
    /// single layout when the text is truncated or line-clamped, is live (`El::live` /
    /// `El::advance_in`), is redacted, is multi-column, is a single-line input, or is a shared-run
    /// cell (multi-line inputs already lay out by paragraph); a text flight landing on a `by_line`
    /// node is dropped so the text appears in place without flying.
    pub fn by_line(mut self) -> El {
        if let Some(t) = self.text.as_mut() {
            t.by_line = true;
        }
        self
    }

    /// Overrides viewport-bounded background shaping and off-screen paragraph eviction for a
    /// clipped multi-line [`text_input`].
    ///
    /// Defaults to `None`, which automatically enables viewport-bounded shaping (one viewport
    /// margin) and continuous off-screen eviction once the displayed text reaches 64 KiB, keeping
    /// the caret, all selections, active IME composition, and text highlights pinned. Pass `true`
    /// to enable it on smaller inputs, or `false` to drain and retain the entire document.
    pub fn viewport_text_fill(mut self, enabled: impl Into<Option<bool>>) -> El {
        if let Some(inp) = self
            .cold
            .get_mut_if_some()
            .and_then(|c| c.input.as_deref_mut())
        {
            inp.viewport_text_fill = enabled.into();
        }
        self
    }

    /// Lays each paragraph of this text (a line a newline ends) out in the direction of its own
    /// first strong character, as CSS's `unicode-bidi: plaintext` does: right to left when that's
    /// Arabic or Hebrew, else left to right, left to right too when it has none, whatever
    /// direction the element itself lays out in. Each paragraph's lines start at its own start
    /// edge. The element's box, padding and place stay where its direction puts them.
    ///
    /// Call it last, after the text's spans, links, pills, highlights and copy settings. A text
    /// whose paragraphs all take one direction stays one text. One whose paragraphs differ
    /// becomes a column of one text per paragraph, which a selection crosses as one inside a
    /// [`El::selection_group`] and copies joined by newlines. A multi-line text field stays one
    /// field and lays each paragraph out in its own direction as it's edited, its mention pills
    /// isolated (`@src/app.ts` stays left to right on an Arabic line), as a `contenteditable`
    /// with `unicode-bidi: plaintext` does; its own direction (`El::dir(Direction::Auto)`)
    /// comes from its text outside its pills, and left to right while it's empty, its
    /// placeholder laid out in the placeholder's own. A secure, live, truncated or
    /// line-clamped text, or a one-line field, stays one text in its first paragraph's direction.
    pub fn dir_by_paragraph(mut self) -> El {
        let first_sep = {
            let Some(t) = self.text.as_mut() else { return self };
            let next = step_text_dir(t.dir(), TextDirEvent::ByParagraph);
            t.set_dir(next);
            t.clear_shape();
            if self.cold.input.is_some() {
                return self;
            }
            // Each paragraph's direction skips its isolates, and its piece takes their marks.
            t.flags.set_sealed_isolates(false);
            t.apply_isolates();
            if is_always_whole(t) {
                return self;
            }
            let Some(sep) = next_paragraph_sep(t.content.as_bytes(), 0) else {
                return self;
            };
            sep
        };
        with_paragraph_scratch(move |scratch| {
            let Some(t) = self.text.as_deref() else { return self };
            fill_paragraph_ranges_from(&t.content, first_sep, &mut scratch.ranges);
            if projection_crosses_paragraph(t, &scratch.ranges) {
                return self;
            }
            // A paragraph with no strong character reads the way the one before it does, and the
            // first ones the way the element does (None here, as it isn't flattened yet).
            scratch.dirs.clear();
            scratch.dirs.reserve(scratch.ranges.len());
            let mut last_dir = None;
            for &(a, b) in &scratch.ranges {
                let own = Direction::of(&t.content[a..b]);
                last_dir = own.or(last_dir);
                scratch.dirs.push((last_dir, own.is_none()));
            }
            let first_dir = scratch.dirs[0].0;
            if scratch.dirs.iter().all(|&(d, _)| d == first_dir) {
                return self;
            }
            let Some(t) = self.text.take() else { return self };
            let cursor = self.handlers.cursor;
            // The I-beam `El::selectable` gave stays its own on every piece, so an
            // `El::selection_enabled(false)` subtree still takes it back; the column, which keeps no
            // text, drops it.
            let given = t.flags.has(crate::el::text_spec::TextFlags::SELECTABLE_CURSOR);
            let a11y_disabled = self.cold.a11y.disabled;
            let focus_disabled = self.cold.focus.disabled;
            let focus_opt_out = self.cold.focus.opt_out;
            let last = scratch.ranges.len() - 1;
            let mut clipper = ColdClipper::new(&t);
            use std::fmt::Write as _;
            let mut pieces: Vec<El> = Vec::with_capacity(scratch.ranges.len() + self.children.len());
            for (k, &range) in scratch.ranges.iter().enumerate() {
                let mut key = String::with_capacity(8);
                write!(&mut key, "p{k}").ok();
                let mut e = text(String::new()).key(key);
                // A line of digits or punctuation under an Arabic one reads right to left with it.
                if let (Some(d), true) = scratch.dirs[k] {
                    e = e.dir(d);
                }
                let links = paragraph(&t, &mut clipper, k, range, k == last, &mut e);
                if let Some(c) = cursor { e = e.cursor(c); }
                if given && let Some(pt) = &mut e.text { pt.flags.set(crate::el::text_spec::TextFlags::SELECTABLE_CURSOR, true); }
                if a11y_disabled { e.cold_mut().a11y.disabled = true; }
                if focus_disabled || focus_opt_out {
                    let f = &mut *e.cold_mut().focus;
                    f.disabled = focus_disabled;
                    f.opt_out = true;
                } else if links {
                    e.cold_mut().focus.enabled = true;
                }
                pieces.push(e);
            }
            // The links' Tab stops went with them.
            if !t.cold.links.is_empty() && let Some(c) = self.cold.get_mut_if_some() { c.focus.enabled = false; }
            if self.role == RoleTag::TEXT { self.role = RoleTag::GROUP; }
            self.style.set_flex_direction(FlexDirection::Column);
            pieces.append(&mut self.children);
            self.children = pieces;
            self
        })
    }
}

/// Maximum element capacity kept warm per pooled vector after an active thread trim hook fires.
const ACTIVE_TRIM_CAP: usize = 32;
/// Maximum element capacity kept warm per pooled vector between calls in steady state.
const MAX_RETAINED_CAP: usize = 256;

/// Per-thread scratch buffers reused across multi-paragraph [`El::dir_by_paragraph`] calls.
#[derive(Default)]
struct ParagraphScratch {
    ranges: Vec<(usize, usize)>,
    dirs: Vec<(Option<Direction>, bool)>,
}

rune_core::tls::thread_local! {
    static PARAGRAPH_SCRATCH: RefCell<Option<ParagraphScratch>> = const { RefCell::new(None) };
    static PARAGRAPH_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static PARAGRAPH_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn clear_and_cap_vec<T>(vec: &mut Vec<T>, max_cap: usize) -> usize {
    vec.clear();
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
        if vec.capacity() > max_cap { *vec = Vec::new(); }
    }
    vec.capacity()
}

#[inline]
fn clear_and_cap_scratch(scratch: &mut ParagraphScratch, max_cap: usize) -> bool {
    (clear_and_cap_vec(&mut scratch.ranges, max_cap) | clear_and_cap_vec(&mut scratch.dirs, max_cap)) > 0
}

#[inline]
fn take_pooled_scratch() -> Option<ParagraphScratch> {
    PARAGRAPH_SCRATCH.try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take())).ok().flatten()
}

fn park_scratch(scratch: ParagraphScratch, expected_epoch: u64) {
    let stale_epoch = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    PARAGRAPH_SCRATCH.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut()
            && slot.is_none()
            && PARAGRAPH_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) == expected_epoch
        {
            *slot = incoming.take();
        }
    }).ok();
    drop(incoming);
}

fn trim_paragraph_scratch() {
    let epoch = PARAGRAPH_REST_EPOCH.try_with(|e| { let next = e.get().wrapping_add(1); e.set(next); next }).ok();
    let Some(mut scratch) = take_pooled_scratch() else { return };
    let Some(epoch) = epoch else { drop(scratch); return };
    if clear_and_cap_scratch(&mut scratch, ACTIVE_TRIM_CAP) { park_scratch(scratch, epoch); }
}

fn release_paragraph_scratch() {
    PARAGRAPH_REST_EPOCH.try_with(|e| e.set(e.get().wrapping_add(1))).ok();
    let evicted = take_pooled_scratch();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_paragraph_hooks() {
    register_thread_trim_hook(trim_paragraph_scratch);
    register_thread_rest_hook(release_paragraph_scratch);
}

struct ParagraphScratchGuard {
    scratch: ParagraphScratch,
    rest_epoch: u64,
}

impl Drop for ParagraphScratchGuard {
    fn drop(&mut self) {
        let stale_epoch = self.rest_epoch.wrapping_add(1);
        if PARAGRAPH_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) != self.rest_epoch {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        if clear_and_cap_scratch(&mut scratch, MAX_RETAINED_CAP) {
            park_scratch(scratch, self.rest_epoch);
        }
    }
}

/// Runs `f` with a cleared [`ParagraphScratch`] taken from this thread's slot, or a fresh fallback
/// when entered re-entrantly, under borrow contention, or during TLS teardown.
fn with_paragraph_scratch<R>(f: impl FnOnce(&mut ParagraphScratch) -> R) -> R {
    if !PARAGRAPH_HOOKS_REGISTERED.try_with(|flag| flag.replace(true)).unwrap_or(true) {
        register_paragraph_hooks();
    }
    let rest_epoch = PARAGRAPH_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let mut guard = ParagraphScratchGuard { scratch: take_pooled_scratch().unwrap_or_default(), rest_epoch };
    debug_assert!(guard.scratch.ranges.is_empty() && guard.scratch.dirs.is_empty());
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}

#[inline]
fn text_extra(t: &TextSpec) -> Option<&TextExtra> { t.cold.get()?.rare.get()?.extra.get() }

#[inline]
fn is_always_whole(t: &TextSpec) -> bool {
    t.redacted || t.truncate || t.truncate_fade || t.max_lines > 0
        || text_extra(t).is_some_and(|ex| {
            ex.live.is_some() || ex.advance_in.is_some() || ex.text_path.is_some()
                || !ex.inline_boxes.is_empty() || ex.trailing_last_line.is_some() || ex.ellipsis_el.is_some()
        })
}

fn projection_crosses_paragraph(t: &TextSpec, paragraphs: &[(usize, usize)]) -> bool {
    text_extra(t).is_some_and(|ex| {
        ex.concealed.iter().any(|&(s, e)| !inside_one_paragraph(paragraphs, s, e))
            || ex.replacements.iter().any(|(s, e, _)| !inside_one_paragraph(paragraphs, *s, *e))
            || ex.a11y_replacements.iter().any(|(s, e, _)| !inside_one_paragraph(paragraphs, *s, *e))
    })
}

/// Returns `(sep_start, sep_end)` for the first UAX #9 `BidiClass::ParagraphSeparator` at or after
/// `i` in valid UTF-8 `bytes` (`LF`, `CR`, `CRLF` as one, `U+001C..=U+001E`, `U+0085`, `U+2029`),
/// matching `rune_text_types::paragraph_ranges`.
#[inline]
fn next_paragraph_sep(bytes: &[u8], mut i: usize) -> Option<(usize, usize)> {
    while i < bytes.len() {
        let len = match bytes[i] {
            b'\n' | 0x1C..=0x1E => 1,
            b'\r' => if bytes.get(i + 1) == Some(&b'\n') { 2 } else { 1 },
            0xC2 if bytes.get(i + 1) == Some(&0x85) => 2,
            0xE2 if bytes.get(i + 1) == Some(&0x80) && bytes.get(i + 2) == Some(&0xA9) => 3,
            _ => { i += 1; continue; }
        };
        return Some((i, i + len));
    }
    None
}

/// Fills `out` with `content`'s paragraph byte ranges starting from the already-located first
/// separator `sep`, matching `rune_text_types::paragraph_ranges`.
fn fill_paragraph_ranges_from(content: &str, mut sep: (usize, usize), out: &mut Vec<(usize, usize)>) {
    out.clear();
    let bytes = content.as_bytes();
    let mut start = 0;
    loop {
        out.push((start, sep.0));
        start = sep.1;
        let Some(next) = next_paragraph_sep(bytes, start) else { break };
        sep = next;
    }
    out.push((start, bytes.len()));
}

use crate::cold::Cold;

/// Whether `s..e` matches `paragraphs.iter().any(|&(a, b)| a <= s && e <= b)` on sorted, disjoint
/// paragraph ranges (whose endpoints are also non-decreasing).
fn inside_one_paragraph(paragraphs: &[(usize, usize)], s: u32, e: u32) -> bool {
    let (s, e) = (s as usize, e as usize);
    let idx = paragraphs.partition_point(|&(a, _)| a <= s);
    idx > 0 && paragraphs[idx - 1].1 >= e
}

#[inline]
fn clip_range_u32(s: u32, e: u32, a: u32, b: u32) -> Option<(u32, u32)> {
    let (s, e) = (s.max(a), e.min(b));
    (s < e).then(|| (s - a, e - a))
}

/// Monotonic cursor over a range slice across strictly increasing paragraphs `a..b`.
///
/// When every entry satisfies `start <= end` and `prev_start <= start`, `window` skips entries
/// ending strictly before `a` and stops once entries start strictly after `b`. Unsorted or
/// inverted slices fall back to the full slice so callers emit the exact same elements and order
/// as a linear scan.
#[derive(Clone, Copy)]
struct RangeCursor {
    pos: usize,
    sorted: bool,
}

impl RangeCursor {
    fn new<T>(items: &[T], mut bounds: impl FnMut(&T) -> (u32, u32)) -> Self {
        let mut prev_start = 0u32;
        let mut sorted = true;
        for item in items {
            let (s, e) = bounds(item);
            if s > e || s < prev_start {
                sorted = false;
                break;
            }
            prev_start = s;
        }
        Self { pos: 0, sorted }
    }

    fn window<'a, T>(
        &mut self,
        items: &'a [T],
        a: u32,
        b: u32,
        include_tail: bool,
        mut bounds: impl FnMut(&T) -> (u32, u32),
    ) -> &'a [T] {
        if items.is_empty() {
            return &[];
        }
        if !self.sorted {
            return items;
        }
        while self.pos < items.len() && bounds(&items[self.pos]).1 < a {
            self.pos += 1;
        }
        if include_tail {
            return &items[self.pos..];
        }
        let mut end = self.pos;
        while end < items.len() && bounds(&items[end]).0 <= b {
            end += 1;
        }
        &items[self.pos..end]
    }
}

fn collect_window<T, U>(
    cursor: &mut RangeCursor,
    items: &[T],
    a: u32,
    b: u32,
    bounds: impl Fn(&T) -> (u32, u32),
    map: impl FnMut(&T) -> Option<U>,
) -> Vec<U> {
    cursor.window(items, a, b, false, bounds).iter().filter_map(map).collect()
}

struct RareCursors {
    links: RangeCursor,
    uncopied: RangeCursor,
    no_wrap_ranges: RangeCursor,
    span_styles: RangeCursor,
    highlights: RangeCursor,
}

impl RareCursors {
    fn new(r: &TextRare) -> Self {
        Self {
            links: RangeCursor::new(&r.links, |l| (l.start, l.end)),
            uncopied: RangeCursor::new(&r.uncopied, |&(s, e)| (s, e)),
            no_wrap_ranges: RangeCursor::new(&r.no_wrap_ranges, |&(s, e)| (s, e)),
            span_styles: RangeCursor::new(&r.span_styles, |s| (s.start(), s.end())),
            highlights: RangeCursor::new(&r.highlights, |h| (h.start, h.end)),
        }
    }
}

struct ExtraCursors {
    helps: RangeCursor,
    span_hovers: RangeCursor,
    rings: RangeCursor,
    strikes: RangeCursor,
    double_strikes: RangeCursor,
    double_underlines: RangeCursor,
    overlines: RangeCursor,
    text_decorations: RangeCursor,
    case_ranges: RangeCursor,
    concealed: RangeCursor,
    replacements: RangeCursor,
    source_uncopied: RangeCursor,
    a11y_replacements: RangeCursor,
    source_a11y_replacements: RangeCursor,
    span_boxes: RangeCursor,
    line_fills: RangeCursor,
    pills: RangeCursor,
    text_stroke_ranges: RangeCursor,
    text_shadow_ranges: RangeCursor,
}

impl ExtraCursors {
    fn new(ex: &TextExtra) -> Self {
        Self {
            helps: RangeCursor::new(&ex.helps, |h| (h.start, h.end)),
            span_hovers: RangeCursor::new(&ex.span_hovers, |&(s, e, _)| (s, e)),
            rings: RangeCursor::new(&ex.rings, |&(s, e, _, _)| (s, e)),
            strikes: RangeCursor::new(&ex.strikes, |&(s, e, _)| (s, e)),
            double_strikes: RangeCursor::new(&ex.double_strikes, |&(s, e, _)| (s, e)),
            double_underlines: RangeCursor::new(&ex.double_underlines, |&(s, e, _)| (s, e)),
            overlines: RangeCursor::new(&ex.overlines, |&(s, e, _)| (s, e)),
            text_decorations: RangeCursor::new(&ex.text_decorations, |d| (d.start, d.end)),
            case_ranges: RangeCursor::new(&ex.case_ranges, |&(s, e, _)| (s, e)),
            concealed: RangeCursor::new(&ex.concealed, |&(s, e)| (s, e)),
            replacements: RangeCursor::new(&ex.replacements, |(s, e, _)| (*s, *e)),
            source_uncopied: RangeCursor::new(&ex.source_uncopied, |&(s, e)| (s, e)),
            a11y_replacements: RangeCursor::new(&ex.a11y_replacements, |(s, e, _)| (*s, *e)),
            source_a11y_replacements: RangeCursor::new(&ex.source_a11y_replacements, |(s, e, _)| (*s, *e)),
            span_boxes: RangeCursor::new(&ex.span_boxes, |b| (b.start, b.end)),
            line_fills: RangeCursor::new(&ex.line_fills, |f| (f.start, f.end)),
            pills: RangeCursor::new(&ex.pills, |c| (c.start, c.end)),
            text_stroke_ranges: RangeCursor::new(&ex.text_stroke_ranges, |&(s, e, _)| (s, e)),
            text_shadow_ranges: RangeCursor::new(&ex.text_shadow_ranges, |&(s, e, _)| (s, e)),
        }
    }
}

/// Shared cursors and lazily cached empty-range cold tiers reused across all split paragraphs.
struct ColdClipper {
    rare: Option<RareCursors>,
    extra: Option<ExtraCursors>,
    base_extra: Option<Cold<TextExtra>>,
    base_rare: Option<Cold<TextRare>>,
    base_cold: Option<Cold<TextCold>>,
}

impl ColdClipper {
    fn new(t: &TextSpec) -> Self {
        let src_rare = t.cold.get().and_then(|c| c.rare.get());
        let rare = src_rare
            .filter(|r| {
                !r.links.is_empty()
                    || !r.uncopied.is_empty()
                    || !r.no_wrap_ranges.is_empty()
                    || !r.span_styles.is_empty()
                    || !r.highlights.is_empty()
            })
            .map(RareCursors::new);
        let extra = src_rare
            .and_then(|r| r.extra.get())
            .filter(|ex| {
                !ex.helps.is_empty() || !ex.span_hovers.is_empty() || !ex.rings.is_empty() || !ex.strikes.is_empty()
                    || !ex.double_strikes.is_empty() || !ex.double_underlines.is_empty()
                    || !ex.overlines.is_empty() || !ex.text_decorations.is_empty()
                    || !ex.case_ranges.is_empty() || !ex.concealed.is_empty()
                    || !ex.replacements.is_empty() || !ex.source_uncopied.is_empty()
                    || !ex.a11y_replacements.is_empty() || !ex.source_a11y_replacements.is_empty()
                    || !ex.span_boxes.is_empty() || !ex.line_fills.is_empty()
                    || !ex.pills.is_empty() || !ex.blocks.is_empty()
                    || !ex.line_layouts.is_empty() || !ex.soft_breaks.is_empty()
                    || !ex.text_stroke_ranges.is_empty() || !ex.text_shadow_ranges.is_empty()
            })
            .map(ExtraCursors::new);
        Self { rare, extra, base_extra: None, base_rare: None, base_cold: None }
    }

    fn shared_extra(&mut self, src_rare: &TextRare) -> Cold<TextExtra> {
        if self.extra.is_none() {
            return src_rare.extra.clone();
        }
        self.base_extra
            .get_or_insert_with(|| src_rare.extra.get().map_or(Cold::NONE, cleared_extra))
            .clone()
    }

    fn shared_rare(&mut self, src_rare: &TextRare, base_extra: &Cold<TextExtra>) -> Cold<TextRare> {
        self.base_rare
            .get_or_insert_with(|| {
                if base_extra.is_empty()
                    && src_rare.on_link.is_none()
                    && src_rare.on_link_secondary.is_none()
                {
                    return Cold::NONE;
                }
                Cold::from_owned(empty_rare_with(src_rare, base_extra.clone()))
            })
            .clone()
    }

    fn clip(&mut self, t: &TextSpec, k: usize, (a32, b32): (u32, u32), last: bool) -> Cold<TextCold> {
        let Some(src_cold) = t.cold.get() else {
            return Cold::NONE;
        };
        let next_breaks = [
            if k == 0 { src_cold.copy_breaks[0] } else { 1 },
            if last { src_cold.copy_breaks[1] } else { 1 },
        ];
        let clear_indent = k > 0 && src_cold.text_indent.to_bits() != 0.0_f32.to_bits();
        let clear_prefix = k > 0 && src_cold.copy_prefix.is_some();
        let breaks_changed = next_breaks != src_cold.copy_breaks;
        let clip_tier = self.rare.is_some() || self.extra.is_some();
        if !clip_tier && !clear_indent && !clear_prefix && !breaks_changed {
            return t.cold.clone();
        }
        let (next_rare, rare_changed) = if clip_tier
            && let Some(src_rare) = src_cold.rare.get()
        {
            let base_extra = self.shared_extra(src_rare);
            let custom_extra = match (&mut self.extra, src_rare.extra.get()) {
                (Some(cur), Some(src_extra)) => {
                    clip_extra_for(cur, src_extra, &base_extra, k, (a32, b32))
                }
                _ => None,
            };
            let custom_rare = self.rare.as_mut().and_then(|cur| {
                clip_rare_for(cur, src_rare, custom_extra.as_ref().unwrap_or(&base_extra), (a32, b32), last)
            });
            if let Some(rare) = custom_rare {
                (rare, true)
            } else if let Some(extra) = custom_extra {
                (Cold::from_owned(empty_rare_with(src_rare, extra)), true)
            } else {
                (self.shared_rare(src_rare, &base_extra), false)
            }
        } else {
            (src_cold.rare.clone(), false)
        };
        let canonical_cold = next_breaks == [1, 1]
            && (k > 0 || src_cold.text_indent.to_bits() == 0.0_f32.to_bits())
            && (k > 0 || src_cold.copy_prefix.is_none());
        if !rare_changed && canonical_cold {
            return self
                .base_cold
                .get_or_insert_with(|| build_cold(src_cold, next_rare, [1, 1], true, true))
                .clone();
        }
        build_cold(src_cold, next_rare, next_breaks, clear_indent, clear_prefix)
    }
}

fn empty_rare_with(src: &TextRare, extra: Cold<TextExtra>) -> TextRare {
    TextRare {
        extra,
        links: Vec::new(),
        on_link: src.on_link.clone(),
        on_link_secondary: src.on_link_secondary.clone(),
        uncopied: Vec::new(),
        no_wrap_ranges: Vec::new(),
        span_styles: Vec::new(),
        highlights: Vec::new(),
    }
}

fn cleared_extra(src: &TextExtra) -> Cold<TextExtra> {
    let mut ex = src.clone();
    ex.helps = Vec::new();
    ex.span_hovers = Vec::new();
    ex.rings = Vec::new();
    ex.strikes = Vec::new();
    ex.double_strikes = Vec::new();
    ex.double_underlines = Vec::new();
    ex.overlines = Vec::new();
    ex.text_decorations = Vec::new();
    ex.case_ranges = Vec::new();
    ex.concealed = Vec::new();
    ex.replacements = Vec::new();
    ex.source_uncopied = Vec::new();
    ex.a11y_replacements = Vec::new();
    ex.source_a11y_replacements = Vec::new();
    ex.span_boxes = Vec::new();
    ex.line_fills = Vec::new();
    ex.pills = Vec::new();
    ex.blocks = Vec::new();
    ex.line_layouts = Vec::new();
    ex.soft_breaks = Vec::new();
    ex.text_stroke_ranges = Vec::new();
    ex.text_shadow_ranges = Vec::new();
    Cold::from_owned(ex)
}

fn build_cold(
    src: &TextCold,
    rare: Cold<TextRare>,
    copy_breaks: [u8; 2],
    clear_indent: bool,
    clear_prefix: bool,
) -> Cold<TextCold> {
    let mut cold = src.clone();
    cold.rare = rare;
    cold.copy_breaks = copy_breaks;
    if clear_indent { cold.text_indent = 0.0; }
    if clear_prefix { cold.copy_prefix = None; }
    Cold::from_owned(cold)
}

fn clip_rare_for(
    cur: &mut RareCursors,
    src: &TextRare,
    extra: &Cold<TextExtra>,
    (a32, b32): (u32, u32),
    last: bool,
) -> Option<Cold<TextRare>> {
    let links = collect_window(&mut cur.links, &src.links, a32, b32, |l| (l.start, l.end), |l| clip_range_u32(l.start, l.end, a32, b32).map(|(start, end)| Link { start, end, ..l.clone() }));
    let uncopied = collect_window(&mut cur.uncopied, &src.uncopied, a32, b32, |&(s, e)| (s, e), |&(s, e)| clip_range_u32(s, e, a32, b32));
    let no_wrap_ranges = collect_window(&mut cur.no_wrap_ranges, &src.no_wrap_ranges, a32, b32, |&(s, e)| (s, e), |&(s, e)| clip_range_u32(s, e, a32, b32));
    let span_styles = collect_window(&mut cur.span_styles, &src.span_styles, a32, b32, |s| (s.start(), s.end()), |s| clip_range_u32(s.start(), s.end(), a32, b32).map(|(a, b)| s.with_range(a, b)));
    let highlights: Vec<_> = cur
        .highlights
        .window(&src.highlights, a32, b32, last, |h| (h.start, h.end))
        .iter()
        .filter_map(|h| {
            if h.is_caret() {
                let in_para = (a32 <= h.start && h.start <= b32) || (last && h.start > b32);
                in_para.then(|| {
                    let at = h.start.min(b32) - a32;
                    crate::text::TextHighlight { start: at, end: at, authored_start: at, authored_end: at, ..h.clone() }
                })
            } else {
                clip_range_u32(h.start, h.end, a32, b32).map(|(start, end)| crate::text::TextHighlight {
                    start, end, authored_start: start, authored_end: end, ..h.clone()
                })
            }
        })
        .collect();
    if links.is_empty() && uncopied.is_empty() && no_wrap_ranges.is_empty() && span_styles.is_empty() && highlights.is_empty() {
        return None;
    }
    let mut rare = empty_rare_with(src, extra.clone());
    rare.links = links;
    rare.uncopied = uncopied;
    rare.no_wrap_ranges = no_wrap_ranges;
    rare.span_styles = span_styles;
    rare.highlights = highlights;
    Some(Cold::from_owned(rare))
}

fn clip_extra_for(
    cur: &mut ExtraCursors,
    src: &TextExtra,
    base: &Cold<TextExtra>,
    k: usize,
    (a32, b32): (u32, u32),
) -> Option<Cold<TextExtra>> {
    let helps = collect_window(&mut cur.helps, &src.helps, a32, b32, |h| (h.start, h.end), |h| clip_range_u32(h.start, h.end, a32, b32).map(|(start, end)| crate::el::TextHelp { start, end, ..h.clone() }));
    let span_hovers = collect_window(&mut cur.span_hovers, &src.span_hovers, a32, b32, |&(s, e, _)| (s, e), |&(s, e, p)| clip_range_u32(s, e, a32, b32).map(|(s, e)| (s, e, p)));
    let rings = collect_window(&mut cur.rings, &src.rings, a32, b32, |&(s, e, _, _)| (s, e), |&(s, e, c, w)| clip_range_u32(s, e, a32, b32).map(|(s, e)| (s, e, c, w)));
    let strikes = collect_window(&mut cur.strikes, &src.strikes, a32, b32, |&(s, e, _)| (s, e), |&(s, e, c)| clip_range_u32(s, e, a32, b32).map(|(s, e)| (s, e, c)));
    let double_strikes = collect_window(&mut cur.double_strikes, &src.double_strikes, a32, b32, |&(s, e, _)| (s, e), |&(s, e, c)| clip_range_u32(s, e, a32, b32).map(|(s, e)| (s, e, c)));
    let double_underlines = collect_window(&mut cur.double_underlines, &src.double_underlines, a32, b32, |&(s, e, _)| (s, e), |&(s, e, c)| clip_range_u32(s, e, a32, b32).map(|(s, e)| (s, e, c)));
    let overlines = collect_window(&mut cur.overlines, &src.overlines, a32, b32, |&(s, e, _)| (s, e), |&(s, e, c)| clip_range_u32(s, e, a32, b32).map(|(s, e)| (s, e, c)));
    let text_decorations = collect_window(&mut cur.text_decorations, &src.text_decorations, a32, b32, |d| (d.start, d.end), |&d| clip_range_u32(d.start, d.end, a32, b32).map(|(start, end)| d.with_range(start as usize..end as usize)));
    let case_ranges = collect_window(&mut cur.case_ranges, &src.case_ranges, a32, b32, |&(s, e, _)| (s, e), |&(s, e, c)| clip_range_u32(s, e, a32, b32).map(|(s, e)| (s, e, c)));
    let concealed = collect_window(&mut cur.concealed, &src.concealed, a32, b32, |&(s, e)| (s, e), |&(s, e)| clip_range_u32(s, e, a32, b32));
    let replacements = collect_window(&mut cur.replacements, &src.replacements, a32, b32, |(s, e, _)| (*s, *e), |(s, e, r)| (a32 <= *s && *e <= b32).then(|| (s - a32, e - a32, r.clone())));
    let source_uncopied = collect_window(&mut cur.source_uncopied, &src.source_uncopied, a32, b32, |&(s, e)| (s, e), |&(s, e)| clip_range_u32(s, e, a32, b32));
    let a11y_replacements = collect_window(&mut cur.a11y_replacements, &src.a11y_replacements, a32, b32, |(s, e, _)| (*s, *e), |(s, e, r)| (a32 <= *s && *e <= b32).then(|| (s - a32, e - a32, r.clone())));
    let source_a11y_replacements = collect_window(&mut cur.source_a11y_replacements, &src.source_a11y_replacements, a32, b32, |(s, e, _)| (*s, *e), |(s, e, r)| (a32 <= *s && *e <= b32).then(|| (s - a32, e - a32, r.clone())));
    let span_boxes = collect_window(&mut cur.span_boxes, &src.span_boxes, a32, b32, |b| (b.start, b.end), |b| {
        let (start, end) = clip_range_u32(b.start, b.end, a32, b32)?;
        let (cs, ce) = (b.start < a32, b.end > b32);
        let mut style = b.style;
        if cs || ce {
            style = style
                .pad_x(if cs { 0.0 } else { style.pad_left() }, if ce { 0.0 } else { style.pad_right() })
                .with_open_edges(cs, ce);
        }
        Some(crate::text::SpanBoxRun { start, end, style })
    });
    let line_fills = collect_window(&mut cur.line_fills, &src.line_fills, a32, b32, |f| (f.start, f.end), |f| clip_range_u32(f.start, f.end, a32, b32).map(|(start, end)| crate::el::LineFill { start, end, ..*f }));
    // A chip lies inside one line; one across a newline has no paragraph to sit in.
    let pills = collect_window(&mut cur.pills, &src.pills, a32, b32, |c| (c.start, c.end), |c| (a32 <= c.start && c.end <= b32).then(|| crate::text::PillChip { start: c.start - a32, end: c.end - a32, ..c.clone() }));
    let text_stroke_ranges = collect_window(&mut cur.text_stroke_ranges, &src.text_stroke_ranges, a32, b32, |&(s, e, _)| (s, e), |&(s, e, st)| clip_range_u32(s, e, a32, b32).map(|(s, e)| (s, e, st)));
    let text_shadow_ranges = collect_window(&mut cur.text_shadow_ranges, &src.text_shadow_ranges, a32, b32, |&(s, e, _)| (s, e), |&(s, e, sh)| clip_range_u32(s, e, a32, b32).map(|(s, e)| (s, e, sh)));
    let blocks: Vec<_> = src.blocks.get(k).copied().into_iter().collect();
    let line_layouts: Vec<_> = src.line_layouts.get(k).copied().filter(|l| !l.is_default()).into_iter().collect();
    let any = !helps.is_empty() || !span_hovers.is_empty() || !rings.is_empty() || !strikes.is_empty() || !double_strikes.is_empty()
        || !double_underlines.is_empty() || !overlines.is_empty() || !text_decorations.is_empty()
        || !case_ranges.is_empty() || !concealed.is_empty() || !replacements.is_empty()
        || !source_uncopied.is_empty() || !a11y_replacements.is_empty()
        || !source_a11y_replacements.is_empty() || !span_boxes.is_empty() || !line_fills.is_empty()
        || !pills.is_empty() || !blocks.is_empty() || !line_layouts.is_empty()
        || !text_stroke_ranges.is_empty() || !text_shadow_ranges.is_empty();
    if !any {
        return None;
    }
    let mut ex = (**base).clone();
    ex.helps = helps;
    ex.span_hovers = span_hovers;
    ex.rings = rings;
    ex.strikes = strikes;
    ex.double_strikes = double_strikes;
    ex.double_underlines = double_underlines;
    ex.overlines = overlines;
    ex.text_decorations = text_decorations;
    ex.case_ranges = case_ranges;
    ex.concealed = concealed;
    ex.replacements = replacements;
    ex.source_uncopied = source_uncopied;
    ex.a11y_replacements = a11y_replacements;
    ex.source_a11y_replacements = source_a11y_replacements;
    ex.span_boxes = span_boxes;
    ex.line_fills = line_fills;
    ex.pills = pills;
    ex.blocks = blocks;
    ex.line_layouts = line_layouts;
    ex.text_stroke_ranges = text_stroke_ranges;
    ex.text_shadow_ranges = text_shadow_ranges;
    Some(Cold::from_owned(ex))
}

/// Fills `e` with paragraph `k` of `t`, bytes `a..b`: its words and the spans, links, pills,
/// highlights and marks over them, copying with a newline either side but where `t` began or
/// ended. Whether it has links.
fn paragraph(
    t: &TextSpec,
    clipper: &mut ColdClipper,
    k: usize,
    (a, b): (usize, usize),
    last: bool,
    e: &mut El,
) -> bool {
    let (a32, b32) = (a as u32, b as u32);
    // Avoid cloning `t.content` and owned `t.spans` buffers that are replaced immediately below.
    let mut p = TextSpec {
        content: TextStr::from(&t.content[a..b]),
        spans: t.spans.clip_range(a32, b32),
        style_ref: t.style_ref.clone(),
        cold: clipper.clip(t, k, (a32, b32), last),
        // Fractional line heights, so the stacked paragraphs keep the one text's line pitch.
        exact_lines: true,
        ..*t
    };
    p.clear_shape();
    let links = !p.cold.links.is_empty();
    e.text = Some(crate::cold::SharedBox::new(p));
    links
}

#[cfg(test)]
#[path = "paragraphs_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "paragraphs_fast_tests.rs"]
mod fast_tests;
