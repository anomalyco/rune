//! `const` row-deduplicated Chromium/Blink ASCII line-break override table.
//!
//! Mirrors Blink's `LazyLineBreakIterator::NextBreakablePosition`:
//! - `' '` followed by non-space always yields a break opportunity (overriding UAX #14 LB13
//!   before `}`, `)`, `,`, etc.).
//! - `'-'` followed by an ASCII digit allows a break iff `before_before` is ASCII alphanumeric
//!   (`"a-1"` wraps after `-`, `" -1"` / `"-1"` does not).
//! - Printable ASCII pairs `0x21..=0x7F` consult a 5-row compressed bitset table.

#![forbid(unsafe_code)]

use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, Ordering};

static UNICODE_LINE_BREAKS: AtomicBool = AtomicBool::new(false);

/// Enables or disables pure Unicode (UAX #14) line breaking for the whole process, skipping
/// Chromium/Blink's ASCII line-break override table on both full and ASCII fast paths.
///
/// Defaults to `false` (Chromium's ASCII overrides enabled, matching the web). Call before
/// laying out text so previously cached layouts are not reused under the old rule.
pub fn set_unicode_line_breaks(enabled: bool) {
    UNICODE_LINE_BREAKS.store(enabled, Ordering::Relaxed);
}

/// Returns whether pure Unicode (UAX #14) line breaking is enabled
/// (see [`set_unicode_line_breaks`]).
#[inline]
pub fn unicode_line_breaks() -> bool {
    UNICODE_LINE_BREAKS.load(Ordering::Relaxed)
}

/// Looks up Chromium/Blink's ASCII line-break override for `(before_before, before, after)`.
///
/// Returns `Some(true)` to force a break, `Some(false)` to suppress it, or `None` to defer to
/// UAX #14 ICU line segmentation.
#[inline]
pub const fn chromium_break_override(
    before_before: Option<char>,
    before: char,
    after: char,
) -> Option<bool> {
    if before == ' ' && after != ' ' {
        return Some(true);
    }
    if before == '-' && after.is_ascii_digit() {
        return Some(match before_before {
            Some(c) => c.is_ascii_alphanumeric(),
            None => false,
        });
    }
    CHROMIUM_TABLE.lookup(before, after)
}

static CHROMIUM_TABLE: AsciiLineBreakTable<5> = AsciiLineBreakTableBuilder::chromium().build::<5>();

#[derive(Clone, Copy, Debug)]
struct Row {
    overridden: u128,
    allow: u128,
}

/// Row-deduplicated `const` ASCII `(before, after)` line-break override table.
#[derive(Clone, Debug)]
pub struct AsciiLineBreakTable<const N: usize> {
    row_of: [u8; 128],
    rows: [Row; N],
}

impl<const N: usize> AsciiLineBreakTable<N> {
    #[inline]
    pub const fn lookup(&self, before: char, after: char) -> Option<bool> {
        let (b, a) = (before as u32, after as u32);
        if b >= 128 || a >= 128 {
            return None;
        }
        let row = &self.rows[self.row_of[b as usize] as usize];
        let bit = 1_u128 << a;
        if (row.overridden & bit) == 0 {
            return None;
        }
        Some((row.allow & bit) != 0)
    }
}

struct AsciiLineBreakTableBuilder {
    overridden: [u128; 128],
    allow: [u128; 128],
}

impl AsciiLineBreakTableBuilder {
    const fn new() -> Self {
        Self { overridden: [0; 128], allow: [0; 128] }
    }

    const fn with_pairs(
        mut self,
        before: RangeInclusive<char>,
        after: RangeInclusive<char>,
        allow_break: bool,
    ) -> Self {
        let mut b = *before.start() as u32;
        while b <= *before.end() as u32 {
            let mut a = *after.start() as u32;
            while a <= *after.end() as u32 {
                let bit = 1_u128 << a;
                self.overridden[b as usize] |= bit;
                if allow_break {
                    self.allow[b as usize] |= bit;
                } else {
                    self.allow[b as usize] &= !bit;
                }
                a += 1;
            }
            b += 1;
        }
        self
    }

    const fn build<const N: usize>(&self) -> AsciiLineBreakTable<N> {
        let mut rows = [Row { overridden: 0, allow: 0 }; N];
        let mut len = 1_usize;
        let mut row_of = [0_u8; 128];
        let mut b = 0;
        while b < 128 {
            let (ov, al) = (self.overridden[b], self.allow[b]);
            let mut idx = 0;
            let mut found = usize::MAX;
            while idx < len {
                if rows[idx].overridden == ov && rows[idx].allow == al {
                    found = idx;
                    break;
                }
                idx += 1;
            }
            let r = if found != usize::MAX {
                found
            } else {
                assert!(len < N, "row-deduplicated table overflow");
                rows[len] = Row { overridden: ov, allow: al };
                len += 1;
                len - 1
            };
            row_of[b] = r as u8;
            b += 1;
        }
        assert!(len == N, "unused rows in AsciiLineBreakTable");
        AsciiLineBreakTable { row_of, rows }
    }

    const fn chromium() -> Self {
        const ALL: RangeInclusive<char> = '!'..='\u{7F}';
        Self::new()
            .with_pairs(ALL, ALL, false)
            .with_pairs(ALL, '('..='(', true)
            .with_pairs(ALL, '<'..='<', true)
            .with_pairs(ALL, '['..='[', true)
            .with_pairs(ALL, '{'..='{', true)
            .with_pairs('-'..='-', ALL, true)
            .with_pairs('?'..='?', ALL, true)
            .with_pairs('-'..='-', '$'..='$', false)
            .with_pairs(ALL, '!'..='!', false)
            .with_pairs('?'..='?', '"'..='"', false)
            .with_pairs('?'..='?', '\''..='\'', false)
            .with_pairs(ALL, ')'..=')', false)
            .with_pairs(ALL, ','..=',', false)
            .with_pairs(ALL, '.'..='.', false)
            .with_pairs(ALL, '/'..='/', false)
            .with_pairs('-'..='-', '0'..='9', false)
            .with_pairs(ALL, ':'..=':', false)
            .with_pairs(ALL, ';'..=';', false)
            .with_pairs(ALL, '?'..='?', false)
            .with_pairs(ALL, ']'..=']', false)
            .with_pairs(ALL, '}'..='}', false)
            .with_pairs('$'..='$', ALL, false)
            .with_pairs('\''..='\'', ALL, false)
            .with_pairs('('..='(', ALL, false)
            .with_pairs('/'..='/', ALL, false)
            .with_pairs('0'..='9', ALL, false)
            .with_pairs('<'..='<', ALL, false)
            .with_pairs('@'..='@', ALL, false)
            .with_pairs('A'..='Z', ALL, false)
            .with_pairs('['..='[', ALL, false)
            .with_pairs('^'..='`', ALL, false)
            .with_pairs('a'..='z', ALL, false)
            .with_pairs('{'..='{', ALL, false)
            .with_pairs('\u{7F}'..='\u{7F}', ALL, false)
    }
}