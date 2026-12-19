//! Single-lock grapheme-cluster font fallback selector and per-shape matched-face bucket cache.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::ops::{ControlFlow, Range};

use crate::fonts::blob::FontBlob;
use crate::fonts::collection::{FaceInfo, FamilyId, FontCollection, matching};
use crate::fonts::locale::{Attributes, Language, Script};

use super::super::analyze::Analysis;
use super::super::ascii_table::{ASCII_START, PUNCT_CHARS, scan_plain_ascii, scan_punct_bits};
use super::super::spans::FlattenedSpans;
use super::cluster_map::{Coverage, GraphemeCluster, SelectedFace};
use super::{Shaper, window};

/// Flat per-shape scratch cache of matched `(FamilyId, Attributes)` face slices, avoiding repeated
/// `FontCollection` read-lock acquisitions and `visit_matching_faces` scans across clusters.
#[derive(Default)]
pub(super) struct FaceBucketCache {
    buckets: Vec<(FamilyId, Attributes, u32, u32)>,
    faces: Vec<FaceInfo>,
    last_query: Option<(u32, bool, bool, Script)>,
    collection_epoch: Option<u64>,
}

impl FaceBucketCache {
    #[inline]
    pub(super) fn begin_shape(&mut self) {
        self.buckets.clear();
        self.faces.clear();
        self.last_query = None;
        self.collection_epoch = None;
    }

    pub(super) fn clear_and_shrink(&mut self) {
        self.buckets.clear();
        self.buckets.shrink_to(0);
        self.faces.clear();
        self.faces.shrink_to(0);
        self.last_query = None;
        self.collection_epoch = None;
    }

    #[inline]
    pub(super) fn retained_bytes(&self) -> usize {
        self.buckets.capacity() * std::mem::size_of::<(FamilyId, Attributes, u32, u32)>()
            + self.faces.capacity() * std::mem::size_of::<FaceInfo>()
    }

    #[inline]
    fn get_faces(&self, fid: FamilyId, attrs: Attributes) -> Option<&[FaceInfo]> {
        let attrs = matching::sanitize_attributes(attrs);
        let &(_, _, s, e) = self.buckets.iter().find(|&&(f, a, _, _)| f == fid && a == attrs)?;
        Some(&self.faces[s as usize..e as usize])
    }
}

/// Evaluates `face` against `cluster` and updates `best`, returning `Break` on complete coverage.
#[inline]
fn probe_face_coverage(
    fid: FamilyId,
    face: &FaceInfo,
    attrs: Attributes,
    is_emoji: bool,
    cluster: &GraphemeCluster,
    best: &mut Option<(SelectedFace, Coverage)>,
) -> ControlFlow<()> {
    let Some(cm) = face.charmap_index().charmap(face.blob().data()) else {
        return ControlFlow::Continue(());
    };
    let cov = cluster.coverage(&cm);
    let better = match best {
        None => true,
        Some((_, bc)) => cov > *bc,
    };
    if better {
        let synth = face.synthesis(attrs.width, attrs.style, attrs.weight);
        *best = Some((
            SelectedFace { family: Some(fid), face: face.clone(), synthesis: synth, is_emoji },
            cov,
        ));
        if cov.is_complete() {
            return ControlFlow::Break(());
        }
    }
    ControlFlow::Continue(())
}

#[inline]
fn has_usable_coverage(best: &Option<(SelectedFace, Coverage)>) -> bool {
    best.as_ref().is_some_and(|(_, cov)| cov.covered > 0 || cov.total == 0)
}

/// Whether a non-emoji cluster inside a CJK or `SCRIPT_FONTS` segment carries a character of that
/// script (including CJK fullwidth punctuation) and should try registered script fallbacks ahead
/// of appended symbol/math tails while leaving neutral symbols (such as `→` or `⌘`) and Latin runs
/// on the symbol stack.
#[inline]
fn cluster_prefers_script_fallback(
    script: Script,
    is_emoji: bool,
    cluster: &GraphemeCluster,
) -> bool {
    if is_emoji {
        return false;
    }
    let bytes = script.to_bytes();
    if matches!(&bytes, b"Hani" | b"Hira" | b"Kana" | b"Hang" | b"Bopo") {
        return cluster.chars.iter().any(|&(ch, _, contrib)| {
            contrib && (crate::fonts::system_fonts::is_cjk(ch) || rune_unicode::script(ch).is_cjk())
        });
    }
    let Some(sf) = crate::fonts::fallback::SCRIPT_FONTS
        .iter()
        .find(|sf| *sf.script == bytes)
    else {
        return false;
    };
    cluster.chars.iter().any(|&(ch, _, contrib)| {
        contrib && (sf.covers(ch) || rune_unicode::script(ch).iso15924_tag() == bytes)
    })
}

#[allow(clippy::too_many_arguments)]
fn select_face_for_cluster_split(
    collection: &FontCollection,
    families: &[FamilyId],
    explicit_len: usize,
    attrs: Attributes,
    script: Script,
    language: Option<Language>,
    cluster: &GraphemeCluster,
    family_buf: &mut Vec<FamilyId>,
) -> Option<SelectedFace> {
    let is_emoji = cluster.is_emoji();
    let mut best: Option<(SelectedFace, Coverage)> = None;
    let best_cell = RefCell::new(&mut best);
    let _cf = collection.for_each_cluster_face(
        families,
        explicit_len,
        attrs,
        is_emoji,
        script,
        language,
        family_buf,
        |fid, face| probe_face_coverage(fid, face, attrs, is_emoji, cluster, *best_cell.borrow_mut()),
        || has_usable_coverage(&best_cell.borrow()),
    );
    best.map(|(f, _)| f)
}

/// Selects the best face from `collection` for `cluster` across `families`, script fallbacks,
/// emoji generic fallback (when `cluster.is_emoji()`), and last-resort generic families under a
/// single collection read lock.
pub fn select_face_for_cluster(
    collection: &FontCollection,
    families: &[FamilyId],
    attrs: Attributes,
    script: Script,
    language: Option<Language>,
    cluster: &GraphemeCluster,
    family_buf: &mut Vec<FamilyId>,
) -> Option<SelectedFace> {
    select_face_for_cluster_split(collection, families, families.len(), attrs, script, language, cluster, family_buf)
}

/// Like [`select_face_for_cluster`], reusing cached matched face buckets across clusters within
/// one `Shaper::shape_into` pass (zero collection locks once the segment's family buckets are warm).
#[allow(clippy::too_many_arguments)]
pub(super) fn select_face_for_cluster_cached(
    collection: &FontCollection,
    style_idx: u32,
    families: &[FamilyId],
    explicit_len: usize,
    attrs: Attributes,
    script: Script,
    language: Option<Language>,
    cluster: &GraphemeCluster,
    family_buf: &mut Vec<FamilyId>,
    cache: &mut FaceBucketCache,
) -> Option<SelectedFace> {
    let epoch = collection.mutation_epoch();
    if cache.collection_epoch != Some(epoch) {
        cache.begin_shape();
        cache.collection_epoch = Some(epoch);
    }
    let is_emoji = cluster.is_emoji();
    let prefer_script =
        explicit_len < families.len() && cluster_prefers_script_fallback(script, is_emoji, cluster);
    let split = if prefer_script {
        explicit_len
    } else {
        families.len()
    };
    let query = (style_idx, is_emoji, prefer_script, script);
    if cache.last_query != Some(query) {
        collection.populate_cluster_buckets(
            families,
            split,
            attrs,
            is_emoji,
            script,
            language,
            family_buf,
            &mut cache.buckets,
            &mut cache.faces,
        );
        cache.last_query = Some(query);
    }
    let mut best: Option<(SelectedFace, Coverage)> = None;
    for &fid in family_buf.iter() {
        let Some(faces) = cache.get_faces(fid, attrs) else { continue };
        for face in faces {
            if probe_face_coverage(fid, face, attrs, is_emoji, cluster, &mut best).is_break() {
                return best.map(|(f, _)| f);
            }
        }
    }
    if has_usable_coverage(&best) {
        return best.map(|(f, _)| f);
    }
    // Cold fallback: probe last-resort generics and remaining families under one lock.
    cache.last_query = None;
    select_face_for_cluster_split(collection, families, split, attrs, script, language, cluster, family_buf)
}

/// Checks if a single face covers every printable ASCII byte in `used_mask`.
pub fn face_covers_ascii(face: &FaceInfo, used_mask: u128) -> bool {
    face_covers_ascii_or_punct(face, used_mask & super::super::ascii_table::PRINTABLE_MASK, false)
}

/// Checks if `face` covers every printable ASCII byte and admitted UI punctuation slot in
/// `used_mask`. When `ascii_covered` is `true`, printable ASCII (`0x20..=0x7E`) is already known
/// covered by the caller's primary-face hint, so only UI punctuation bits are probed.
pub(super) fn face_covers_ascii_or_punct(face: &FaceInfo, used_mask: u128, ascii_covered: bool) -> bool {
    let punct_bits = scan_punct_bits(used_mask);
    if ascii_covered && punct_bits == 0 {
        return true;
    }
    let Some(cm) = face.charmap_index().charmap(face.blob().data()) else { return false };
    if !ascii_covered {
        for b in ASCII_START..=0x7E_u8 {
            if (used_mask & (1_u128 << b)) != 0 && cm.map(u32::from(b)).is_none_or(|g| g == 0) {
                return false;
            }
        }
    }
    let mut rem = punct_bits;
    while rem != 0 {
        let slot = rem.trailing_zeros() as usize;
        if cm.map(PUNCT_CHARS[slot]).is_none_or(|g| g == 0) {
            return false;
        }
        rem &= rem - 1;
    }
    true
}

const PRE_TRAK_SCRATCH_CAP_LIMIT: usize = 256;

impl Shaper {
    /// Takes the reusable pre-selected exact-spacing scratch buffer for one cold layout pass.
    #[inline]
    pub(crate) fn take_pre_trak_scratch(&mut self) -> Vec<(Range<usize>, f32)> {
        let mut buf = std::mem::take(&mut self.pre_trak_scratch);
        buf.clear();
        buf
    }

    /// Clears `buf` (capping retained capacity), stores it back on `Shaper`, and refreshes the
    /// `rune.text.shaper` retained-byte counter if its capacity changed.
    #[inline]
    pub(crate) fn put_pre_trak_scratch(&mut self, mut buf: Vec<(Range<usize>, f32)>) {
        buf.clear();
        if buf.capacity() > PRE_TRAK_SCRATCH_CAP_LIMIT {
            buf.shrink_to(PRE_TRAK_SCRATCH_CAP_LIMIT);
        }
        self.pre_trak_scratch = buf;
        if self.retained_bytes() != self.last_reported_bytes {
            self.sync_retained_bytes();
        }
    }

    /// Dry-run of `(StyleRun × Script × BidiLevel)` itemization and grapheme-cluster face
    /// selection over an already-computed [`Analysis`] (no inline boxes, no glyph shaping).
    ///
    /// Invokes `on_run(byte_range, font_size, blob, face_index)` in ascending logical order,
    /// stopping and returning `false` on any missing face or `false` callback result.
    pub(crate) fn select_face_runs(
        &mut self,
        text: &str,
        analysis: &Analysis,
        flattened: &FlattenedSpans<'_, '_>,
        collection: &FontCollection,
        mut on_run: impl FnMut(Range<usize>, f32, &FontBlob, u32) -> bool,
    ) -> bool {
        if text.is_empty() || flattened.styles.is_empty() {
            return text.is_empty();
        }
        let prev_hint = self.ascii_font_hint.take();
        self.face_buckets.begin_shape();
        let mut segments = std::mem::take(&mut self.segments_scratch);
        let mut box_splits = std::mem::take(&mut self.box_splits_scratch);
        window::itemize_segments_into(
            text,
            0..text.len(),
            analysis,
            flattened,
            &[],
            &mut box_splits,
            &mut segments,
        );
        let infos = analysis.char_info();
        let mut ok = true;
        for seg in &segments {
            let style = &flattened.styles[seg.style_index as usize];
            let byte_range = seg.byte_range.clone();
            let char_range = seg.char_range.clone();
            let seg_text = &text[byte_range.clone()];
            let ascii_mask = (self.ascii_fast_path
                && seg.bidi_level.is_ltr()
                && seg.script == Script::from_bytes(*b"Latn")
                && byte_range.len() == char_range.len())
                .then(|| scan_plain_ascii(seg_text.as_bytes()))
                .flatten();
            if let Some(used_mask) = ascii_mask {
                let uniform_font = !flattened.has_multiple_styles
                    || flattened.char_style_indices[char_range.clone()]
                        .iter()
                        .all(|&si| flattened.styles[si as usize].same_font_query_as(style));
                if uniform_font
                    && let Some(matched) = self.select_ascii_face(collection, style, used_mask)
                {
                    if !on_run(
                        byte_range,
                        style.font_size,
                        matched.face.blob(),
                        matched.face.index(),
                    ) {
                        ok = false;
                        break;
                    }
                    continue;
                }
            }
            let mut char_offsets = std::mem::take(&mut self.char_offsets_scratch);
            char_offsets.clear();
            char_offsets.reserve(char_range.len() + 1);
            for (rel_b, _) in seg_text.char_indices() {
                char_offsets.push(byte_range.start + rel_b);
            }
            char_offsets.push(byte_range.end);

            let (mut run_c_start, mut cur_face, mut c) = (0_usize, None::<SelectedFace>, 0_usize);
            while c < char_range.len() {
                let mut g_end = c + 1;
                while g_end < char_range.len()
                    && !infos[char_range.start + g_end].is_grapheme_start()
                {
                    g_end += 1;
                }
                let c_si = flattened.char_style_index(char_range.start + c);
                let c_style = &flattened.styles[c_si as usize];
                self.cluster_scratch.populate(
                    text,
                    infos,
                    (char_range.start + c)..(char_range.start + g_end),
                    char_offsets[c]..char_offsets[g_end],
                );
                let Some(next_face) = select_face_for_cluster_cached(
                    collection,
                    c_si,
                    &c_style.families,
                    c_style.families.explicit_len(),
                    c_style.attributes(),
                    seg.script,
                    c_style.locale,
                    &self.cluster_scratch,
                    &mut self.family_scratch,
                    &mut self.face_buckets,
                ) else {
                    ok = false;
                    break;
                };
                match &cur_face {
                    Some(prev)
                        if prev.same_instance(&next_face)
                            && prev.is_emoji == next_face.is_emoji => {}
                    Some(_) => {
                        let face = cur_face.take().unwrap();
                        let rb = char_offsets[run_c_start]..char_offsets[c];
                        let rs = flattened.char_style_index(char_range.start + run_c_start);
                        let r_style = &flattened.styles[rs as usize];
                        if !on_run(rb, r_style.font_size, face.face.blob(), face.face.index()) {
                            ok = false;
                            break;
                        }
                        run_c_start = c;
                        cur_face = Some(next_face);
                    }
                    None => {
                        run_c_start = c;
                        cur_face = Some(next_face);
                    }
                }
                c = g_end;
            }
            if ok && let Some(face) = cur_face {
                let rb = char_offsets[run_c_start]..char_offsets[char_range.len()];
                let rs = flattened.char_style_index(char_range.start + run_c_start);
                let r_style = &flattened.styles[rs as usize];
                if !on_run(rb, r_style.font_size, face.face.blob(), face.face.index()) {
                    ok = false;
                }
            }
            self.char_offsets_scratch = char_offsets;
            if !ok {
                break;
            }
        }
        self.segments_scratch = segments;
        self.box_splits_scratch = box_splits;
        self.ascii_font_hint = prev_hint;
        if self.retained_bytes() != self.last_reported_bytes {
            self.sync_retained_bytes();
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts::blob::FontBlob;
    use crate::fonts::locale::{FontStyle, FontWeight, FontWidth};

    #[test]
    fn cached_bucket_lookup_hits_for_nan_and_clamped_attributes() {
        const INTER_REG: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
        let mut col = FontCollection::new();
        col.register_fonts(FontBlob::from_static(INTER_REG), None);
        let fid = col.family_id("Inter").unwrap();
        let mut cluster = GraphemeCluster::default();
        cluster.chars.push(('A', false, true));
        let (latn, mut fam_buf, mut cache) = (Script::from_bytes(*b"Latn"), Vec::new(), FaceBucketCache::default());
        let nan_attrs = Attributes::new(FontWidth::from_ratio(f32::NAN), FontStyle::Oblique(Some(f32::NAN)), FontWeight::new(f32::NAN));
        let clamped = Attributes::new(FontWidth::from_ratio(999.0), FontStyle::Oblique(Some(120.0)), FontWeight::new(9999.0));
        for (idx, attrs) in [(0, nan_attrs), (1, clamped)] {
            let sel = select_face_for_cluster_cached(&col, idx, &[fid], 1, attrs, latn, None, &cluster, &mut fam_buf, &mut cache).unwrap();
            assert_eq!(sel.family, Some(fid));
            assert_eq!(cache.last_query, Some((idx, false, false, latn)));
            assert_eq!(cache.get_faces(fid, attrs).map(<[FaceInfo]>::len), Some(1));
        }
        assert_eq!(cache.buckets.len(), 2);
        let inf_attrs = Attributes::new(FontWidth::from_ratio(f32::INFINITY), FontStyle::Oblique(Some(f32::INFINITY)), FontWeight::new(f32::NEG_INFINITY));
        let sel = select_face_for_cluster_cached(&col, 2, &[fid], 1, inf_attrs, latn, None, &cluster, &mut fam_buf, &mut cache).unwrap();
        assert_eq!(sel.family, Some(fid));
        assert_eq!(cache.last_query, Some((2, false, false, latn)));
        assert_eq!(cache.buckets.len(), 2);
        assert_eq!(cache.get_faces(fid, inf_attrs).map(<[FaceInfo]>::len), Some(1));
    }
}
