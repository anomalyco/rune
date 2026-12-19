//! Plain-ASCII + admitted UI punctuation fast paths for [`super::Analyzer`].

#![forbid(unsafe_code)]

use rune_unicode::line_break_boundaries;

use super::super::BaseDirection;
use super::super::ascii_table::{PUNCT_CHARS, decode_ui_punct_at};
use super::super::break_table::chromium_break_override;
use super::super::unicode::{EmojiSegmentationCategory, Whitespace};
use super::{
    ASCII_WB, Analysis, Analyzer, CharInfo, F_CONTRIBUTES, F_GRAPHEME_START, F_SOFT_WRAP,
    F_WORD_BOUNDARY, LineBreakConfig, UnicodeScript, WB_MIDLETTER, WB_MIDNUMLET, WB_OTHER,
    ascii_base_info, ascii_is_word_boundary, line_break_options,
};

const UI_PUNCT_INFO: CharInfo = CharInfo {
    script: UnicodeScript::Common,
    whitespace: Whitespace::None,
    emoji_cat: EmojiSegmentationCategory::Other,
    flags: F_CONTRIBUTES,
};

const UI_PUNCT_INFO_GRAPHEME: CharInfo = CharInfo {
    flags: F_CONTRIBUTES | F_GRAPHEME_START,
    ..UI_PUNCT_INFO
};

#[inline]
const fn ui_punct_wb(slot: usize) -> u8 {
    match slot {
        0 => WB_MIDLETTER,     // U+00B7 ·
        6 | 7 => WB_MIDNUMLET, // U+2018 ‘, U+2019 ’
        _ => WB_OTHER,         // •, ×, –, —, …, “, ”
    }
}

#[inline]
fn ascii_or_punct_wb_at(bytes: &[u8], pos: usize) -> u8 {
    match bytes.get(pos).copied() {
        Some(b) if b < 0x80 => ASCII_WB[usize::from(b)],
        Some(_) => decode_ui_punct_at(bytes, pos).map_or(WB_OTHER, |(s, _)| ui_punct_wb(s)),
        None => WB_OTHER,
    }
}

impl Analyzer {
    pub(super) fn push_no_wrap_ascii_punct(&self, text: &str, out: &mut Analysis) {
        let bytes = text.as_bytes();
        self.reserve_ascii_info(out, bytes.len());
        let (mut i, mut prev_cr) = (0_usize, false);
        while i < bytes.len() {
            let b = bytes[i];
            if b < 0x80 {
                let mut info = ascii_base_info(b);
                if !(prev_cr && b == b'\n') {
                    info.flags |= F_GRAPHEME_START;
                }
                prev_cr = b == b'\r';
                out.info.push(info);
                i += 1;
            } else {
                let (_, len) = decode_ui_punct_at(bytes, i).expect("verified UI punctuation");
                prev_cr = false;
                out.info.push(UI_PUNCT_INFO_GRAPHEME);
                i += len;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_analyze_ascii_punct_fast(
        &mut self,
        text: &str,
        win_offset: usize,
        base_dir: BaseDirection,
        byte_order_ltr: bool,
        line_break: LineBreakConfig,
        no_wrap_ranges: &[(usize, usize)],
        out: &mut Analysis,
    ) -> bool {
        let bytes = text.as_bytes();
        self.reserve_ascii_info(out, bytes.len());
        let (mut pp_ch, mut p_ch) = (None, None);
        let (mut pp_wb, mut p_wb) = (WB_OTHER, WB_OTHER);
        let (mut prev_cr, mut prev_mand, mut i) = (false, false, 0_usize);
        let mut lb_iter = None;
        while i < bytes.len() {
            let b = bytes[i];
            let (ch, len, cur_wb, cur_mand, mut info) = if b < 0x80 {
                (
                    char::from(b),
                    1,
                    ASCII_WB[usize::from(b)],
                    b == b'\n' || b == b'\r',
                    ascii_base_info(b),
                )
            } else if let Some((slot, len)) = decode_ui_punct_at(bytes, i) {
                (
                    PUNCT_CHARS[slot],
                    len,
                    ui_punct_wb(slot),
                    false,
                    UI_PUNCT_INFO,
                )
            } else {
                out.clear();
                return false;
            };
            let is_g = !(prev_cr && ch == '\n');
            let is_w = i == 0
                || ascii_is_word_boundary(
                    pp_wb,
                    p_wb,
                    cur_wb,
                    ascii_or_punct_wb_at(bytes, i + len),
                );
            let is_sw = if cur_mand || prev_mand {
                false
            } else if let Some(prev) = p_ch {
                match chromium_break_override(pp_ch, prev, ch) {
                    Some(v) => v,
                    None if ch == ' ' => false,
                    None => {
                        let iter = lb_iter.get_or_insert_with(|| {
                            line_break_boundaries(text, line_break_options(line_break)).peekable()
                        });
                        while iter.peek().is_some_and(|&p| p < i) {
                            iter.next();
                        }
                        iter.peek() == Some(&i)
                    }
                }
            } else {
                false
            };
            if is_g {
                info.flags |= F_GRAPHEME_START;
            }
            if is_w {
                info.flags |= F_WORD_BOUNDARY;
            }
            if is_sw {
                info.flags |= F_SOFT_WRAP;
            }
            out.info.push(info);
            (pp_ch, p_ch, pp_wb, p_wb, prev_cr, prev_mand) =
                (p_ch, Some(ch), p_wb, cur_wb, ch == '\r', cur_mand);
            i += len;
        }
        self.apply_no_wrap_ranges(text, win_offset, false, no_wrap_ranges, &mut out.info);
        if !byte_order_ltr && base_dir == BaseDirection::Rtl {
            self.resolve_bidi(text, base_dir, byte_order_ltr, false, out);
        }
        true
    }
}
