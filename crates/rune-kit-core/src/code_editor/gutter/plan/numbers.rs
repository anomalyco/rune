//! Safe carry-increment ASCII decimal line-number formatting and O(log10(n)) active-line byte
//! range arithmetic for [`super::GutterPlan`].

use std::ops::Range;

/// Computes the exact byte range of 0-based line `active_vis` in a uniform `first_line..`
/// newline-separated decimal gutter string in `O(log10(line))` without allocating `num_ranges`.
pub(in crate::code_editor::gutter) fn uniform_gutter_num_range(first_line: usize, active_vis: usize) -> Range<usize> {
    let target = first_line.saturating_add(active_vis);
    let mut byte_off = 0usize;
    let mut cur = first_line;
    let mut digits = 1usize;
    let mut tier_end = 10usize;
    while cur < target {
        while cur >= tier_end {
            digits += 1;
            match tier_end.checked_mul(10) {
                Some(next) => tier_end = next,
                None => {
                    tier_end = usize::MAX;
                    break;
                }
            }
        }
        let end = target.min(tier_end);
        let count = end - cur;
        byte_off = byte_off.saturating_add(count.saturating_mul(digits + 1));
        cur = end;
        if tier_end == usize::MAX {
            break;
        }
    }
    while target >= tier_end && tier_end < usize::MAX {
        digits += 1;
        tier_end = tier_end.checked_mul(10).unwrap_or(usize::MAX);
    }
    byte_off..byte_off.saturating_add(digits)
}

/// Reusable carry-increment ASCII decimal cursor backed by a 21-byte stack buffer
/// (`buf[start..20]` holds the digits; `buf[20]` is always `b'\n'`).
pub(in crate::code_editor::gutter) struct DecimalCursor {
    buf: [u8; 21],
    start: usize,
    value: usize,
}

impl DecimalCursor {
    /// Formats `n` once into the fixed stack buffer.
    #[inline]
    pub(in crate::code_editor::gutter) fn new(n: usize) -> Self {
        let mut cursor = Self { buf: [0u8; 21], start: 20, value: 0 };
        cursor.buf[20] = b'\n';
        cursor.set(n);
        cursor
    }

    /// Re-formats the cursor to `n`.
    #[inline]
    pub(in crate::code_editor::gutter) fn set(&mut self, mut n: usize) {
        self.value = n;
        let mut idx = 20;
        loop {
            idx -= 1;
            self.buf[idx] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        self.start = idx;
    }

    /// ASCII decimal bytes of the current number (without trailing newline).
    #[inline]
    pub(in crate::code_editor::gutter) fn digits(&self) -> &[u8] {
        &self.buf[self.start..20]
    }

    /// ASCII decimal bytes of the current number followed by `b'\n'`.
    #[inline]
    pub(in crate::code_editor::gutter) fn line_bytes(&self) -> &[u8] {
        &self.buf[self.start..21]
    }

    #[inline]
    fn ones_digit(&self) -> u8 {
        self.buf[19]
    }

    /// Advances the formatted decimal value by 1 using right-to-left carry propagation.
    #[inline]
    pub(in crate::code_editor::gutter) fn increment(&mut self) {
        debug_assert!(self.value < usize::MAX);
        self.value += 1;
        let mut i = 19;
        loop {
            if self.buf[i] < b'9' {
                self.buf[i] += 1;
                return;
            }
            self.buf[i] = b'0';
            if i == self.start {
                self.start -= 1;
                self.buf[self.start] = b'1';
                return;
            }
            i -= 1;
        }
    }

    /// Advances a `...0`-ending value by 10 using carry propagation from the tens digit.
    #[inline]
    fn increment_by_ten(&mut self) {
        debug_assert_eq!(self.buf[19], b'0');
        debug_assert!(self.value <= usize::MAX - 10);
        self.value += 10;
        if self.start == 19 {
            self.start = 18;
            self.buf[18] = b'1';
            return;
        }
        let mut i = 18;
        loop {
            if self.buf[i] < b'9' {
                self.buf[i] += 1;
                return;
            }
            self.buf[i] = b'0';
            if i == self.start {
                self.start -= 1;
                self.buf[self.start] = b'1';
                return;
            }
            i -= 1;
        }
    }

    /// Advances to `target`, using O(1) carry-increment for consecutive lines and re-formatting
    /// only across folded line jumps or saturated values.
    #[inline]
    pub(in crate::code_editor::gutter) fn advance_to(&mut self, target: usize) {
        if target == self.value {
            return;
        }
        if self.value.checked_add(1) == Some(target) {
            self.increment();
        } else {
            self.set(target);
        }
    }
}

/// Formats `vis_count` consecutive newline-separated decimal line numbers starting at `first_line`
/// using carry-increment 10-line `[u8; 210]` stack tiles and a single `String::from_utf8` pass.
pub(in crate::code_editor::gutter) fn format_uniform_gutter_numbers(first_line: usize, vis_count: usize) -> String {
    if vis_count == 0 {
        return String::new();
    }
    let text_bytes = uniform_gutter_num_range(first_line, vis_count - 1).end;
    let mut out = Vec::with_capacity(text_bytes);
    let mut cursor = DecimalCursor::new(first_line);
    let mut rem = vis_count;

    // Emit leading lines one at a time until the ones digit aligns on '0' or rem <= 10.
    while rem > 10 && cursor.ones_digit() != b'0' {
        out.extend_from_slice(cursor.line_bytes());
        cursor.increment();
        rem -= 1;
    }

    // Stamp 10-line stack tiles (`...0\n` .. `...9\n`) in one contiguous slice copy per decade.
    let mut tile = [0u8; 210];
    while rem > 10 {
        let line_len = 21 - cursor.start;
        let prefix_len = line_len - 2;
        let prefix = &cursor.buf[cursor.start..19];
        let mut off = 0usize;
        for d in b'0'..=b'9' {
            tile[off..off + prefix_len].copy_from_slice(prefix);
            tile[off + prefix_len] = d;
            tile[off + prefix_len + 1] = b'\n';
            off += line_len;
        }
        out.extend_from_slice(&tile[..off]);
        cursor.increment_by_ten();
        rem -= 10;
    }

    // Emit the remaining 1..=10 lines; the final line omits the trailing '\n'.
    while rem > 1 {
        out.extend_from_slice(cursor.line_bytes());
        cursor.increment();
        rem -= 1;
    }
    out.extend_from_slice(cursor.digits());
    debug_assert_eq!(out.len(), text_bytes);
    String::from_utf8(out).expect("decimal gutter digits and newlines are valid ASCII")
}
