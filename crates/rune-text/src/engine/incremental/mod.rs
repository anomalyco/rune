//! Stage-1 windowed safe-to-break analysis, HarfRust/ASCII shaping, 4-cluster 0-ULP guard-collar
//! seam verification, and lossless 21-field [`ShapedParagraph`] splice.

#![forbid(unsafe_code)]

use std::num::NonZeroU64;
use std::sync::Arc;

use rune_unicode::{BidiClass, BidiPairedBracketType, GeneralCategory, Script};

use crate::fonts::collection::FontCollection;

use super::analyze::{Analysis, Analyzer, LineBreakConfig, dict_language};
use super::bidi::needs_bidi_resolution;
use super::shaped::{L1Class, ShapedParagraph, ShapedParagraphBuilder};
use super::shaper::{AsciiCert, Shaper};
use super::spans::SpanInput;
use super::unicode::{
    UnicodeData, is_cjk_common_char, is_neutral_script, is_zero_width_format_control,
};
use super::{AnalysisMode, BaseDirection, BidiLevel};

mod audit;
mod splice;
#[cfg(test)]
mod tests;

pub(crate) use audit::{VerifiedFace, face_is_window_safe};

const CORE_PAD: usize = 32;
const OUTER_PADS: [usize; 2] = [96, 384];
const SEAM_GUARD_CLUSTERS: usize = 4;
const MAX_ANCHOR_SCAN: usize = 256;
const MAX_EDIT_SPAN_BYTES: usize = 4096;

/// Output of a verified Stage-1 incremental shape & splice pass.
#[derive(Debug)]
pub(crate) struct IncrementalShapeOutcome {
    pub(crate) shaped: Arc<ShapedParagraph>,
    /// Start byte (identical in `old_text` and `new_text`) where `shaped` may first differ.
    pub(crate) diff_start_byte: usize,
    /// Exclusive end byte in `old_text` where `old_shaped` and `shaped` converge again.
    pub(crate) diff_end_old_byte: usize,
    /// Exclusive end byte in `new_text` where `old_shaped` and `shaped` converge again.
    pub(crate) diff_end_new_byte: usize,
    pub(crate) byte_delta: isize,
    pub(crate) cluster_delta: isize,
    pub(crate) run_delta: isize,
    pub(crate) window_has_notdef: bool,
    pub(crate) certified_ascii_table: Option<NonZeroU64>,
}

/// Inputs for Stage-1 incremental shaping over an edited single paragraph.
pub(crate) struct IncrementalShapeParams<'a> {
    pub(crate) old_shaped: &'a ShapedParagraph,
    pub(crate) old_text: &'a str,
    pub(crate) new_text: &'a str,
    pub(crate) edit_start: usize,
    pub(crate) old_edit_end: usize,
    pub(crate) new_edit_end: usize,
    pub(crate) default_span: &'a SpanInput<'a>,
    pub(crate) default_style_idx: u32,
    pub(crate) base_direction: BaseDirection,
    pub(crate) mode: AnalysisMode,
    pub(crate) line_break: LineBreakConfig,
    pub(crate) whole_text_is_plain_ascii: bool,
    pub(crate) has_bidi: bool,
    pub(crate) has_brackets_or_explicit: bool,
    pub(crate) verified_faces: Option<&'a [VerifiedFace]>,
    pub(crate) old_certified_ascii_table: Option<NonZeroU64>,
}

/// Returns whether `ch` is an explicit UAX #9 directional embedding/override/isolate control.
#[inline]
pub(crate) const fn is_explicit_bidi_control(ch: char) -> bool {
    matches!(ch, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Returns whether `ch` falls in any Unicode Private Use Area block.
#[inline]
pub(crate) const fn is_pua_char(ch: char) -> bool {
    matches!(ch, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}')
}

/// Returns whether `s` contains any UTF-8 byte sequence that may trigger `symbol_spacing`
/// (matching [`crate::layout::shape::prepare::TextScanFlags::scan`]).
#[inline]
pub(crate) fn slice_may_have_guarded_symbol(s: &str) -> bool {
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == 0xE2
            && let Some(&b1) = bytes.get(i + 1)
            && (b1 == 0x83 || (0x86..=0xAB).contains(&b1))
        {
            return true;
        }
    }
    false
}

/// Returns `(is_plain_ascii, has_bidi, has_brackets_or_explicit)` for `text` in a single pass.
pub(crate) fn scan_text_flags(text: &str) -> (bool, bool, bool) {
    if text.is_ascii() {
        let mut plain = true;
        let mut brackets = false;
        for &b in text.as_bytes() {
            if !matches!(b, 0x20..=0x7E | b'\r' | b'\n') {
                plain = false;
            }
            if matches!(b, b'(' | b')' | b'[' | b']' | b'{' | b'}') {
                brackets = true;
            }
        }
        return (plain, false, brackets);
    }
    let data = UnicodeData::new();
    let mut has_bidi = false;
    let mut has_brackets_or_explicit = false;
    for ch in text.chars() {
        let bc = data.bidi_class(ch);
        if needs_bidi_resolution(bc) {
            has_bidi = true;
        }
        if is_explicit_bidi_control(ch)
            || data.bracket(ch).paired_bracket_type != BidiPairedBracketType::None
        {
            has_brackets_or_explicit = true;
        }
    }
    (false, has_bidi, has_brackets_or_explicit)
}

/// Fail-closed check for disallowed characters inside the edited (removed or inserted) slice.
pub(crate) fn slice_has_disallowed_edit_chars(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    if s.is_ascii() {
        return s.as_bytes().iter().any(|&b| {
            b < 0x20 || b == 0x7F || matches!(b, b'(' | b')' | b'[' | b']' | b'{' | b'}')
        });
    }
    if slice_may_have_guarded_symbol(s) {
        return true;
    }
    let data = UnicodeData::new();
    for ch in s.chars() {
        if matches!(ch, '\n' | '\r' | '\t' | '\u{2028}' | '\u{2029}' | '\u{0085}')
            || (ch as u32) < 0x20
            || ch == '\x7F'
            || is_zero_width_format_control(ch)
            || is_explicit_bidi_control(ch)
            || is_pua_char(ch)
            || data.bracket(ch).paired_bracket_type != BidiPairedBracketType::None
        {
            return true;
        }
    }
    false
}

/// Attempts Stage-1 windowed analysis, shaping, 4-cluster guard-collar verification, and
/// 21-field [`ShapedParagraph`] splicing. Returns `None` on any fail-closed guard.
pub(crate) fn try_shape_incremental(
    analyzer: &mut Analyzer,
    analysis: &mut Analysis,
    shaper: &mut Shaper,
    collection: &FontCollection,
    p: &IncrementalShapeParams<'_>,
) -> Option<IncrementalShapeOutcome> {
    let old = p.old_shaped;
    if p.old_text.is_empty()
        || p.new_text.is_empty()
        || old.clusters.is_empty()
        || old.runs.is_empty()
        || old.text_len as usize != p.old_text.len()
        || !old.para_base_levels.is_empty()
        || !old.isolate_events.is_empty()
        || !old.inline_boxes.is_empty()
        || old.logical_items.len() != old.runs.len()
    {
        return None;
    }
    if p.edit_start > p.old_edit_end
        || p.old_edit_end > p.old_text.len()
        || p.edit_start > p.new_edit_end
        || p.new_edit_end > p.new_text.len()
        || !p.old_text.is_char_boundary(p.edit_start)
        || !p.old_text.is_char_boundary(p.old_edit_end)
        || !p.new_text.is_char_boundary(p.edit_start)
        || !p.new_text.is_char_boundary(p.new_edit_end)
    {
        return None;
    }
    if p.old_edit_end - p.edit_start > MAX_EDIT_SPAN_BYTES
        || p.new_edit_end - p.edit_start > MAX_EDIT_SPAN_BYTES
    {
        return None;
    }
    if p.old_text.len() - p.old_edit_end != p.new_text.len() - p.new_edit_end {
        return None;
    }
    if p.has_bidi && p.has_brackets_or_explicit {
        return None;
    }
    let removed = &p.old_text[p.edit_start..p.old_edit_end];
    let inserted = &p.new_text[p.edit_start..p.new_edit_end];
    if slice_has_disallowed_edit_chars(removed) || slice_has_disallowed_edit_chars(inserted) {
        return None;
    }

    // Fail-closed contextual-font gate: if any default face has AAT state-machine tables
    // (`morx`/`mort`/`kerx`/state-machine `kern`) or contextual/cursive `GSUB`/`GPOS` lookups, only allow
    // windowed shaping when `AsciiShapeTable` certifies BOTH the full old text and full new text
    // as 100% clean plain ASCII (so zero contextual rule can reach across the window boundary).
    let mut any_contextual_face = false;
    for (ri, run) in old.runs.iter().enumerate() {
        if old.run_style_indices.get(ri).copied().unwrap_or(0) != p.default_style_idx {
            continue;
        }
        let face = &old.faces[run.face_id as usize];
        let safe = match p.verified_faces {
            Some(vf) => vf
                .iter()
                .find(|f| f.blob_id == face.blob.id() && f.face_index == face.index)
                .is_some_and(|f| f.window_safe),
            None => face_is_window_safe(face.blob.data(), face.index),
        };
        if !safe {
            any_contextual_face = true;
            break;
        }
    }
    let (require_ascii_table, certified_ascii_table) = if any_contextual_face {
        if !p.whole_text_is_plain_ascii || p.has_bidi || old.base_level.is_rtl() || old.faces.len() != 1 || old.runs.len() != 1 {
            return None;
        }
        let face = &old.faces[0];
        let AsciiCert::Certified(cert_id) = shaper.ascii_table_certifies_texts(
            face.blob.id(),
            face.blob.data(),
            face.index,
            &face.synthesis,
            p.default_span,
            p.old_text,
            p.new_text,
            Some((p.edit_start, p.old_edit_end, p.new_edit_end)),
            p.old_certified_ascii_table,
        ) else {
            return None;
        };
        (true, cert_id)
    } else {
        (false, None)
    };

    let data = UnicodeData::new();
    let byte_delta = p.new_text.len() as isize - p.old_text.len() as isize;
    let effective_base = resolve_effective_base_direction(p, &data)?;
    let need_bidi_anchor =
        !p.mode.byte_order_ltr && (p.has_bidi || effective_base == BaseDirection::Rtl);

    for outer_pad in OUTER_PADS {
        let Some((win_left_old_ci, win_right_old_ci, core_left_ci, core_right_ci)) =
            choose_window_clusters(old, p.old_text, p.edit_start, p.old_edit_end, outer_pad, need_bidi_anchor, &data)
        else {
            continue;
        };
        if !window_uses_only_default_style(old, win_left_old_ci, win_right_old_ci, p.default_style_idx, p.default_span.span_id) {
            return None;
        }
        let win_start_byte = if win_left_old_ci == 0 {
            0
        } else {
            old.clusters[win_left_old_ci].byte_start as usize
        };
        let win_end_old_byte = if win_right_old_ci >= old.clusters.len() {
            p.old_text.len()
        } else {
            old.clusters[win_right_old_ci].byte_start as usize
        };
        let win_end_new_byte = usize::try_from(win_end_old_byte as isize + byte_delta).ok()?;
        if win_start_byte > win_end_new_byte || win_end_new_byte > p.new_text.len() {
            return None;
        }
        if !p.new_text.is_char_boundary(win_start_byte) || !p.new_text.is_char_boundary(win_end_new_byte) {
            return None;
        }

        analyzer.analyze_window(
            p.new_text,
            win_start_byte..win_end_new_byte,
            effective_base,
            p.mode,
            p.line_break,
            &[],
            p.whole_text_is_plain_ascii,
            analysis,
        );
        if !analysis.para_byte_levels.is_empty() || analysis.paragraph_level() != old.base_level {
            return None;
        }

        let mut win_builder = ShapedParagraphBuilder::new(
            p.new_text.len() as u32,
            old.base_level,
            old.quantize,
        );
        if !shaper.shape_window_into(
            p.new_text,
            win_start_byte..win_end_new_byte,
            analysis,
            p.default_span,
            collection,
            p.verified_faces,
            require_ascii_table,
            &mut win_builder,
        ) {
            return None;
        }
        if !win_builder.para_base_levels.is_empty() || !win_builder.isolate_events.is_empty() {
            return None;
        }

        let Some((left_seam, win_left_seam)) = verify_left_seam(
            old,
            &win_builder,
            win_left_old_ci,
            core_left_ci,
            p.default_style_idx,
        ) else {
            continue;
        };
        let Some((old_right_seam, win_right_seam)) = verify_right_seam(
            old,
            &win_builder,
            win_right_old_ci,
            core_right_ci,
            byte_delta,
            p.default_style_idx,
        ) else {
            continue;
        };
        if left_seam > old_right_seam || win_left_seam > win_right_seam {
            continue;
        }

        let (shaped, run_delta, cluster_delta, window_has_notdef) = splice::splice_shaped_paragraph(
            old,
            &win_builder,
            left_seam,
            old_right_seam,
            win_left_seam,
            win_right_seam,
            p.new_text.len(),
            byte_delta,
            p.default_style_idx,
        )?;

        let diff_start_byte = if left_seam < old.clusters.len() {
            old.clusters[left_seam].byte_start as usize
        } else {
            p.old_text.len()
        };
        let diff_end_old_byte = if old_right_seam < old.clusters.len() {
            old.clusters[old_right_seam].byte_start as usize
        } else {
            p.old_text.len()
        };
        let diff_end_new_byte = usize::try_from(diff_end_old_byte as isize + byte_delta).ok()?;

        return Some(IncrementalShapeOutcome {
            shaped,
            diff_start_byte,
            diff_end_old_byte,
            diff_end_new_byte,
            byte_delta,
            cluster_delta,
            run_delta,
            window_has_notdef,
            certified_ascii_table,
        });
    }
    None
}

fn resolve_effective_base_direction(
    p: &IncrementalShapeParams<'_>,
    data: &UnicodeData,
) -> Option<BaseDirection> {
    if p.mode.byte_order_ltr {
        return Some(BaseDirection::Ltr);
    }
    match p.base_direction {
        BaseDirection::Ltr => Some(BaseDirection::Ltr),
        BaseDirection::Rtl => Some(BaseDirection::Rtl),
        BaseDirection::Auto => {
            if !p.has_bidi {
                return (p.old_shaped.base_level == BidiLevel::new(0)).then_some(BaseDirection::Ltr);
            }
            // Check whether an unchanged strong char before `edit_start` already locks P2/P3.
            for ch in p.old_text[..p.edit_start].chars() {
                match data.bidi_class(ch) {
                    BidiClass::LeftToRight => {
                        return (p.old_shaped.base_level == BidiLevel::new(0))
                            .then_some(BaseDirection::Ltr);
                    }
                    BidiClass::RightToLeft | BidiClass::ArabicLetter => {
                        return (p.old_shaped.base_level == BidiLevel::new(1))
                            .then_some(BaseDirection::Rtl);
                    }
                    _ => {}
                }
            }
            // Edit occurred at or before the paragraph's first strong character; verify new first strong.
            for ch in p.new_text.chars() {
                match data.bidi_class(ch) {
                    BidiClass::LeftToRight => {
                        return (p.old_shaped.base_level == BidiLevel::new(0))
                            .then_some(BaseDirection::Ltr);
                    }
                    BidiClass::RightToLeft | BidiClass::ArabicLetter => {
                        return (p.old_shaped.base_level == BidiLevel::new(1))
                            .then_some(BaseDirection::Rtl);
                    }
                    _ => {}
                }
            }
            (p.old_shaped.base_level == BidiLevel::new(0)).then_some(BaseDirection::Ltr)
        }
    }
}

fn choose_window_clusters(
    old: &ShapedParagraph,
    old_text: &str,
    edit_start: usize,
    old_edit_end: usize,
    outer_pad: usize,
    need_bidi_anchor: bool,
    data: &UnicodeData,
) -> Option<(usize, usize, usize, usize)> {
    let n = old.clusters.len();
    let core_left_byte = edit_start.saturating_sub(CORE_PAD);
    let mut core_left_ci = old
        .clusters
        .partition_point(|c| (c.byte_start as usize) <= core_left_byte)
        .saturating_sub(1);
    while core_left_ci > 0 && old.clusters[core_left_ci].is_ligature_cont() {
        core_left_ci -= 1;
    }

    let core_right_byte = old_edit_end.saturating_add(CORE_PAD).min(old_text.len());
    let mut core_right_ci = old
        .clusters
        .partition_point(|c| (c.byte_start as usize) < core_right_byte);
    while core_right_ci < n && old.clusters[core_right_ci].is_ligature_cont() {
        core_right_ci += 1;
    }

    let win_left_ci = if core_left_ci <= SEAM_GUARD_CLUSTERS + 2 {
        0
    } else {
        let target_byte = edit_start.saturating_sub(outer_pad);
        let mut target_ci = old
            .clusters
            .partition_point(|c| (c.byte_start as usize) <= target_byte)
            .saturating_sub(1);
        target_ci = target_ci.min(core_left_ci.saturating_sub(SEAM_GUARD_CLUSTERS + 1));
        snap_win_start_cluster(old, old_text, target_ci, need_bidi_anchor, data)?
    };

    let win_right_ci = if core_right_ci + SEAM_GUARD_CLUSTERS + 2 >= n {
        n
    } else {
        let target_byte = old_edit_end.saturating_add(outer_pad).min(old_text.len());
        let mut target_ci = old
            .clusters
            .partition_point(|c| (c.byte_start as usize) < target_byte);
        target_ci = target_ci.max((core_right_ci + SEAM_GUARD_CLUSTERS + 1).min(n));
        snap_win_end_cluster(old, old_text, target_ci, need_bidi_anchor, data)?
    };

    if win_left_ci > core_left_ci || core_right_ci > win_right_ci {
        return None;
    }
    Some((win_left_ci, win_right_ci, core_left_ci, core_right_ci))
}

#[inline]
fn is_unsafe_boundary_char(ch: char, data: &UnicodeData) -> bool {
    let gc = data.general_category(ch);
    matches!(
        gc,
        GeneralCategory::NonspacingMark
            | GeneralCategory::SpacingMark
            | GeneralCategory::EnclosingMark
    ) || matches!(ch, '\u{200C}' | '\u{200D}')
        || data.is_variation_selector(ch)
        || data.is_region_indicator(ch)
}

#[inline]
fn is_strong_bidi_char(ch: char, data: &UnicodeData) -> bool {
    matches!(
        data.bidi_class(ch),
        BidiClass::LeftToRight | BidiClass::RightToLeft | BidiClass::ArabicLetter
    )
}

fn snap_win_start_cluster(
    old: &ShapedParagraph,
    old_text: &str,
    mut ci: usize,
    need_bidi_anchor: bool,
    data: &UnicodeData,
) -> Option<usize> {
    let mut steps = 0_usize;
    while ci > 0 {
        if !old.clusters[ci].is_ligature_cont() {
            let b = old.clusters[ci].byte_start as usize;
            if let (Some(ch), Some(prev_ch)) = (
                old_text[b..].chars().next(),
                old_text[..b].chars().next_back(),
            ) {
                let script = data.script(ch);
                let prev_script = data.script(prev_ch);
                let prev_gc = data.general_category(prev_ch);
                let script_ok = !is_neutral_script(script) && !is_cjk_common_char(ch, script);
                let char_ok = !is_unsafe_boundary_char(ch, data)
                    && !matches!(prev_ch, '\u{200C}' | '\u{200D}')
                    && !data.is_region_indicator(prev_ch);
                let dict_ok = dict_language(script).is_none()
                    || (dict_language(prev_script).is_none()
                        && !matches!(prev_ch, '\u{200C}' | '\u{200D}' | '\u{30FC}')
                        && !matches!(
                            prev_gc,
                            GeneralCategory::NonspacingMark
                                | GeneralCategory::SpacingMark
                                | GeneralCategory::EnclosingMark
                        ));
                let bidi_ok = !need_bidi_anchor
                    || (is_strong_bidi_char(ch, data) && old.l1_class(ci) == L1Class::Other);
                if script_ok && char_ok && dict_ok && bidi_ok {
                    return Some(ci);
                }
            }
        }
        ci -= 1;
        steps += 1;
        if steps > MAX_ANCHOR_SCAN {
            return (ci == 0).then_some(0);
        }
    }
    Some(0)
}

fn snap_win_end_cluster(
    old: &ShapedParagraph,
    old_text: &str,
    mut ci: usize,
    need_bidi_anchor: bool,
    data: &UnicodeData,
) -> Option<usize> {
    let n = old.clusters.len();
    let mut steps = 0_usize;
    while ci < n {
        if !old.clusters[ci].is_ligature_cont() && ci > 0 {
            let b = old.clusters[ci].byte_start as usize;
            if let (Some(next_ch), Some(prev_ch)) = (
                old_text[b..].chars().next(),
                old_text[..b].chars().next_back(),
            ) {
                let prev_script = data.script(prev_ch);
                let next_script = data.script(next_ch);
                let next_gc = data.general_category(next_ch);
                let script_ok =
                    !is_neutral_script(prev_script) && !is_cjk_common_char(prev_ch, prev_script);
                let char_ok = !is_unsafe_boundary_char(next_ch, data)
                    && !matches!(prev_ch, '\u{200C}' | '\u{200D}')
                    && !data.is_region_indicator(prev_ch);
                let dict_ok = match dict_language(prev_script) {
                    None => true,
                    Some((lang, _)) => {
                        next_script != Script::Inherited
                            && !matches!(
                                next_gc,
                                GeneralCategory::NonspacingMark
                                    | GeneralCategory::SpacingMark
                                    | GeneralCategory::EnclosingMark
                            )
                            && !matches!(next_ch, '\u{200C}' | '\u{200D}' | '\u{30FC}')
                            && dict_language(next_script).is_none_or(|(l, _)| l != lang)
                    }
                };
                let bidi_ok = !need_bidi_anchor
                    || (is_strong_bidi_char(prev_ch, data)
                        && old.l1_class(ci - 1) == L1Class::Other);
                if script_ok && char_ok && dict_ok && bidi_ok {
                    return Some(ci);
                }
            }
        }
        ci += 1;
        steps += 1;
        if steps > MAX_ANCHOR_SCAN {
            return (ci >= n).then_some(n);
        }
    }
    Some(n)
}

fn window_uses_only_default_style(
    old: &ShapedParagraph,
    win_left: usize,
    win_right: usize,
    default_style_idx: u32,
    default_span_id: u32,
) -> bool {
    if !old.cluster_style_indices.is_empty()
        && old.cluster_style_indices[win_left..win_right]
            .iter()
            .any(|&si| si != default_style_idx)
    {
        return false;
    }
    let start_ri = old.runs.partition_point(|r| (r.cluster_end as usize) <= win_left);
    for (ri, run) in old.runs.iter().enumerate().skip(start_ri) {
        if (run.cluster_start as usize) >= win_right {
            break;
        }
        if run.has_multi_span()
            || run.span_id != default_span_id
            || old.run_style_indices.get(ri).copied().unwrap_or(0) != default_style_idx
        {
            return false;
        }
    }
    true
}

fn run_of_cluster(runs: &[super::shaped::ShapedRun], ci: usize) -> Option<usize> {
    let ri = runs.partition_point(|r| (r.cluster_end as usize) <= ci);
    let r = runs.get(ri)?;
    ((r.cluster_start as usize) <= ci && ci < (r.cluster_end as usize)).then_some(ri)
}

fn clusters_match_exact(
    old: &ShapedParagraph,
    old_ci: usize,
    win: &ShapedParagraphBuilder,
    win_ci: usize,
    byte_shift: isize,
    default_style_idx: u32,
) -> bool {
    let old_c = old.clusters[old_ci];
    let win_c = win.clusters[win_ci];
    if (old_c.byte_start as isize + byte_shift) != win_c.byte_start as isize
        || old.cluster_byte_len(old_ci) != splice::win_cluster_byte_len(win, win_ci)
        || old_c.flags != win_c.flags
        || old_c.advance.to_bits() != win_c.advance.to_bits()
        || old.l1_class(old_ci) != splice::win_l1_class(win, win_ci)
    {
        return false;
    }
    let old_lig = splice::lookup_ligature_advance(&old.ligature_advances, old_ci).map(f32::to_bits);
    let win_lig = splice::lookup_ligature_advance(&win.ligature_advances, win_ci).map(f32::to_bits);
    if old_lig != win_lig {
        return false;
    }
    if old_c.is_inline_glyph() {
        if old_c.glyph_data != win_c.glyph_data {
            return false;
        }
    } else {
        let old_gl = old.cluster_glyph_len(old_ci);
        let win_gl = splice::win_cluster_glyph_len(win, win_ci);
        if old_gl != win_gl {
            return false;
        }
        let og_s = old_c.glyph_data as usize;
        let wg_s = win_c.glyph_data as usize;
        for k in 0..old_gl {
            let og = old.glyphs[og_s + k];
            let wg = win.glyphs[wg_s + k];
            if og.id != wg.id
                || og.x.to_bits() != wg.x.to_bits()
                || og.y.to_bits() != wg.y.to_bits()
                || og.advance.to_bits() != wg.advance.to_bits()
            {
                return false;
            }
        }
    }
    let (Some(old_ri), Some(win_ri)) = (run_of_cluster(&old.runs, old_ci), run_of_cluster(&win.runs, win_ci)) else {
        return false;
    };
    let (old_r, win_r) = (&old.runs[old_ri], &win.runs[win_ri]);
    if old_r.bidi_level != win_r.bidi_level
        || old_r.font_size.to_bits() != win_r.font_size.to_bits()
        || old_r.mono_shift_px.to_bits() != win_r.mono_shift_px.to_bits()
        || old_r.synth_bold != win_r.synth_bold
        || old_r.flags != win_r.flags
        || old_r.span_id != win_r.span_id
        || old.cluster_style_index(old_ri, old_ci) != default_style_idx
    {
        return false;
    }
    let (old_f, win_f) = (&old.faces[old_r.face_id as usize], &win.faces[win_r.face_id as usize]);
    old_f.blob.id() == win_f.blob.id()
        && old_f.index == win_f.index
        && old_f.synthesis == win_f.synthesis
        && old.font_metrics[old_r.metrics_index as usize]
            == win.font_metrics[win_r.metrics_index as usize]
        && old.run_coords(old_ri) == splice::win_run_coords(win, win_ri)
}

/// Verifies a 4-cluster 0-ULP guard collar straddling `left_seam` (`left_seam - 1 .. left_seam + 3`),
/// including the cluster immediately before `left_seam`.
fn verify_left_seam(
    old: &ShapedParagraph,
    win: &ShapedParagraphBuilder,
    win_left_old_ci: usize,
    core_left_ci: usize,
    default_style_idx: u32,
) -> Option<(usize, usize)> {
    if win_left_old_ci == 0 {
        return Some((0, 0));
    }
    let min_cand = win_left_old_ci + 2;
    let mut cand = core_left_ci;
    while cand >= min_cand {
        if !old.clusters[cand].is_ligature_cont() {
            let b = old.clusters[cand].byte_start;
            let w_ci = win.clusters.partition_point(|c| c.byte_start < b);
            if w_ci >= 1
                && w_ci + (SEAM_GUARD_CLUSTERS - 1) <= win.clusters.len()
                && cand + (SEAM_GUARD_CLUSTERS - 1) <= old.clusters.len()
                && !win.clusters[w_ci].is_ligature_cont()
                && (0..SEAM_GUARD_CLUSTERS).all(|k| {
                    clusters_match_exact(old, cand - 1 + k, win, w_ci - 1 + k, 0, default_style_idx)
                })
            {
                return Some((cand, w_ci));
            }
        }
        cand -= 1;
    }
    None
}

/// Verifies a 4-cluster 0-ULP guard collar straddling `old_right_seam` (`old_right_seam - 1 .. old_right_seam + 3`).
fn verify_right_seam(
    old: &ShapedParagraph,
    win: &ShapedParagraphBuilder,
    win_right_old_ci: usize,
    core_right_ci: usize,
    byte_delta: isize,
    default_style_idx: u32,
) -> Option<(usize, usize)> {
    if win_right_old_ci >= old.clusters.len() {
        return Some((old.clusters.len(), win.clusters.len()));
    }
    let max_cand = win_right_old_ci.saturating_sub(SEAM_GUARD_CLUSTERS);
    let mut cand = core_right_ci;
    while cand <= max_cand {
        if cand >= 1 && !old.clusters[cand].is_ligature_cont() {
            let target_b = u32::try_from(old.clusters[cand].byte_start as isize + byte_delta).ok()?;
            let w_ci = win.clusters.partition_point(|c| c.byte_start < target_b);
            if w_ci >= 1
                && w_ci + (SEAM_GUARD_CLUSTERS - 1) <= win.clusters.len()
                && cand + (SEAM_GUARD_CLUSTERS - 1) <= old.clusters.len()
                && !win.clusters[w_ci].is_ligature_cont()
                && (0..SEAM_GUARD_CLUSTERS).all(|k| {
                    clusters_match_exact(
                        old,
                        cand - 1 + k,
                        win,
                        w_ci - 1 + k,
                        byte_delta,
                        default_style_idx,
                    )
                })
            {
                return Some((cand, w_ci));
            }
        }
        cand += 1;
    }
    None
}