//! Incremental [`SyntaxSessionPool`]-backed syntax highlighting cache for [`CodeEditor`](super::super::CodeEditor).
//!
//! Eliminates the 128 KiB / 32,768-token ceiling for built-in `.language(...)` editors:
//! - Settled cache hits reuse certified `SharedSpans` zero-copy after verifying the document's
//!   certified or live content hash (detecting direct `TextEdit.text` mutations immediately).
//! - A 1-slot `prev` ring restores bulk undo/redo flips (`Ctrl+A -> Delete -> Ctrl+Z`) in O(1)
//!   while keeping the warm [`SyntaxSession`] synced for follow-up edits.
//! - Single-range edits matching `edit.last_edit()` apply `session.apply_byte_edit(...)`, step
//!   affected lines, and splice only the changed byte range in place while preserving valid suffix spans.
//! - Initial loads and unhinted replaces run within a bounded [`StepBudget`] around the active
//!   line and request zero-visual continuation frames until settled.

use std::cell::RefCell;
use std::ops::Range;

use rune::{ColorSpan, SharedSpans, Span, TextEdit};
use rune_highlights::{Lang, SessionConfig, SessionPhase, StepBudget};

use super::splice::{
    SpliceBuf, collect_range_spans, line_byte_offset_in_str, line_offset_from, line_start_before,
    splice_session_lines,
};
use crate::syntax::{SYNTAX_GAUGE, SyntaxSession, SyntaxSessionPool, SyntaxTheme, hash_of};

const INITIAL_STEP_BUDGET: StepBudget = StepBudget::new(4_096, 256 * 1024);
const VIEWPORT_HALF_LINES: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct EditorSyntaxKey {
    model_id: u64,
    lang: Lang,
}

#[derive(Clone, Copy)]
struct ResolveCtx<'a> {
    rev: u64,
    text_len: usize,
    text_hash: u64,
    theme: &'a SyntaxTheme,
    theme_hash: u64,
    active_line: usize,
}

#[derive(Clone)]
struct CachedDocSnapshot {
    content_rev: u64,
    text_len: usize,
    text_hash: u64,
    theme_hash: u64,
    settled: bool,
    spans: SharedSpans,
}

impl CachedDocSnapshot {
    fn span_bytes(&self) -> usize {
        if self.spans.is_color_shared() {
            let cap = self.spans.as_color_shared_vec().map_or_else(|| self.spans.len(), |r| r.capacity());
            cap.saturating_mul(size_of::<ColorSpan>())
        } else {
            let cap = self.spans.as_certified_rc().map_or_else(|| self.spans.len(), |r| r.capacity());
            cap.saturating_mul(size_of::<Span>())
        }
    }
}

struct EditorSyntaxMeta {
    session_rev: u64,
    session_hash: u64,
    session_len: usize,
    pending_line: usize,
    pending_byte: usize,
    step_seq: u64,
    current: Option<CachedDocSnapshot>,
    prev: Option<CachedDocSnapshot>,
    splice_buf: SpliceBuf,
}

impl EditorSyntaxMeta {
    fn new(session_rev: u64, session_hash: u64, session_len: usize) -> Self {
        Self {
            session_rev,
            session_hash,
            session_len,
            pending_line: 0,
            pending_byte: 0,
            step_seq: 0,
            current: None,
            prev: None,
            splice_buf: SpliceBuf::default(),
        }
    }

    fn retained_bytes(&self) -> usize {
        let cur = self.current.as_ref().map_or(0, CachedDocSnapshot::span_bytes);
        let prev = match (&self.current, &self.prev) {
            (Some(c), Some(p)) if c.spans.ptr_eq(&p.spans) => 0,
            (_, Some(p)) => p.span_bytes(),
            (_, None) => 0,
        };
        cur.saturating_add(prev).saturating_add(self.splice_buf.capacity_bytes())
    }

    fn rotate_current_to_prev(&mut self) {
        if let Some(cur) = self.current.take()
            && cur.settled
            && cur.text_len > 0
        {
            self.prev = Some(cur);
        }
    }

    fn next_tick(&mut self, rev: u64, pending: bool) -> Option<(u64, u64)> {
        pending.then(|| {
            self.step_seq = self.step_seq.wrapping_add(1);
            (rev, self.step_seq)
        })
    }

    fn commit(
        &mut self,
        ctx: ResolveCtx<'_>,
        spans: SharedSpans,
        pending: bool,
        pending_pos: (usize, usize),
        rotate: bool,
    ) -> (SharedSpans, Option<(u64, u64)>) {
        if rotate {
            self.rotate_current_to_prev();
        }
        self.session_rev = ctx.rev;
        self.session_hash = ctx.text_hash;
        self.session_len = ctx.text_len;
        (self.pending_line, self.pending_byte) = pending_pos;
        self.current = Some(CachedDocSnapshot {
            content_rev: ctx.rev,
            text_len: ctx.text_len,
            text_hash: ctx.text_hash,
            theme_hash: ctx.theme_hash,
            settled: !pending,
            spans: spans.clone(),
        });
        (spans, self.next_tick(ctx.rev, pending))
    }
}

struct EditorSyntaxCache {
    pool: SyntaxSessionPool<EditorSyntaxKey>,
    meta: Vec<(EditorSyntaxKey, EditorSyntaxMeta)>,
    /// Disjoint heap bytes owned by `meta`; each pooled [`SyntaxSession`] holds its own
    /// `procwatch::Lease` on [`SYNTAX_GAUGE`] so session memory is never double-counted.
    meta_gauge: procwatch::Lease,
    web_gen: u64,
}

impl Default for EditorSyntaxCache {
    fn default() -> Self {
        Self {
            pool: SyntaxSessionPool::default(),
            meta: Vec::new(),
            meta_gauge: procwatch::Lease::empty(&SYNTAX_GAUGE),
            web_gen: crate::syntax::builtin_web_generation(),
        }
    }
}

rune_core::tls::thread_local! {
    static EDITOR_SYNTAX_CACHE: RefCell<EditorSyntaxCache> = {
        rune::register_thread_rest_hook(|| with_cache(EditorSyntaxCache::rest));
        rune::register_thread_trim_hook(|| with_cache(EditorSyntaxCache::trim_unused));
        RefCell::new(EditorSyntaxCache::default())
    };
}

fn with_cache(f: fn(&mut EditorSyntaxCache)) {
    EDITOR_SYNTAX_CACHE
        .try_with(|c| {
            if let Ok(mut c) = c.try_borrow_mut() {
                f(&mut c);
            }
        })
        .ok();
}

#[inline]
fn viewport_window(active_line: usize, line_count: usize) -> Range<usize> {
    if line_count == 0 {
        return 0..0;
    }
    let start = active_line.saturating_sub(VIEWPORT_HALF_LINES).min(line_count);
    let end = active_line.saturating_add(VIEWPORT_HALF_LINES).max(start + 1).min(line_count);
    start..end
}

#[inline]
fn pending_cursor(session: &SyntaxSession) -> usize {
    match session.phase() {
        SessionPhase::Pending { next_line, .. } => next_line,
        _ => session.line_count(),
    }
}

/// Byte offset of `next_pending` after splicing `dirty_start..dirty_end`, returning `src.len()` in
/// O(1) when settled (matching `line_byte_offset_in_str(src, line_count)` for all line endings) and
/// advancing locally from the closest preceding splice boundary while still pending.
#[inline]
fn pending_byte_after_splice(
    src: &str,
    pending: bool,
    dirty_start: (usize, usize),
    dirty_end: (usize, usize),
    next_pending: usize,
) -> usize {
    if !pending {
        return src.len();
    }
    if next_pending >= dirty_end.0 {
        line_offset_from(src, dirty_end.0, dirty_end.1, next_pending)
    } else if next_pending >= dirty_start.0 {
        line_offset_from(src, dirty_start.0, dirty_start.1, next_pending)
    } else {
        line_byte_offset_in_str(src, next_pending)
    }
}

/// Resolves incremental syntax spans for a built-in `.language(lang)` [`CodeEditor`].
/// Returns `(spans, pending_tick)` where `pending_tick` is `Some((content_rev, step_seq))`
/// whenever more lines remain pending after this build's [`StepBudget`].
pub(in crate::code_editor) fn resolve_editor_spans(
    edit: &TextEdit,
    lang: &str,
    theme: &SyntaxTheme,
    active_line: usize,
) -> (SharedSpans, Option<(u64, u64)>) {
    let canonical = Lang::from_name_or_auto(lang);
    if canonical == Lang::PLAIN {
        return (SharedSpans::EMPTY, None);
    }
    EDITOR_SYNTAX_CACHE.with_borrow_mut(|cache| cache.resolve(edit, canonical, theme, active_line))
}

impl EditorSyntaxCache {
    fn sync_gauge(&mut self) {
        let slots = self.meta.capacity().saturating_mul(size_of::<(EditorSyntaxKey, EditorSyntaxMeta)>());
        let snaps: usize = self.meta.iter().map(|(_, m)| m.retained_bytes()).sum();
        self.meta_gauge.set(slots.saturating_add(snaps));
    }

    fn finish_op(&mut self) {
        self.pool.enforce_budget();
        self.meta.retain(|(k, _)| self.pool.contains(k));
        if self.meta.is_empty() && self.meta.capacity() > 0 {
            self.meta.shrink_to_fit();
        }
        self.sync_gauge();
    }

    fn meta_index(&self, key: EditorSyntaxKey) -> Option<usize> {
        self.meta.iter().position(|(k, _)| *k == key)
    }

    fn rest(&mut self) {
        self.pool.clear();
        self.meta.clear();
        self.meta.shrink_to_fit();
        self.sync_gauge();
    }

    fn trim_unused(&mut self) {
        self.pool.trim_unused();
        for (_, m) in &mut self.meta {
            m.prev = None;
            m.splice_buf.clear_and_shrink();
        }
        self.finish_op();
    }

    fn resolve(
        &mut self,
        edit: &TextEdit,
        lang: Lang,
        theme: &SyntaxTheme,
        active_line: usize,
    ) -> (SharedSpans, Option<(u64, u64)>) {
        let ready_gen = crate::syntax::builtin_web_generation();
        if ready_gen != self.web_gen {
            self.web_gen = ready_gen;
            self.rest();
        }
        let key = EditorSyntaxKey { model_id: edit.model_id(), lang };
        let rev = edit.content_revision();
        let text_len = edit.text.len();
        let theme_hash = hash_of(*theme);

        // 1. Empty buffer: rotate previous settled snapshot into `prev` for O(1) Undo while
        //    leaving the warm SyntaxSession synced for follow-up edits after Undo.
        if text_len == 0 {
            if let Some(mi) = self.meta_index(key) {
                let m = &mut self.meta[mi].1;
                if m.current.as_ref().is_none_or(|c| c.text_len != 0 || c.content_rev != rev) {
                    m.rotate_current_to_prev();
                    m.splice_buf.clear_and_shrink();
                    m.current = Some(CachedDocSnapshot {
                        content_rev: rev,
                        text_len: 0,
                        text_hash: TextEdit::hash_bytes(b""),
                        theme_hash,
                        settled: true,
                        spans: SharedSpans::EMPTY,
                    });
                    self.sync_gauge();
                }
            }
            return (SharedSpans::EMPTY, None);
        }

        // Verify against a certified snapshot hash when available, or hash live bytes so direct
        // same-length mutations to `pub TextEdit.text` never return stale highlights.
        let text_hash = edit.certified_text_hash().unwrap_or_else(|| TextEdit::hash_bytes(edit.text.as_bytes()));
        let ctx = ResolveCtx { rev, text_len, text_hash, theme, theme_hash, active_line };

        // 2. Settled hit (caret move, blink, scroll) or pending continuation tick on unchanged text.
        if let Some(mi) = self.meta_index(key)
            && let Some(cur) = self.meta[mi].1.current.as_ref()
            && cur.content_rev == rev
            && cur.text_len == text_len
            && cur.text_hash == text_hash
            && cur.theme_hash == theme_hash
        {
            if cur.settled {
                let spans = cur.spans.clone();
                let _ = self.pool.get_mut(&key);
                self.finish_op();
                return (spans, None);
            }
            if self.meta[mi].1.session_rev == rev
                && self.meta[mi].1.session_hash == text_hash
                && self.meta[mi].1.session_len == text_len
            {
                let out = self.step_continuation(key, mi, rev, &edit.text, theme, active_line);
                self.finish_op();
                return out;
            }
        }

        // 3. O(1) Undo/Redo bulk flip against the 1-slot `prev` snapshot ring.
        if let Some(mi) = self.meta_index(key)
            && let Some(prev) = self.meta[mi].1.prev.as_ref()
            && prev.settled
            && prev.text_len == text_len
            && prev.text_hash == text_hash
            && prev.theme_hash == theme_hash
        {
            let m = &mut self.meta[mi].1;
            let mut restored = m.prev.take().expect("checked Some");
            if let Some(old_cur) = m.current.take()
                && old_cur.settled
            {
                m.prev = Some(old_cur);
            }
            m.splice_buf.clear_and_shrink();
            restored.content_rev = rev;
            let spans = restored.spans.clone();
            m.current = Some(restored);
            if m.session_hash == text_hash && m.session_len == text_len {
                m.session_rev = rev;
            }
            let _ = self.pool.get_mut(&key);
            self.finish_op();
            return (spans, None);
        }

        // 4. Theme-only switch on an already-synced warm session: re-theme without re-lexing.
        if let Some(mi) = self.meta_index(key)
            && self.meta[mi].1.session_hash == text_hash
            && self.meta[mi].1.session_len == text_len
            && self.pool.peek(&key).is_some_and(|s| !s.is_evicted() && !s.is_faulted())
        {
            let out = self.retheme_warm(key, mi, &edit.text, ctx);
            self.finish_op();
            return out;
        }

        // 5. Incremental edit via `edit.last_edit()`.
        if let Some(last) = edit.last_edit()
            && last.new_rev == rev
            && last.new_hash == text_hash
            && let Some(mi) = self.meta_index(key)
            && self.meta[mi].1.session_rev == last.prev_rev
            && self.meta[mi].1.session_hash == last.prev_hash
            && self.meta[mi].1.current.as_ref().is_some_and(|c| {
                c.content_rev == last.prev_rev && c.text_hash == last.prev_hash && c.theme_hash == theme_hash
            })
            && let Some(old_end) = (last.at as usize).checked_add(last.removed as usize)
            && let Some(new_end) = (last.at as usize).checked_add(last.inserted as usize)
            && old_end <= self.meta[mi].1.session_len
            && new_end <= text_len
            && edit.text.is_char_boundary(last.at as usize)
            && edit.text.is_char_boundary(new_end)
            && self.pool.peek(&key).is_some_and(|s| !s.is_evicted() && !s.is_faulted())
        {
            let start = last.at as usize;
            if let Some(out) = self.apply_incremental(key, mi, &edit.text, start..old_end, &edit.text[start..new_end], ctx) {
                self.finish_op();
                return out;
            }
        }

        // 6. Cold open or unhinted replace: bounded initial step around active line + continuation.
        let out = self.reset_and_step(key, lang, &edit.text, ctx);
        self.finish_op();
        out
    }

    fn step_continuation(
        &mut self,
        key: EditorSyntaxKey,
        mi: usize,
        rev: u64,
        src: &str,
        theme: &SyntaxTheme,
        active_line: usize,
    ) -> (SharedSpans, Option<(u64, u64)>) {
        let (hint_line, hint_byte) = (self.meta[mi].1.pending_line, self.meta[mi].1.pending_byte);
        let Some(session) = self.pool.get_mut(&key) else { return (SharedSpans::EMPTY, None) };
        if session.is_faulted() || session.is_evicted() {
            self.meta[mi].1.current = None;
            self.meta[mi].1.splice_buf.clear_and_shrink();
            return (SharedSpans::EMPTY, None);
        }
        let lc_before = session.line_count();
        let step_res = session.step(viewport_window(active_line, lc_before), INITIAL_STEP_BUDGET);
        if session.is_faulted() {
            self.meta[mi].1.current = None;
            self.meta[mi].1.splice_buf.clear_and_shrink();
            return (SharedSpans::EMPTY, None);
        }
        let lc = session.line_count();
        let doc_len = session.byte_len();
        let pending = session.is_pending();
        let next_pending = pending_cursor(session);
        let mut old = self.meta[mi].1.current.as_mut().map_or(SharedSpans::EMPTY, |c| std::mem::take(&mut c.spans));
        let (spans, next_byte) = if let Some(settled) = step_res.settled_lines {
            // Decode the full settled range (never truncating to `lines_processed`) so early
            // convergence after a theme switch or pending edit never drops valid suffix highlights.
            let dirty_start = settled.start.min(lc);
            let dirty_end = settled.end.min(lc).max(dirty_start);
            let start_byte = if hint_line == dirty_start {
                hint_byte
            } else {
                line_byte_offset_in_str(src, dirty_start)
            };
            let buf = &mut self.meta[mi].1.splice_buf;
            let out =
                splice_session_lines(session, &mut old, buf, dirty_start..dirty_end, start_byte, 0, doc_len, theme);
            let nb = pending_byte_after_splice(
                src,
                pending,
                (dirty_start, start_byte),
                (dirty_end, out.end_byte),
                next_pending,
            );
            (out.spans, nb)
        } else {
            (old, hint_byte)
        };
        let m = &mut self.meta[mi].1;
        m.pending_line = next_pending;
        m.pending_byte = next_byte;
        if let Some(cur) = m.current.as_mut() {
            cur.spans = spans.clone();
            cur.settled = !pending;
        }
        (spans, m.next_tick(rev, pending))
    }

    fn retheme_warm(
        &mut self,
        key: EditorSyntaxKey,
        mi: usize,
        src: &str,
        ctx: ResolveCtx<'_>,
    ) -> (SharedSpans, Option<(u64, u64)>) {
        let Some(session) = self.pool.get_mut(&key) else { return (SharedSpans::EMPTY, None) };
        if session.is_pending() {
            let lc = session.line_count();
            let _ = session.step(viewport_window(ctx.active_line, lc), INITIAL_STEP_BUDGET);
        }
        if session.is_faulted() {
            self.meta[mi].1.current = None;
            self.meta[mi].1.splice_buf.clear_and_shrink();
            return (SharedSpans::EMPTY, None);
        }
        let pending = session.is_pending();
        let lc = session.line_count();
        let next_pending = pending_cursor(session);
        // Include preserved tokens on untouched pending suffix lines so theme switches while
        // pending never discard trailing highlights.
        let (spans, _) =
            collect_range_spans(session, &mut self.meta[mi].1.splice_buf, 0..lc, 0, true, ctx.theme);
        let next_byte = if pending { line_byte_offset_in_str(src, next_pending) } else { ctx.text_len };
        self.meta[mi].1.commit(ctx, spans, pending, (next_pending, next_byte), false)
    }

    fn apply_incremental(
        &mut self,
        key: EditorSyntaxKey,
        mi: usize,
        src: &str,
        byte_range: Range<usize>,
        inserted: &str,
        ctx: ResolveCtx<'_>,
    ) -> Option<(SharedSpans, Option<(u64, u64)>)> {
        let old_len = self.meta[mi].1.session_len;
        let (hint_line, hint_byte) = (self.meta[mi].1.pending_line, self.meta[mi].1.pending_byte);
        let prev_settled = self.meta[mi].1.current.as_ref().is_some_and(|c| c.settled);
        let session = self.pool.get_mut(&key)?;
        let edit_anchor = byte_range.start;
        let report = session.apply_byte_edit(byte_range, inserted).ok()?;
        if session.is_faulted() {
            self.meta[mi].1.current = None;
            self.meta[mi].1.splice_buf.clear_and_shrink();
            return Some((SharedSpans::EMPTY, None));
        }
        if !report.changed {
            let pending = session.is_pending();
            let m = &mut self.meta[mi].1;
            m.session_rev = ctx.rev;
            let spans = m.current.as_mut().map_or(SharedSpans::EMPTY, |cur| {
                cur.content_rev = ctx.rev;
                cur.spans.clone()
            });
            return Some((spans, m.next_tick(ctx.rev, pending)));
        }
        let edit_start = report.line_changes.first().map_or(0, |c| c.new_lines.start);
        let edit_new_end = report.line_changes.last().map_or(report.line_count, |c| c.new_lines.end);
        let whole_doc = report.line_changes.len() == 1
            && report.line_changes[0].old_lines == (0..report.previous_line_count)
            && report.line_changes[0].new_lines == (0..report.line_count)
            && report.previous_line_count > 1;
        let before = report.next_pending_line.unwrap_or(edit_start);
        let step_res = session.step(viewport_window(ctx.active_line, report.line_count), INITIAL_STEP_BUDGET);
        if session.is_faulted() {
            self.meta[mi].1.current = None;
            self.meta[mi].1.splice_buf.clear_and_shrink();
            return Some((SharedSpans::EMPTY, None));
        }
        let pending = session.is_pending();
        let new_lc = session.line_count();
        let next_pending = pending_cursor(session);
        let (spans, next_byte, rotate_prev) = if !whole_doc {
            let dirty_start = edit_start.min(before).min(new_lc);
            let dirty_end = if prev_settled {
                let tok_end = step_res
                    .settled_lines
                    .as_ref()
                    .map_or(before, |r| r.start.saturating_add(step_res.lines_processed).min(r.end));
                tok_end.max(edit_new_end).min(new_lc).max(dirty_start)
            } else {
                let settled_end = step_res.settled_lines.as_ref().map_or(before, |r| r.end);
                settled_end.max(edit_new_end).min(new_lc).max(dirty_start)
            };
            // Always derive `start_byte` from the widened `EditReport` line (`dirty_start`). Unless
            // `edit_anchor` sits immediately after a standalone `\r` (where splitting a prior `\r\n`
            // widens `edit_start` back to the preceding line), `edit_anchor` lies on `edit_start`, so
            // scanning locally backward by `edit_start - dirty_start` lines avoids walking from 0.
            let start_byte = if dirty_start == 0 {
                0
            } else if dirty_start == hint_line && dirty_start < edit_start {
                hint_byte
            } else {
                let lines_back = edit_start - dirty_start;
                let bytes = src.as_bytes();
                let anchor_on_edit = edit_anchor > 0
                    && edit_anchor <= bytes.len()
                    && (bytes[edit_anchor - 1] != b'\r' || bytes.get(edit_anchor) == Some(&b'\n'));
                if anchor_on_edit && lines_back <= dirty_start {
                    line_start_before(src, edit_anchor, lines_back)
                } else {
                    line_byte_offset_in_str(src, dirty_start)
                }
            };
            let delta = ctx.text_len as isize - old_len as isize;
            // Move `current.spans` out without cloning so unshared equal-span-count edits mutate
            // the backing `Rc<[T]>` directly in place with zero reallocation.
            let mut old_spans =
                self.meta[mi].1.current.as_mut().map_or(SharedSpans::EMPTY, |c| std::mem::take(&mut c.spans));
            let buf = &mut self.meta[mi].1.splice_buf;
            let out = splice_session_lines(
                session,
                &mut old_spans,
                buf,
                dirty_start..dirty_end,
                start_byte,
                delta,
                old_len,
                ctx.theme,
            );
            let nb = pending_byte_after_splice(
                src,
                pending,
                (dirty_start, start_byte),
                (dirty_end, out.end_byte),
                next_pending,
            );
            if !out.mutated_in_place
                && let Some(cur) = self.meta[mi].1.current.as_mut()
            {
                cur.spans = old_spans;
            }
            (out.spans, nb, !out.mutated_in_place)
        } else {
            let (s, end_b) = collect_range_spans(
                session,
                &mut self.meta[mi].1.splice_buf,
                0..next_pending,
                0,
                false,
                ctx.theme,
            );
            (s, end_b, true)
        };
        Some(self.meta[mi].1.commit(ctx, spans, pending, (next_pending, next_byte), rotate_prev))
    }

    fn reset_and_step(
        &mut self,
        key: EditorSyntaxKey,
        lang: Lang,
        src: &str,
        ctx: ResolveCtx<'_>,
    ) -> (SharedSpans, Option<(u64, u64)>) {
        let session = self.pool.open_with_config(key, Some(lang.name()), src, SessionConfig::default());
        let lc = session.line_count();
        let _ = session.step(viewport_window(ctx.active_line, lc), INITIAL_STEP_BUDGET);
        if session.is_faulted() {
            if let Some(mi) = self.meta_index(key) {
                self.meta[mi].1.current = None;
                self.meta[mi].1.splice_buf.clear_and_shrink();
            }
            return (SharedSpans::EMPTY, None);
        }
        let pending = session.is_pending();
        let next_pending = pending_cursor(session);
        let mi = match self.meta.iter().position(|(k, _)| *k == key) {
            Some(i) => i,
            None => {
                self.meta.push((key, EditorSyntaxMeta::new(ctx.rev, ctx.text_hash, ctx.text_len)));
                self.meta.len() - 1
            }
        };
        let (spans, end_b) =
            collect_range_spans(session, &mut self.meta[mi].1.splice_buf, 0..next_pending, 0, false, ctx.theme);
        self.meta[mi].1.commit(ctx, spans, pending, (next_pending, end_b), true)
    }
}

#[cfg(test)]
pub(in crate::code_editor) fn rest_editor_syntax_cache() { with_cache(EditorSyntaxCache::rest); }

#[cfg(test)]
pub(in crate::code_editor) fn trim_editor_syntax_cache() { with_cache(EditorSyntaxCache::trim_unused); }

#[cfg(test)]
pub(in crate::code_editor) fn peek_editor_spans(
    edit: &TextEdit,
    lang: &str,
    theme: &SyntaxTheme,
) -> Option<(SharedSpans, bool)> {
    let canonical = Lang::from_name_or_auto(lang);
    if canonical == Lang::PLAIN {
        return Some((SharedSpans::EMPTY, true));
    }
    let key = EditorSyntaxKey { model_id: edit.model_id(), lang: canonical };
    let rev = edit.content_revision();
    let text_len = edit.text.len();
    let text_hash = edit.certified_text_hash().unwrap_or_else(|| TextEdit::hash_bytes(edit.text.as_bytes()));
    let theme_hash = hash_of(*theme);
    EDITOR_SYNTAX_CACHE.with_borrow(|c| {
        let mi = c.meta_index(key)?;
        let cur = c.meta[mi].1.current.as_ref()?;
        (cur.content_rev == rev
            && cur.text_len == text_len
            && cur.text_hash == text_hash
            && cur.theme_hash == theme_hash)
            .then(|| (cur.spans.clone(), cur.settled))
    })
}

#[cfg(test)]
pub(in crate::code_editor) fn editor_syntax_cache_stats() -> (usize, usize, usize, usize) {
    EDITOR_SYNTAX_CACHE.with_borrow(|c| {
        let has_prev = c.meta.iter().filter(|(_, m)| m.prev.is_some()).count();
        (c.pool.len(), c.pool.total_bytes(), c.meta_gauge.bytes(), has_prev)
    })
}

#[cfg(test)]
pub(super) fn editor_syntax_splice_buf_bytes() -> usize {
    EDITOR_SYNTAX_CACHE.with_borrow(|c| c.meta.iter().map(|(_, m)| m.splice_buf.capacity_bytes()).sum())
}