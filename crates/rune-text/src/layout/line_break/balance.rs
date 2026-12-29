//! Balanced line breaking for short paragraphs (CSS `text-wrap: balance`).
//!
//! Matches Chromium's heuristic: for paragraphs with `2..=TextWrap::BALANCE_MAX_LINES` greedy
//! lines that contain at least one soft break, binary-searches for the narrowest per-line break
//! width that preserves the greedy line count without introducing new emergency mid-word breaks,
//! while keeping alignment anchored to the original `max_width`.

use std::sync::Arc;

use crate::engine::{
    Alignment, BreakParams as EngineBreakParams, BreakReason, BrokenParagraph, EngineScratch,
};
use crate::{TextInput, TextWrap};

use super::{BreakSpec, CapsMap, LineCap, count_fixup_boxes};

#[inline]
fn emergency_count(target: &BrokenParagraph) -> usize {
    target.lines.iter().filter(|l| l.break_reason() == BreakReason::Emergency).count()
}

/// Re-breaks an already-greedily-broken `target` at the narrowest width that keeps its greedy line
/// count (up to [`TextWrap::BALANCE_MAX_LINES`]), leaving alignment anchored to `max_width`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_balance(
    scratch: &mut EngineScratch,
    target: &mut BrokenParagraph,
    spec: &TextInput<'_>,
    scale: f32,
    max_width: f32,
    indented: bool,
    align: Alignment,
) {
    let target_lines = target.len();
    if !(2..=TextWrap::BALANCE_MAX_LINES).contains(&target_lines)
        || !max_width.is_finite()
        || max_width <= 0.0
        || !spec.line_layouts.is_empty()
        || spec.blocks.iter().any(|&b| b != crate::Block::Paragraph)
    {
        return;
    }
    if target
        .lines
        .iter()
        .all(|l| matches!(l.break_reason(), BreakReason::None | BreakReason::Explicit))
    {
        return;
    }
    let shaped = Arc::clone(&target.shaped);
    let counts = count_fixup_boxes(&shaped);
    if counts.0 >= 2 || counts.1 > 0 {
        return;
    }
    let max_line_w = target
        .lines()
        .map(|l| (l.advance() - l.hanging_advance()).max(0.0))
        .fold(0.0_f32, f32::max);
    if max_line_w <= 0.0 {
        return;
    }
    let orig_emergency = emergency_count(target);
    let mut break_spec = BreakSpec::resolve(
        &shaped,
        spec.content,
        spec.blocks,
        spec.code_block,
        spec.text_indent,
        spec.hanging_indent,
        spec.line_layouts,
        spec.style.size,
        scale,
        Some(max_width),
        spec.wrap_anywhere,
        align,
        super::super::justify::alignment(false),
    );
    break_spec.wrap_trailing_spaces = spec.wrap_trailing_spaces;
    let no_indent = break_spec.first_indent == 0.0 && break_spec.hanging.is_none();
    let mut lo = 0.0_f32;
    let mut hi = if no_indent { max_line_w.min(max_width) } else { max_width };
    let mut best = None;
    let mut last_was_best = false;
    let mut ran = false;
    const EPS: f32 = 0.5;
    for _ in 0..16 {
        if hi - lo <= EPS {
            break;
        }
        let mid = 0.5 * (lo + hi);
        ran = true;
        break_spec.break_with_lookup(
            scratch,
            target,
            Arc::clone(&shaped),
            None,
            0.0,
            &[],
            |_| (Some(LineCap::Width(mid)), None),
        );
        if target.len() <= target_lines && emergency_count(target) <= orig_emergency {
            best = Some(mid);
            hi = mid;
            last_was_best = true;
        } else {
            lo = mid;
            last_was_best = false;
        }
    }
    if !ran || last_was_best {
        return;
    }
    if let Some(cap) = best {
        break_spec.break_with_lookup(scratch, target, shaped, None, 0.0, &[], |_| {
            (Some(LineCap::Width(cap)), None)
        });
    } else if indented || break_spec.has_manual_hanging() {
        break_spec.break_with_blocks(scratch, target, shaped, CapsMap::default(), 0.0, &[]);
    } else {
        let params = EngineBreakParams {
            max_width: Some(max_width),
            alignment: align,
            alignment_options: break_spec.alignment_options,
            first_indent: break_spec.first_indent,
            hanging_indent: break_spec.hanging.uniform().unwrap_or(0.0),
            wrap_anywhere: spec.wrap_anywhere,
            wrap_trailing_spaces: spec.wrap_trailing_spaces,
            ..EngineBreakParams::default()
        };
        scratch.rebreak_into(target, shaped, &params);
    }
}
