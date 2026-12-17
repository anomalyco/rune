//! Windowed incremental shaping helpers and `AsciiShapeTable` full-run certification for
//! contextual faces (`#8115`).

#![forbid(unsafe_code)]

use std::ops::Range;

use rune_font::{Direction, FontRef, Language as FontLanguage, ShapePlan, ShaperData, ShaperInstance};

use crate::fonts::collection::FontCollection;
use crate::fonts::locale::{Language, Script, Synthesis};

use super::super::analyze::Analysis;
use super::super::ascii_table::{MAX_CONTEXT_PAD, scan_plain_ascii};
use super::super::incremental::VerifiedFace;
use super::super::shaped::{ShapedParagraphBuilder, snap_sorted_offsets};
use super::super::spans::{FlattenedSpans, FlattenedStyles, SpanInput};
use super::super::unicode::{
    is_cjk_common_char, is_cjk_script, is_neutral_script, script_to_iso15924, script_to_opentype,
};
use super::super::{BidiLevel, InlineBox};
use super::cache::{DataKey, InstanceKeyRef, PlanKeyRef};
use super::{AsciiTableState, Shaper, build_shaper_features, variations_iter};

/// Policy governing face admission and contextual-face `AsciiShapeTable` certification during
/// windowed Stage-1 shaping.
#[derive(Clone, Copy)]
pub(super) struct WindowPolicy<'a> {
    pub(super) verified_faces: Option<&'a [VerifiedFace]>,
    pub(super) require_ascii_table: bool,
}

impl Shaper {
    /// Shapes only `win_byte_range` of `full_text` into `builder` using true pre/post context
    /// from `full_text` and exact `whole_text = (0..full_text.len())` without touching
    /// `SegmentedAsciiScratch`.
    ///
    /// Returns `false` (aborting to full-run shaping) if an unseen face outside `verified_faces`
    /// is selected, or if a face is contextual (`!window_safe`) and cannot be shaped strictly via
    /// `AsciiShapeTable::can_shape` without falling through to `rune-font`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn shape_window_into(
        &mut self,
        full_text: &str,
        win_byte_range: Range<usize>,
        analysis: &Analysis,
        default_span: &SpanInput<'_>,
        collection: &FontCollection,
        verified_faces: Option<&[VerifiedFace]>,
        require_ascii_table: bool,
        builder: &mut ShapedParagraphBuilder,
    ) -> bool {
        if win_byte_range.is_empty() {
            return true;
        }
        self.face_buckets.begin_shape();
        let flattened = FlattenedSpans {
            styles: FlattenedStyles::Single([default_span.clone()]),
            runs: &[],
            char_style_indices: &[],
            has_multiple_styles: false,
        };
        let mut segments = std::mem::take(&mut self.segments_scratch);
        let mut box_splits = std::mem::take(&mut self.box_splits_scratch);
        itemize_segments_into(
            full_text,
            win_byte_range,
            analysis,
            &flattened,
            &[],
            &mut box_splits,
            &mut segments,
        );
        let policy = WindowPolicy { verified_faces, require_ascii_table };
        let mut grew = false;
        let mut ok = true;
        for seg in &segments {
            let style = &flattened.styles[seg.style_index as usize];
            if !self.shape_segment(
                full_text,
                analysis,
                &flattened,
                style,
                seg.style_index,
                seg.byte_range.clone(),
                seg.char_range.clone(),
                seg.script,
                seg.bidi_level,
                collection,
                builder,
                &mut grew,
                false,
                Some(policy),
            ) {
                ok = false;
                break;
            }
        }
        self.segments_scratch = segments;
        self.box_splits_scratch = box_splits;
        if grew || self.retained_bytes() != self.last_reported_bytes {
            self.sync_retained_bytes();
        }
        ok
    }

    /// Returns `true` iff `self.ascii_fast_path` is enabled and the cached (or newly built)
    /// `AsciiShapeTable` for `(blob_data, face_index, synthesis, style, Latn, LTR)` certifies that
    /// BOTH `old_text` and `new_text` are 100% clean plain ASCII (with `whole_text = true`) so no
    /// contextual `GSUB`/`GPOS` lookup can fire anywhere in either paragraph.
    ///
    /// When `edit = Some((start, old_end, new_end))` is in bounds and the retained prefix and
    /// suffix match `old_text` byte-for-byte, `new_text` is scanned and checked only across the
    /// [`MAX_CONTEXT_PAD`]-padded edit window (still with `whole_text = true`) because `old_text`
    /// is checked in full and `can_shape` predicates are strictly positive, contiguous, and
    /// anchor-free. Any bounds or prefix/suffix mismatch falls back to checking all of `new_text`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ascii_table_certifies_texts(
        &mut self,
        blob_id: u64,
        blob_data: &[u8],
        face_index: u32,
        synthesis: &Synthesis,
        style: &SpanInput<'_>,
        old_text: &str,
        new_text: &str,
        edit: Option<(usize, usize, usize)>,
    ) -> bool {
        if !self.ascii_fast_path {
            return false;
        }
        let old_bytes = old_text.as_bytes();
        let new_check = new_check_slice(old_bytes, new_text.as_bytes(), edit);
        let (Some(old_mask), Some(new_mask)) =
            (scan_plain_ascii(old_bytes), scan_plain_ascii(new_check))
        else {
            return false;
        };
        build_shaper_features(style, blob_data, face_index, &mut self.features_scratch);
        let script = Script::from_bytes(*b"Latn");
        let inst_key = InstanceKeyRef {
            blob_id,
            index: face_index,
            synth: synthesis.variation_settings(),
            vars: style.variations,
        };
        let plan_key = PlanKeyRef {
            instance: inst_key,
            dir: 0,
            script: script.to_bytes(),
            lang: style.locale.as_ref().map(Language::as_str),
            features: &self.features_scratch,
        };
        if let Some(state) = self.ascii_cache.get_mut(plan_key) {
            return match state {
                AsciiTableState::Ready(table) => {
                    table.can_shape(old_bytes, old_mask, true, true)
                        && table.can_shape(new_check, new_mask, true, true)
                }
                AsciiTableState::Ineligible | AsciiTableState::Cold(_) => false,
            };
        }
        let Ok(font_ref) = FontRef::from_index(blob_data, face_index) else {
            return false;
        };
        let hb_script = script_to_opentype(script);
        let hb_lang = style.locale.and_then(|l| l.as_str().parse::<FontLanguage>().ok());
        let (shaper_data, _) = self.data_cache.get_or_insert_with(
            DataKey { blob_id, index: face_index },
            || ShaperData::new(&font_ref),
        );
        let (instance, _) = self.instance_cache.get_or_insert_with(inst_key, || {
            ShaperInstance::from_variations(&font_ref, variations_iter(synthesis, style.variations))
        });
        let harf_shaper = shaper_data.shaper(&font_ref).instance(Some(instance)).build();
        let Ok((plan, _)) = self.plan_cache.try_get_or_insert_with(plan_key, || {
            ShapePlan::for_shaper(
                &harf_shaper,
                Direction::LeftToRight,
                Some(hb_script),
                hb_lang.as_ref(),
                &self.features_scratch,
            )
        }) else {
            return false;
        };
        let buffer = self.buffer.take().unwrap_or_default();
        let (built, returned) = super::super::ascii_table::AsciiShapeTable::build(
            blob_data,
            face_index,
            &harf_shaper,
            plan,
            hb_lang.as_ref(),
            &self.features_scratch,
            buffer,
        );
        self.buffer = Some(returned);
        let certified = built.as_ref().is_some_and(|t| {
            t.can_shape(old_bytes, old_mask, true, true)
                && t.can_shape(new_check, new_mask, true, true)
        });
        self.ascii_cache.insert(
            plan_key,
            built.map_or(AsciiTableState::Ineligible, |t| AsciiTableState::Ready(std::sync::Arc::from(t))),
        );
        self.sync_retained_bytes();
        certified
    }
}

fn new_check_slice<'a>(
    old: &[u8],
    new: &'a [u8],
    edit: Option<(usize, usize, usize)>,
) -> &'a [u8] {
    let Some((start, old_end, new_end)) = edit else {
        return new;
    };
    if start <= old_end
        && old_end <= old.len()
        && start <= new_end
        && new_end <= new.len()
        && old.len() - old_end == new.len() - new_end
        && old[..start] == new[..start]
        && old[old_end..] == new[new_end..]
    {
        &new[start.saturating_sub(MAX_CONTEXT_PAD)..new_end.saturating_add(MAX_CONTEXT_PAD).min(new.len())]
    } else {
        new
    }
}

pub(super) struct ItemizedSegment {
    pub(super) byte_range: Range<usize>,
    pub(super) char_range: Range<usize>,
    pub(super) style_index: u32,
    pub(super) script: Script,
    pub(super) bidi_level: BidiLevel,
}

pub(super) fn itemize_segments_into(
    text: &str,
    byte_range: Range<usize>,
    analysis: &Analysis,
    flattened: &FlattenedSpans<'_, '_>,
    inline_boxes: &[InlineBox],
    box_splits: &mut Vec<usize>,
    out: &mut Vec<ItemizedSegment>,
) {
    out.clear();
    box_splits.clear();
    let infos = analysis.char_info();
    let char_count = infos.len();
    if char_count == 0 {
        return;
    }
    for b in inline_boxes {
        if !b.is_transparent_overlay() {
            let clamped = b.index.clamp(byte_range.start, byte_range.end);
            if clamped > byte_range.start && clamped < byte_range.end {
                box_splits.push(clamped);
            }
        }
    }
    if !box_splits.is_empty() {
        rune_core::sort::sort_usize(box_splits);
        box_splits.dedup();
        snap_sorted_offsets(
            &text[byte_range.clone()],
            byte_range.start,
            infos,
            box_splits.iter_mut(),
            |slot| **slot,
            |slot, snapped| {
                *slot = snapped;
                true
            },
        );
        box_splits.retain(|&b| b > byte_range.start && b < byte_range.end);
        box_splits.dedup();
    }
    if analysis.is_plain_ascii
        && analysis.bidi_levels().is_empty()
        && analysis.paragraph_level().is_ltr()
        && !flattened.has_multiple_styles
        && box_splits.is_empty()
    {
        let style_index = flattened.runs.first().map_or(0, |r| r.style_index);
        out.push(ItemizedSegment {
            byte_range,
            char_range: 0..char_count,
            style_index,
            script: Script::from_bytes(*b"Latn"),
            bidi_level: BidiLevel::new(0),
        });
        return;
    }
    let slice = &text[byte_range.clone()];
    let mut box_idx = 0_usize;
    let mut chars = slice.char_indices().enumerate().peekable();
    let (mut seg_start_c, mut seg_start_b) = (0_usize, byte_range.start);
    while seg_start_c < char_count {
        let start_si = flattened.char_style_index(seg_start_c);
        let start_style = &flattened.styles[start_si as usize];
        let start_lvl = analysis.level_at(seg_start_c);
        let mut resolved_script = infos[seg_start_c].script;
        let start_ch = chars.next().map(|(_, (_, ch))| ch);
        let mut cjk_common_seen = start_ch.is_some_and(|ch| is_cjk_common_char(ch, resolved_script));
        while box_idx < box_splits.len() && box_splits[box_idx] <= seg_start_b {
            box_idx += 1;
        }
        let (end_c, end_b) = loop {
            let Some(&(ci, (rel_bi, ch))) = chars.peek() else { break (char_count, byte_range.end) };
            let bi = byte_range.start + rel_bi;
            if analysis.level_at(ci) != start_lvl {
                break (ci, bi);
            }
            if !infos[ci].is_grapheme_start() {
                chars.next();
                continue;
            }
            if box_idx < box_splits.len() && box_splits[box_idx] == bi {
                break (ci, bi);
            }
            let si = flattened.char_style_index(ci);
            if si != start_si && !flattened.styles[si as usize].same_shaping_as(start_style) {
                break (ci, bi);
            }
            let sc = infos[ci].script;
            if is_cjk_common_char(ch, sc) {
                if !is_neutral_script(resolved_script) && !is_cjk_script(resolved_script) {
                    break (ci, bi);
                }
                cjk_common_seen = true;
            } else if !is_neutral_script(sc) {
                if cjk_common_seen && !is_cjk_script(sc) {
                    break (ci, bi);
                }
                if is_neutral_script(resolved_script) {
                    resolved_script = sc;
                } else if sc != resolved_script {
                    break (ci, bi);
                }
            }
            chars.next();
        };
        let iso = if is_neutral_script(resolved_script) {
            if cjk_common_seen { Script::from_bytes(*b"Hani") } else { Script::from_bytes(*b"Latn") }
        } else {
            script_to_iso15924(resolved_script)
        };
        out.push(ItemizedSegment {
            byte_range: seg_start_b..end_b,
            char_range: seg_start_c..end_c,
            style_index: start_si,
            script: iso,
            bidi_level: start_lvl,
        });
        seg_start_c = end_c;
        seg_start_b = end_b;
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_CONTEXT_PAD, Shaper, new_check_slice};
    use crate::engine::{FamilyStack, SpanInput};
    use crate::fonts::locale::Synthesis;

    const INTER: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-Regular.ttf");

    #[test]
    fn new_check_slice_narrows_valid_edits_and_falls_back_on_mismatch() {
        let old = [b'a'; 80];
        let mut new = Vec::with_capacity(81);
        new.extend_from_slice(&old[..40]);
        new.push(b'Z');
        new.extend_from_slice(&old[40..]);

        let narrowed = new_check_slice(&old, &new, Some((40, 40, 41)));
        assert_eq!(narrowed.as_ptr(), new[40 - MAX_CONTEXT_PAD..].as_ptr());
        assert_eq!(narrowed.len(), 1 + 2 * MAX_CONTEXT_PAD);

        // None falls back to full slice.
        let full = new_check_slice(&old, &new, None);
        assert_eq!(full.as_ptr(), new.as_ptr());
        assert_eq!(full.len(), new.len());

        // Clamping at start and end.
        let mut near_start = vec![b'b'; 40];
        near_start.insert(3, b'Q');
        let ns = new_check_slice(&[b'b'; 40], &near_start, Some((3, 3, 4)));
        assert_eq!(ns.as_ptr(), near_start.as_ptr());
        assert_eq!(ns.len(), 4 + MAX_CONTEXT_PAD);

        let mut near_end = vec![b'c'; 40];
        near_end.insert(38, b'R');
        let ne = new_check_slice(&[b'c'; 40], &near_end, Some((38, 38, 39)));
        assert_eq!(ne.as_ptr(), near_end[38 - MAX_CONTEXT_PAD..].as_ptr());
        assert_eq!(ne.len(), near_end.len() - (38 - MAX_CONTEXT_PAD));

        // Pure deletion.
        let mut deleted = old.to_vec();
        deleted.drain(40..42);
        let del = new_check_slice(&old, &deleted, Some((40, 42, 40)));
        assert_eq!(del.as_ptr(), deleted[40 - MAX_CONTEXT_PAD..].as_ptr());
        assert_eq!(del.len(), 2 * MAX_CONTEXT_PAD);

        // Invalid / out-of-range bounds fall back to full slice.
        for bad in [(45, 40, 46), (40, 99, 41), (45, 45, 44), (40, 40, 99), (40, 41, 41)] {
            let got = new_check_slice(&old, &new, Some(bad));
            assert_eq!(got.len(), new.len(), "bad edit {bad:?} must fall back");
        }

        // Hidden changes outside claimed edit span fall back to full slice.
        let mut bad_prefix = new.clone();
        bad_prefix[2] = b'!';
        assert_eq!(new_check_slice(&old, &bad_prefix, Some((40, 40, 41))).len(), bad_prefix.len());

        let mut bad_suffix = new.clone();
        bad_suffix[79] = b'!';
        assert_eq!(new_check_slice(&old, &bad_suffix, Some((40, 40, 41))).len(), bad_suffix.len());
    }

    #[test]
    fn ascii_table_certifies_texts_matches_full_check_for_inter_cold_and_warm() {
        let style = SpanInput::plain(FamilyStack::from_slice(&[]), 14.0);
        let synth = Synthesis::default();
        let pad = "amber lantern orchard quiet harbor ".repeat(2);
        let mut warm = Shaper::new();

        let check = |shaper: &mut Shaper, old: &str, new: &str, edit: Option<(usize, usize, usize)>| {
            shaper.ascii_table_certifies_texts(1, INTER, 0, &synth, &style, old, new, edit)
        };

        // Clean plain-ASCII edit passes on both cold (build) and warm (cached) paths.
        let clean_old = format!("{pad}hello{pad}");
        let clean_new = format!("{pad}hallo{pad}");
        let e_pos = pad.len() + 1;
        assert!(check(&mut Shaper::new(), &clean_old, &clean_new, Some((e_pos, e_pos + 1, e_pos + 1))));
        assert!(check(&mut warm, &clean_old, &clean_new, Some((e_pos, e_pos + 1, e_pos + 1))));

        // Real Inter contextual arrow `-->` formed by deleting `'x'` from `"--x>"` is rejected.
        let pre_arrow = format!("{pad}a --x> b{pad}");
        let post_arrow = format!("{pad}a --> b{pad}");
        let x_pos = pad.len() + 4;
        assert!(check(&mut warm, &pre_arrow, &pre_arrow, Some((x_pos, x_pos, x_pos))));
        assert!(!check(&mut Shaper::new(), &pre_arrow, &post_arrow, Some((x_pos, x_pos + 1, x_pos))));
        assert!(!check(&mut warm, &pre_arrow, &post_arrow, Some((x_pos, x_pos + 1, x_pos))));

        // Non-ASCII insertion inside the edit window is rejected.
        let non_ascii = format!("{pad}h\u{00E9}llo{pad}");
        assert!(!check(&mut warm, &clean_old, &non_ascii, Some((e_pos, e_pos + 1, e_pos + 2))));

        // Out-of-range bounds still reject a dirty `new_text` via full fallback.
        assert!(!check(&mut warm, "hello", &post_arrow, Some((999, 999, 1001))));

        // Hidden change far outside the claimed edit span falls back and rejects.
        let hidden_old = format!("a --x> b {pad}hello");
        let hidden_new = format!("a -->  b {pad}hallo");
        let he = hidden_old.len() - 4;
        assert_eq!(hidden_old.len(), hidden_new.len());
        assert!(!check(&mut warm, &hidden_old, &hidden_new, Some((he, he + 1, he + 1))));

        // Unchanged failing `old_text` is still rejected even when `new_text` edits a clean tail.
        let dirty_old = format!("a --> b {pad}hello");
        let dirty_new = format!("a --> b {pad}hallo");
        let de = dirty_old.len() - 4;
        assert!(!check(&mut warm, &dirty_old, &dirty_new, Some((de, de + 1, de + 1))));
    }
}