//! How copying joins the texts a selection takes: a tab between texts side by side (table
//! cells), else as many newlines as the two texts' [`El::copy_breaks`](crate::El::copy_breaks)
//! ask for (one by default, two for a blank line between paragraphs), and a text's
//! [`El::copy_prefix`](crate::El::copy_prefix) when the copy takes it from its start along with
//! other texts or covers the element's whole copied text (a list item's `- ` or `1. `).
use std::ops::Range;

use super::{floor_boundary, trim_uncopied};
use crate::el::TextSpec;

/// Copied text, built a selected piece at a time.
#[derive(Default)]
#[doc(hidden)] pub struct CopyJoin {
    out: String,
    pieces: usize,
    /// The first piece's prefix, in bytes: dropped when a single text is copied partially.
    first_prefix: usize,
    /// Pending empty row steps between the previous non-empty piece and the next one.
    pending_breaks: u32,
    /// The newlines the last piece wants after it.
    after: u8,
    /// Max requested break count accumulated across skipped empty row steps.
    want_breaks: u8,
    /// Whether the first piece covers the entire copied content of its element.
    first_whole: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<CopyJoin>() <= 48);

impl CopyJoin {
    /// The text so far.
    #[doc(hidden)] pub fn text(&self) -> &str { &self.out }

    /// Records a selected empty text node (e.g. a blank line inside a multi-line selection) so a
    /// subsequent non-empty piece emits the line breaks it crossed without adding leading or
    /// trailing blank lines.
    #[doc(hidden)] pub fn push_empty(&mut self, spec: &TextSpec, beside: bool) {
        self.push_empty_breaks(spec.cold.copy_breaks, beside);
    }

    fn push_empty_breaks(&mut self, copy_breaks: [u8; 2], beside: bool) {
        if self.pieces == 0 {
            return;
        }
        if beside {
            self.after = self.after.max(copy_breaks[1]);
        } else {
            self.pending_breaks = self.pending_breaks.saturating_add(1);
            self.want_breaks = self.want_breaks.max(self.after.max(copy_breaks[0]).max(1));
            self.after = copy_breaks[1];
        }
    }

    /// Adds `piece`, what bytes `range` of `spec` copy as. `beside`: it sits beside the last
    /// piece, as a table row's next cell does. `true` when `cap` bytes cut it short.
    #[doc(hidden)] pub fn push(&mut self, spec: &TextSpec, range: Range<usize>, piece: &str, beside: bool, cap: usize) -> bool {
        let prefix = spec.cold.copy_prefix.as_deref().filter(|_| from_start(spec, &range)).unwrap_or("");
        if piece.is_empty() && prefix.is_empty() {
            if spec.content_str().is_empty() {
                self.push_empty(spec, beside);
            }
            return false;
        }
        let first_whole = self.pieces == 0 && is_whole_copied(spec, &range);
        self.push_raw(prefix, piece, spec.cold.copy_breaks, beside, first_whole, cap)
    }

    /// Adds a whole plain-text row (no `copy_prefix`, default `[1, 1]` `copy_breaks`, not
    /// `beside`) without constructing a [`TextSpec`]. Matches [`Self::push`] and
    /// [`Self::push_empty`] byte-for-byte.
    #[doc(hidden)] pub fn push_plain_row(&mut self, line: &str, cap: usize) -> bool {
        if line.is_empty() {
            self.push_empty_breaks([1, 1], false);
            return false;
        }
        self.push_raw("", line, [1, 1], false, true, cap)
    }

    fn push_raw(
        &mut self,
        prefix: &str,
        piece: &str,
        copy_breaks: [u8; 2],
        beside: bool,
        first_whole: bool,
        cap: usize,
    ) -> bool {
        let (sep_tab, newlines) = if self.pieces > 0 {
            if beside && self.pending_breaks == 0 {
                (true, 0usize)
            } else {
                let row_steps = (self.pending_breaks as usize).saturating_add(usize::from(!beside));
                let step_want = usize::from(if beside {
                    self.want_breaks.max(copy_breaks[0]).max(1)
                } else {
                    self.want_breaks.max(self.after.max(copy_breaks[0]).max(1))
                });
                let want = step_want.max(row_steps);
                let have = self.out.bytes().rev().take_while(|&b| b == b'\n').count();
                (false, want.saturating_sub(have))
            }
        } else {
            (false, 0)
        };
        let is_first = self.pieces == 0;
        let lead_len = usize::from(sep_tab) + newlines + prefix.len();
        self.pieces += 1;
        self.after = copy_breaks[1];
        self.pending_breaks = 0;
        self.want_breaks = 0;
        if self.out.len() + lead_len > cap {
            if is_first {
                self.first_prefix = 0;
                self.first_whole = first_whole;
            }
            return true;
        }
        if is_first {
            self.first_prefix = prefix.len();
            self.first_whole = first_whole;
        }
        if sep_tab {
            self.out.push('\t');
        } else if newlines > 0 {
            self.out.extend(std::iter::repeat_n('\n', newlines));
        }
        self.out.push_str(prefix);
        if self.out.len() + piece.len() <= cap {
            self.out.push_str(piece);
            return false;
        }
        let take = floor_boundary(piece, cap.saturating_sub(self.out.len()));
        self.out.push_str(&piece[..take]);
        true
    }

    /// The copied text: a partial copy of one text alone drops its prefix, while a copy
    /// covering the whole copied text of that element keeps it.
    #[doc(hidden)] pub fn finish(mut self) -> String {
        if self.pieces == 1 && self.first_prefix > 0 && !self.first_whole {
            let cut = floor_boundary(&self.out, self.first_prefix.min(self.out.len()));
            self.out.drain(..cut);
        }
        self.out
    }
}

/// `range` takes `spec` from its first copied byte.
fn from_start(spec: &TextSpec, range: &Range<usize>) -> bool {
    let len = spec.content_str().len();
    let first = if spec.cold.uncopied.is_empty() { 0 } else { trim_uncopied(&spec.cold.uncopied, (0, len)).0 };
    !range.is_empty() && range.start <= first
}

/// `range` covers the entire copied content of `spec` (ignoring leading/trailing `El::uncopied`).
#[doc(hidden)] pub fn is_whole_copied(spec: &TextSpec, range: &Range<usize>) -> bool {
    let len = spec.content_str().len();
    if range.is_empty() || len == 0 {
        return false;
    }
    let (first, last) = if spec.cold.uncopied.is_empty() {
        (0, len)
    } else {
        trim_uncopied(&spec.cold.uncopied, (0, len))
    };
    range.start <= first && range.end >= last
}

#[cfg(test)]
mod tests {
    use super::CopyJoin;
    use crate::el::TextSpec;

    #[test]
    fn push_plain_row_matches_push_and_push_empty_across_caps_and_breaks() {
        let cases: &[&[&str]] = &[
            &[],
            &[""],
            &["", "", ""],
            &["solo"],
            &["", "alpha", "", "", "beta", ""],
            &["café", "日本語", "", "🚀", "end"],
            &["line 1", "line 2", "line 3"],
        ];
        for lines in cases {
            for cap in 0..=40 {
                let mut plain = CopyJoin::default();
                let mut spec_join = CopyJoin::default();
                for &line in *lines {
                    let p_cap = plain.push_plain_row(line, cap);
                    let spec = TextSpec::new(line.into());
                    let s_cap = spec_join.push(&spec, 0..line.len(), line, false, cap);
                    assert_eq!(p_cap, s_cap, "cap={cap} line={line:?}");
                }
                assert_eq!(plain.finish(), spec_join.finish(), "cap={cap} lines={lines:?}");
            }
        }

        let mut para = TextSpec::new("para".into());
        para.cold.copy_breaks = [2, 2];
        let mut plain = CopyJoin::default();
        let mut spec_join = CopyJoin::default();
        assert!(!plain.push(&para, 0..4, "para", false, usize::MAX));
        assert!(!spec_join.push(&para, 0..4, "para", false, usize::MAX));
        for &line in &["mid", "", "mid2"] {
            assert!(!plain.push_plain_row(line, usize::MAX));
            let spec = TextSpec::new(line.into());
            assert!(!spec_join.push(&spec, 0..line.len(), line, false, usize::MAX));
        }
        assert!(!plain.push(&para, 0..4, "para", false, usize::MAX));
        assert!(!spec_join.push(&para, 0..4, "para", false, usize::MAX));
        assert_eq!(plain.finish(), spec_join.finish());
    }
}
