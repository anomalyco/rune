//! Linear-time CommonMark §6.2 / GFM §6.5 emphasis and strikethrough delimiter stack.

use alloc::vec::Vec;

use crate::event::TagEnd;
use crate::util::{
    is_cjk_char, is_cjk_close_punctuation, is_unicode_punctuation, is_unicode_whitespace,
};

use super::Tok;

/// Sentinel arena index marking an empty or terminated [`DelimList`].
const NONE: u32 = u32::MAX;

/// A matched emphasis, strong, or strikethrough boundary attached to a delimiter token.
#[derive(Clone, Copy, Debug)]
pub(super) struct DelimTag {
    pub(super) end: TagEnd,
    pub(super) full_start: usize,
    pub(super) full_end: usize,
    pub(super) delim_start: usize,
    pub(super) delim_end: usize,
}

/// Flat arena node storing a [`DelimTag`] and intrusive singly-linked `next` index.
///
/// Storing `next: u32` next to `end: TagEnd` fits the link inside the tail padding after the four
/// `usize` offsets on 64-bit targets (`40` bytes, matching [`DelimTag`]).
#[derive(Clone, Copy, Debug)]
pub(super) struct DelimTagNode {
    full_start: usize,
    full_end: usize,
    delim_start: usize,
    delim_end: usize,
    next: u32,
    end: TagEnd,
}

/// Compact 8-byte `Copy` handle to an intrusive singly-linked list of [`DelimTag`]s backed by a
/// flat `Vec<DelimTagNode>` arena.
///
/// `after_open` uses `O(1)` [`Self::push_front`] so forward iteration emits tags in reverse match
/// order; `before_close` uses `O(1)` [`Self::push_back`] so forward iteration emits tags in match
/// order, even when pushes to distinct delimiter tokens interleave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DelimList {
    head: u32,
    tail: u32,
}

impl DelimList {
    pub(super) const EMPTY: Self = Self {
        head: NONE,
        tail: NONE,
    };

    #[inline]
    pub(super) fn push_front(&mut self, arena: &mut Vec<DelimTagNode>, tag: DelimTag) {
        let Some(idx) = next_tag_index(arena.len()) else {
            return;
        };
        arena.push(DelimTagNode {
            full_start: tag.full_start,
            full_end: tag.full_end,
            delim_start: tag.delim_start,
            delim_end: tag.delim_end,
            next: self.head,
            end: tag.end,
        });
        if self.head == NONE {
            self.tail = idx;
        }
        self.head = idx;
    }

    #[inline]
    pub(super) fn push_back(&mut self, arena: &mut Vec<DelimTagNode>, tag: DelimTag) {
        let Some(idx) = next_tag_index(arena.len()) else {
            return;
        };
        arena.push(DelimTagNode {
            full_start: tag.full_start,
            full_end: tag.full_end,
            delim_start: tag.delim_start,
            delim_end: tag.delim_end,
            next: NONE,
            end: tag.end,
        });
        if self.tail == NONE {
            self.head = idx;
        } else {
            arena[self.tail as usize].next = idx;
        }
        self.tail = idx;
    }

    #[inline]
    pub(super) fn iter(self, arena: &[DelimTagNode]) -> DelimListIter<'_> {
        DelimListIter {
            arena,
            cur: self.head,
        }
    }
}

pub(super) struct DelimListIter<'a> {
    arena: &'a [DelimTagNode],
    cur: u32,
}

impl Iterator for DelimListIter<'_> {
    type Item = DelimTag;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.cur == NONE {
            return None;
        }
        let node = self.arena[self.cur as usize];
        self.cur = node.next;
        Some(DelimTag {
            end: node.end,
            full_start: node.full_start,
            full_end: node.full_end,
            delim_start: node.delim_start,
            delim_end: node.delim_end,
        })
    }
}

#[inline]
pub(super) fn next_tag_index(len: usize) -> Option<u32> {
    let idx = u32::try_from(len).ok()?;
    (idx < NONE).then_some(idx)
}

#[derive(Clone, Copy, Debug)]
struct DelimEntry {
    tok_idx: usize,
    ch: u8,
    count: usize,
    orig_len: usize,
    can_open: bool,
    can_close: bool,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Computes CommonMark §6.2 `(can_open, can_close)` flanking flags for `buf[start..end]`.
pub(super) fn flanking_flags(buf: &str, ch: u8, start: usize, end: usize) -> (bool, bool) {
    let before = if start == 0 {
        '\n'
    } else {
        buf[..start].chars().next_back().unwrap_or('\n')
    };
    let after = if end >= buf.len() {
        '\n'
    } else {
        buf[end..].chars().next().unwrap_or('\n')
    };
    let before_ws = is_unicode_whitespace(before);
    let after_ws = is_unicode_whitespace(after);
    let before_punct = !before_ws && is_unicode_punctuation(before);
    let after_punct = !after_ws && is_unicode_punctuation(after);
    let left = !after_ws && (!after_punct || before_ws || before_punct);
    // CJK writing omits spaces after closing/separating punctuation, so allow `*` and `~`
    // runs to close directly after CJK/fullwidth punctuation (and typographic closing
    // quotes/dashes/ellipsis when followed by a CJK character) without altering ASCII rules.
    let cjk_close = before_punct
        && !before.is_ascii()
        && ch != b'_'
        && (is_cjk_close_punctuation(before)
            || (matches!(before, '\u{2014}' | '\u{2019}' | '\u{201D}' | '\u{2026}')
                && is_cjk_char(after)));
    let right = !before_ws && (!before_punct || after_ws || after_punct || cjk_close);
    match ch {
        b'_' => (left && (!right || before_punct), right && (!left || after_punct)),
        _ => (left, right),
    }
}

/// Arena-backed intrusive doubly-linked stack of active inline delimiter runs.
#[derive(Default)]
pub(super) struct DelimStack {
    entries: Vec<DelimEntry>,
    head: Option<usize>,
    tail: Option<usize>,
}

impl DelimStack {
    /// Resets the stack for reuse across inline parses while retaining arena capacity.
    #[inline]
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.head = None;
        self.tail = None;
    }

    #[cfg(test)]
    pub(super) fn entries_addr_cap(&self) -> (usize, usize) {
        (self.entries.as_ptr().addr(), self.entries.capacity())
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.head.is_none() && self.tail.is_none()
    }

    #[inline]
    pub(super) fn tail(&self) -> Option<usize> {
        self.tail
    }

    pub(super) fn push(
        &mut self,
        tok_idx: usize,
        ch: u8,
        count: usize,
        can_open: bool,
        can_close: bool,
    ) {
        let idx = self.entries.len();
        let prev = self.tail;
        self.entries.push(DelimEntry {
            tok_idx,
            ch,
            count,
            orig_len: count,
            can_open,
            can_close,
            prev,
            next: None,
        });
        if let Some(p) = prev {
            self.entries[p].next = Some(idx);
        } else {
            self.head = Some(idx);
        }
        self.tail = Some(idx);
    }

    fn unlink(&mut self, idx: usize) {
        let entry = self.entries[idx];
        if let Some(p) = entry.prev {
            self.entries[p].next = entry.next;
        } else {
            self.head = entry.next;
        }
        if let Some(n) = entry.next {
            self.entries[n].prev = entry.prev;
        } else {
            self.tail = entry.prev;
        }
        self.entries[idx].prev = None;
        self.entries[idx].next = None;
    }

    /// Drops all delimiters strictly above `bottom` in `O(1)` (called when closing a link).
    pub(super) fn remove_above(&mut self, bottom: Option<usize>) {
        if let Some(b) = bottom {
            self.entries[b].next = None;
            self.tail = Some(b);
        } else {
            self.head = None;
            self.tail = None;
        }
    }

    /// Resolves emphasis, strong, and strikethrough pairs strictly above `stack_bottom`.
    ///
    /// Uses `openers_bottom` keyed by `(delimiter, orig_len % 3, can_open)` and monotonic
    /// arena indices so every delimiter is visited a constant number of times (`O(n)`).
    pub(super) fn process(
        &mut self,
        toks: &mut [Tok],
        delim_tags: &mut Vec<DelimTagNode>,
        stack_bottom: Option<usize>,
    ) {
        let mut closer_opt = match stack_bottom {
            Some(b) => self.entries[b].next,
            None => self.head,
        };
        if closer_opt.is_none() {
            return;
        }
        let mut openers_bottom = [stack_bottom; 18];
        while let Some(closer_idx) = closer_opt {
            let closer = self.entries[closer_idx];
            if !closer.can_close {
                closer_opt = closer.next;
                continue;
            }
            let slot = opener_slot(closer.ch, closer.orig_len, closer.can_open);
            let limit = openers_bottom[slot];
            let mut found = None;
            let mut scan = closer.prev;
            while let Some(op_idx) = scan {
                if at_or_before(op_idx, stack_bottom) || at_or_before(op_idx, limit) {
                    break;
                }
                let op = self.entries[op_idx];
                if op.can_open && op.ch == closer.ch && can_match(op, closer) {
                    found = Some(op_idx);
                    break;
                }
                scan = op.prev;
            }
            if let Some(op_idx) = found {
                // Ensure room for both `u32`-indexed nodes (`0..NONE`) before mutating either
                // token so matched opener/closer pairs stay balanced even on huge inputs.
                if next_tag_index(delim_tags.len().saturating_add(1)).is_none() {
                    break;
                }
                let op = self.entries[op_idx];
                let use_delims = if closer.ch == b'~' {
                    closer.orig_len
                } else if op.count >= 2 && closer.count >= 2 {
                    2
                } else {
                    1
                };
                let end_tag = if closer.ch == b'~' {
                    TagEnd::Strikethrough
                } else if use_delims == 2 {
                    TagEnd::Strong
                } else {
                    TagEnd::Emphasis
                };
                self.entries[op_idx].count -= use_delims;
                self.entries[closer_idx].count -= use_delims;

                let op_rem_end = match &toks[op.tok_idx] {
                    Tok::Delim { rem_end, .. } => *rem_end,
                    _ => 0,
                };
                let cl_rem_start = match &toks[closer.tok_idx] {
                    Tok::Delim { rem_start, .. } => *rem_start,
                    _ => 0,
                };
                let full_start = op_rem_end.saturating_sub(use_delims);
                let full_end = cl_rem_start + use_delims;
                if let Tok::Delim {
                    rem_end,
                    after_open,
                    ..
                } = &mut toks[op.tok_idx]
                {
                    *rem_end = full_start;
                    after_open.push_front(
                        delim_tags,
                        DelimTag {
                            end: end_tag,
                            full_start,
                            full_end,
                            delim_start: full_start,
                            delim_end: op_rem_end,
                        },
                    );
                }
                if let Tok::Delim {
                    rem_start,
                    before_close,
                    ..
                } = &mut toks[closer.tok_idx]
                {
                    *rem_start = full_end;
                    before_close.push_back(
                        delim_tags,
                        DelimTag {
                            end: end_tag,
                            full_start,
                            full_end,
                            delim_start: cl_rem_start,
                            delim_end: full_end,
                        },
                    );
                }

                // Unlink every delimiter strictly between opener and closer in O(1).
                self.entries[op_idx].next = Some(closer_idx);
                self.entries[closer_idx].prev = Some(op_idx);

                if self.entries[op_idx].count == 0 {
                    self.unlink(op_idx);
                }
                if self.entries[closer_idx].count == 0 {
                    let next = self.entries[closer_idx].next;
                    self.unlink(closer_idx);
                    closer_opt = next;
                }
            } else {
                if let Some(prev) = closer.prev {
                    openers_bottom[slot] = Some(openers_bottom[slot].map_or(prev, |c| c.max(prev)));
                }
                let next = closer.next;
                if !closer.can_open {
                    self.unlink(closer_idx);
                }
                closer_opt = next;
            }
        }
    }
}

#[inline]
fn at_or_before(idx: usize, limit: Option<usize>) -> bool {
    limit.is_some_and(|l| idx <= l)
}

#[inline]
fn opener_slot(ch: u8, orig_len: usize, can_open: bool) -> usize {
    let kind = match ch {
        b'*' => 0,
        b'_' => 1,
        _ => 2,
    };
    kind * 6 + (orig_len % 3) * 2 + usize::from(can_open)
}

#[inline]
fn can_match(op: DelimEntry, closer: DelimEntry) -> bool {
    if op.ch == b'~' {
        return op.orig_len == closer.orig_len;
    }
    if (op.can_close || closer.can_open)
        && (op.orig_len + closer.orig_len) % 3 == 0
        && (op.orig_len % 3 != 0 || closer.orig_len % 3 != 0)
    {
        return false;
    }
    true
}
