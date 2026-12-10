//! Compact `Copy` stack of active nested list-item content indents paired with blockquote depth.

/// Maximum blockquote depth tracked per packed `ListStack` entry (5 bits).
const MAX_PACKED_QUOTES: u8 = 31;

/// Maximum list-item content column tracked per packed `ListStack` entry (11 bits).
const MAX_PACKED_INDENT: u16 = 2047;

/// Fixed-capacity stack of active nested list items (`(quotes: 5 bits, indent: 11 bits)`).
///
/// Tracks up to 3 nested list levels exactly inside 8 bytes (`Copy`, zero heap allocation). When
/// nesting exceeds 3 lists or `indent > 2047` / `quotes > 31`, `len == OVERFLOW` marks
/// conservative overflow so deeply nested list items never false-negative as 4-space indented code.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ListStack {
    entries: [u16; 3],
    len: u8,
}

impl ListStack {
    const OVERFLOW: u8 = 4;

    #[inline]
    const fn pack(quotes: u8, indent: u16) -> u16 {
        ((quotes as u16) << 11) | (indent & MAX_PACKED_INDENT)
    }

    #[inline]
    const fn unpack(entry: u16) -> (u8, u16) {
        ((entry >> 11) as u8, entry & MAX_PACKED_INDENT)
    }

    #[inline]
    const fn is_overflow(self) -> bool {
        self.len >= Self::OVERFLOW
    }

    #[inline]
    pub(super) fn push(&mut self, quotes: u8, indent: u16) {
        if self.is_overflow() {
            return;
        }
        if quotes > MAX_PACKED_QUOTES || indent > MAX_PACKED_INDENT {
            self.len = Self::OVERFLOW;
            return;
        }
        let idx = self.len as usize;
        if idx < self.entries.len() {
            self.entries[idx] = Self::pack(quotes, indent);
            self.len += 1;
        } else {
            self.len = Self::OVERFLOW;
        }
    }

    #[inline]
    fn top(self) -> Option<(u8, u16)> {
        if self.len == 0 || self.is_overflow() {
            None
        } else {
            Some(Self::unpack(self.entries[(self.len - 1) as usize]))
        }
    }

    /// Pops list items opened inside deeper blockquotes (`eq > quotes`) or requiring more
    /// indentation at `quotes` (`eq == quotes && ei > col`).
    #[inline]
    pub(super) fn pop_to(&mut self, quotes: u8, col: u16) {
        if self.is_overflow() {
            if quotes == 0 && col == 0 {
                self.len = 0;
            }
            return;
        }
        while self.len > 0 {
            let (eq, ei) = Self::unpack(self.entries[(self.len - 1) as usize]);
            if eq > quotes || (eq == quotes && ei > col) {
                self.len -= 1;
            } else {
                break;
            }
        }
    }

    /// Columns past the innermost list item at `quotes` (or `rel_indent` when none is active at
    /// `quotes`). Returns `0` under overflow so deeply nested lists stay conservative.
    #[inline]
    pub(super) fn effective_rel(self, quotes: u8, col: u16, rel_indent: u8) -> u8 {
        if self.is_overflow() {
            return 0;
        }
        match self.top() {
            Some((eq, ei)) if eq == quotes && col >= ei => {
                let d = col - ei;
                if d > u8::MAX as u16 { u8::MAX } else { d as u8 }
            }
            _ => rel_indent,
        }
    }

    /// Required column to remain inside the innermost list item at `quotes`, if any.
    #[inline]
    pub(super) fn active_indent_at(self, quotes: u8) -> Option<u16> {
        match self.top() {
            Some((eq, ei)) if eq == quotes => Some(ei),
            _ => None,
        }
    }
}
