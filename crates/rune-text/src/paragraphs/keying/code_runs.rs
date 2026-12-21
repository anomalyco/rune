//! Amortized `O(1)` lookup of contiguous [`Block::Code`] run digit counts.

#![forbid(unsafe_code)]

use crate::{Block, code_digits_for_count};

/// Caches the most recently resolved contiguous [`Block::Code`] run so sequential paragraph walks
/// compute line-number gutter digits in `O(N)` total time instead of rescanning the full run on
/// every line (`O(N^2)`).
///
/// Non-monotonic callers remain exact: any index outside the cached half-open
/// `[run_start, run_end)` interval recomputes the enclosing run, matching
/// [`crate::code_run_digits`] bit-for-bit (including non-code and out-of-bounds indices, which
/// return `code_digits_for_count(1)`).
#[derive(Clone, Copy, Debug)]
pub(in crate::paragraphs) struct CodeRunCursor<'a> {
    blocks: &'a [Block],
    run_start: usize,
    run_end: usize,
    digits: u8,
}

impl<'a> CodeRunCursor<'a> {
    #[inline]
    pub(in crate::paragraphs) const fn new(blocks: &'a [Block]) -> Self {
        Self { blocks, run_start: 0, run_end: 0, digits: 0 }
    }

    /// Returns the line-number digit count for the contiguous [`Block::Code`] run containing
    /// `idx`, matching [`crate::code_run_digits`].
    #[inline]
    pub(in crate::paragraphs) fn digits_at(&mut self, idx: usize) -> u8 {
        if idx >= self.run_start && idx < self.run_end {
            return self.digits;
        }
        self.resolve_run(idx)
    }

    #[inline(never)]
    fn resolve_run(&mut self, idx: usize) -> u8 {
        if self.blocks.get(idx).copied() != Some(Block::Code) {
            return code_digits_for_count(1);
        }
        let mut start = idx;
        while start > 0 && self.blocks[start - 1] == Block::Code {
            start -= 1;
        }
        let mut end = idx + 1;
        while end < self.blocks.len() && self.blocks[end] == Block::Code {
            end += 1;
        }
        let digits = code_digits_for_count(end - start);
        self.run_start = start;
        self.run_end = end;
        self.digits = digits;
        digits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_matches_oracle(blocks: &[Block]) {
        let mut forward = CodeRunCursor::new(blocks);
        for idx in 0..=blocks.len() {
            assert_eq!(forward.digits_at(idx), crate::code_run_digits(blocks, idx), "fwd {idx}");
        }
        assert_eq!(forward.digits_at(usize::MAX), crate::code_run_digits(blocks, usize::MAX));
        let mut backward = CodeRunCursor::new(blocks);
        for idx in (0..=blocks.len()).rev() {
            assert_eq!(backward.digits_at(idx), crate::code_run_digits(blocks, idx), "rev {idx}");
        }
        let mut jump = CodeRunCursor::new(blocks);
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let span = blocks.len() + 2;
        for _ in 0..256 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let idx = (state as usize) % span;
            assert_eq!(jump.digits_at(idx), crate::code_run_digits(blocks, idx), "jump {idx}");
        }
    }

    #[test]
    fn matches_code_run_digits_across_boundaries() {
        assert_matches_oracle(&[]);
        for len in [1, 9, 10, 99, 100] {
            assert_matches_oracle(&vec![Block::Code; len]);
        }
        let mut mixed = vec![Block::Paragraph, Block::Quote, Block::Heading(2)];
        mixed.extend(std::iter::repeat_n(Block::Code, 10));
        mixed.push(Block::Bullet(0));
        mixed.extend(std::iter::repeat_n(Block::Code, 100));
        mixed.push(Block::Rule);
        mixed.push(Block::Code);
        assert_matches_oracle(&mixed);
    }
}
