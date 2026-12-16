//! Windowed incremental shaping helpers and `AsciiShapeTable` full-run certification for
//! contextual faces (`#8115`).

#![forbid(unsafe_code)]

use std::ops::Range;

use crate::fonts::collection::FontCollection;
use crate::fonts::locale::{Language, Script, Synthesis};

use super::super::analyze::Analysis;
use super::super::ascii_table::scan_plain_ascii;
use super::super::incremental::VerifiedFace;
use super::super::shaped::ShapedParagraphBuilder;
use super::super::spans::{FlattenedSpans, FlattenedStyles, SpanInput};
use super::super::unicode::script_to_harfrust;
use super::cache::{DataKey, InstanceKeyRef, PlanKeyRef};
use super::{AsciiTableState, Shaper, build_harfrust_features, itemize_segments_in, variations_iter};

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
    /// `AsciiShapeTable::can_shape` without falling through to HarfRust.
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
        let segments = itemize_segments_in(full_text, win_byte_range, analysis, &flattened, &[]);
        let policy = WindowPolicy { verified_faces, require_ascii_table };
        let mut grew = false;
        let mut ok = true;
        for seg in segments {
            let style = &flattened.styles[seg.style_index as usize];
            if !self.shape_segment(
                full_text,
                analysis,
                &flattened,
                style,
                seg.style_index,
                seg.byte_range,
                seg.char_range,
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
        if grew || self.retained_bytes() != self.last_reported_bytes {
            self.sync_retained_bytes();
        }
        ok
    }

    /// Returns `true` iff `self.ascii_fast_path` is enabled and the cached (or newly built)
    /// `AsciiShapeTable` for `(blob_data, face_index, synthesis, style, Latn, LTR)` certifies that
    /// BOTH `old_text` and `new_text` are 100% clean plain ASCII (with `whole_text = true`) so no
    /// contextual `GSUB`/`GPOS` lookup can fire anywhere in either paragraph.
    pub(crate) fn ascii_table_certifies_texts(
        &mut self,
        blob_id: u64,
        blob_data: &[u8],
        face_index: u32,
        synthesis: &Synthesis,
        style: &SpanInput<'_>,
        old_text: &str,
        new_text: &str,
    ) -> bool {
        if !self.ascii_fast_path {
            return false;
        }
        let (Some(old_mask), Some(new_mask)) =
            (scan_plain_ascii(old_text.as_bytes()), scan_plain_ascii(new_text.as_bytes()))
        else {
            return false;
        };
        build_harfrust_features(style, &mut self.features_scratch);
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
                    table.can_shape(old_text.as_bytes(), old_mask, true, true)
                        && table.can_shape(new_text.as_bytes(), new_mask, true, true)
                }
                AsciiTableState::Ineligible | AsciiTableState::Cold(_) => false,
            };
        }
        let Ok(font_ref) = harfrust::FontRef::from_index(blob_data, face_index) else {
            return false;
        };
        let hb_script = script_to_harfrust(script);
        let hb_lang = style.locale.and_then(|l| l.as_str().parse::<harfrust::Language>().ok());
        let (shaper_data, _) = self.data_cache.get_or_insert_with(
            DataKey { blob_id, index: face_index },
            || harfrust::ShaperData::new(&font_ref),
        );
        let (instance, _) = self.instance_cache.get_or_insert_with(inst_key, || {
            harfrust::ShaperInstance::from_variations(&font_ref, variations_iter(synthesis, style.variations))
        });
        let harf_shaper = shaper_data.shaper(&font_ref).instance(Some(instance)).build();
        let (plan, _) = self.plan_cache.get_or_insert_with(plan_key, || {
            harfrust::ShapePlan::new(
                &harf_shaper,
                harfrust::Direction::LeftToRight,
                Some(hb_script),
                hb_lang.as_ref(),
                &self.features_scratch,
            )
        });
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
            t.can_shape(old_text.as_bytes(), old_mask, true, true)
                && t.can_shape(new_text.as_bytes(), new_mask, true, true)
        });
        self.ascii_cache.insert(
            plan_key,
            built.map_or(AsciiTableState::Ineligible, |t| AsciiTableState::Ready(std::sync::Arc::from(t))),
        );
        self.sync_retained_bytes();
        certified
    }
}