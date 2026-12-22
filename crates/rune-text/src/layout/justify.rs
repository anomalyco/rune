//! Total-fit justification ([`El::justify_total_fit`](../../rune/struct.El.html)): every line
//! break of a paragraph chosen together by `rune-justify`, directly over [`ShapedParagraph`].

use rune_core::tok::{Family, TextStyle};

use crate::engine::breaker::align::{FitLine, TotalFitConfig, plan_total_fit_vec};
use crate::engine::{Alignment, AlignmentOptions, BaseDirection, ShapedParagraph};

/// How much narrower than its font's each space shapes in total-fit text, in ems: enough for
/// any proportional font's space to shrink by `OPTIONS`' `shrink` (a quarter of a space).
pub(crate) const BASE_EM: f32 = 0.125;

/// Mixed into a total-fit text's shape key: its spaces shape narrower.
pub(crate) const KEY: u64 = 0x6a75_7374_6966_7901;

/// Whether `text` sets total-fit: proportional, plain paragraphs, no tabs (they space by word
/// spacing), and left to right (a right-to-left run reorders its line).
pub(crate) fn eligible(text: &str, blocks: &[crate::Block], style: TextStyle, base: BaseDirection) -> bool {
    !matches!(style.family, Family::Mono | Family::SystemMono)
        && base != BaseDirection::Rtl
        && blocks.iter().all(|&b| b == crate::Block::Paragraph)
        && !text.contains('\t')
        && !text.chars().any(rtl)
}

fn rtl(c: char) -> bool {
    matches!(
        c,
        '\u{0590}'..='\u{08FF}'
            | '\u{FB1D}'..='\u{FDFF}'
            | '\u{FE70}'..='\u{FEFF}'
            | '\u{10800}'..='\u{10FFF}'
            | '\u{1E800}'..='\u{1EFFF}'
            | '\u{202B}'
            | '\u{202E}'
            | '\u{2067}'
    )
}

/// Builds the total-fit configuration for [`crate::engine::BreakParams::total_fit`].
#[inline]
pub(crate) fn config<'a>(base: f32, no_wrap: &'a [(usize, usize)]) -> TotalFitConfig<'a> {
    TotalFitConfig::default_with(base, no_wrap)
}

/// Solves total-fit line breaks directly over [`ShapedParagraph`] with zero dummy pre-break pass,
/// returning entries in strictly ascending `(para_idx, line_in_para)` order with no duplicate keys.
pub(crate) fn plan(
    shaped: &ShapedParagraph,
    text: &str,
    no_wrap: &[(usize, usize)],
    base: f32,
    room: impl Fn(usize, bool) -> Option<f32>,
) -> Vec<((usize, usize), FitLine)> {
    plan_total_fit_vec(shaped, text, &config(base, no_wrap), room)
}

/// Alignment options for a total-fit layout: a last line justifies too, to the width `plan` gave
/// it, which sets it at natural spacing.
pub(crate) fn alignment(fit: bool) -> AlignmentOptions {
    AlignmentOptions {
        last_line_alignment: fit.then_some(Alignment::Justify),
        ..AlignmentOptions::default()
    }
}