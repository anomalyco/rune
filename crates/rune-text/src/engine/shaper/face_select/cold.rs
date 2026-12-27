//! Cold cache-miss insertion, eviction/shrink, fallback face selection, per-cluster ASCII
//! fallback, and pre-`trak` dry-run helpers outlined from [`super`].

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::ops::Range;

use crate::engine::BidiLevel;
use crate::engine::analyze::Analysis;
use crate::engine::ascii_table::{
    ASCII_END, ASCII_START, PUNCT_CHARS, is_format_ignorable_punct, scan_plain_ascii,
};
use crate::engine::shaped::ShapedParagraphBuilder;
use crate::engine::spans::FlattenedSpans;
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::{FaceInfo, FamilyId, FontCollection};
use crate::fonts::locale::{Attributes, Language, Script};

use super::super::cache::{HotProbe, oldest_slot};
use super::super::cluster_map::{Coverage, GraphemeCluster, SelectedFace};
use super::super::{Shaper, window};
use super::{
    ASCII_COV_CACHE_SLOTS, AsciiCovEntry, AsciiCoverageCache, CachedFace, FIRST_FACE_CACHE_SLOTS,
    FIRST_FACE_MAX_PREFIX, FaceBucketCache, FirstFaceCache, FirstFaceEntry, FirstFacePick,
    SelectedFaceRef, face_allowed, has_usable_coverage, probe_face_coverage,
    select_face_for_cluster_cached, step_scalar,
};

const PRE_TRAK_SCRATCH_CAP_LIMIT: usize = 256;

pub(super) struct ClusterFaceQuery<'a> {
    pub(super) families: &'a [FamilyId],
    pub(super) explicit_len: usize,
    pub(super) attrs: Attributes,
    pub(super) script: Script,
    pub(super) language: Option<Language>,
}

pub(super) struct AsciiRunEnv<'a, 'f, 's> {
    pub(super) text: &'a str,
    pub(super) analysis: &'a Analysis,
    pub(super) flattened: &'a FlattenedSpans<'f, 's>,
    pub(super) byte_range: Range<usize>,
    pub(super) char_range: Range<usize>,
    pub(super) script: Script,
    pub(super) bidi_level: BidiLevel,
    pub(super) collection: &'a FontCollection,
    pub(super) allow_segmented_ascii: bool,
    pub(super) win_policy: Option<window::WindowPolicy<'a>>,
}

pub(super) struct AsciiSubRun {
    pub(super) chars: Range<usize>,
    pub(super) bytes: Range<usize>,
}

pub(super) struct AsciiRunState {
    pub(super) run_start_c: usize,
    pub(super) run_start_b: usize,
    pub(super) cur_face: Option<CachedFace>,
    pub(super) cur_req_ascii: bool,
    pub(super) cur_mask: Option<u128>,
    pub(super) cur_single_style: bool,
}

impl FirstFaceCache {
    #[cold]
    #[inline(never)]
    pub(super) fn insert_slow_slot(
        &mut self, collection: &FontCollection, identity: (u64, u64),
        families: &[FamilyId], attrs: Attributes, pin: Option<u8>,
    ) -> Option<FirstFacePick> {
        #[cfg(test)] { self.misses = self.misses.saturating_add(1); }
        let matched = collection.first_matching_face(families, attrs);
        if collection.cache_identity() != identity { return matched.map(FirstFacePick::Owned); }
        let prefix_len = match &matched {
            Some(m) => match families.iter().position(|&id| id == m.family) {
                Some(pos) if pos < FIRST_FACE_MAX_PREFIX => pos + 1,
                _ => return matched.map(FirstFacePick::Owned),
            },
            None if families.len() <= FIRST_FACE_MAX_PREFIX => families.len(),
            None => return None,
        };
        let mut prefix = [FamilyId::new(0); FIRST_FACE_MAX_PREFIX];
        prefix[..prefix_len].copy_from_slice(&families[..prefix_len]);
        let len = usize::from(self.len);
        let slot = if len < FIRST_FACE_CACHE_SLOTS { self.len = (len + 1) as u8; len }
        else { self.evictions = self.evictions.wrapping_add(1); oldest_slot(&self.stamps, self.tick, pin) };
        let has = matched.is_some();
        self.entries[slot] = Some(FirstFaceEntry { attrs, prefix, prefix_len: prefix_len as u8, matched, cov: None });
        let t = self.tick.wrapping_add(1);
        (self.tick, self.stamps[slot], self.last) = (t, t, slot as u8);
        has.then_some(FirstFacePick::Slot(slot as u8))
    }
}

impl AsciiCoverageCache {
    #[cold]
    #[inline(never)]
    pub(super) fn insert_slow(
        &mut self,
        face: &FaceInfo,
        blob_id: u64,
        face_index: u32,
    ) -> Option<(u128, u16)> {
        #[cfg(test)] { self.misses = self.misses.saturating_add(1); }
        let entry = match face.charmap_index().charmap(face.blob().data()) {
            Some(cm) => {
                let mut mask = 0_u128;
                for b in ASCII_START..=ASCII_END {
                    if cm.map(u32::from(b)).is_some_and(|g| g != 0) {
                        mask |= 1_u128 << b;
                    }
                }
                let mut punct_mask = 0_u16;
                for (slot, &ch) in PUNCT_CHARS.iter().enumerate() {
                    if is_format_ignorable_punct(slot) || cm.map(ch).is_some_and(|g| g != 0) {
                        punct_mask |= 1_u16 << slot;
                    }
                }
                AsciiCovEntry { mask, blob_id, face_index, punct_mask, has_charmap: true }
            }
            None => AsciiCovEntry { mask: 0, blob_id, face_index, punct_mask: 0, has_charmap: false },
        };
        let keep = usize::from(self.len).min(ASCII_COV_CACHE_SLOTS - 1);
        if keep > 0 {
            self.entries.copy_within(0..keep, 1);
        }
        self.entries[0] = entry;
        self.len = (keep + 1) as u8;
        entry.has_charmap.then_some((entry.mask, entry.punct_mask))
    }
}

impl FaceBucketCache {
    #[cold]
    #[inline(never)]
    pub(in crate::engine::shaper) fn clear_and_shrink(&mut self) {
        self.buckets.clear();
        self.buckets.shrink_to(0);
        self.faces.clear();
        self.faces.shrink_to(0);
        self.last_query = None;
        self.collection_epoch = None;
        self.cov_collection_id = 0;
        self.ascii_cov.clear();
        self.first_face.clear();
        self.first_face.style_metrics.clear_and_shrink();
    }
}

#[cold]
#[inline(never)]
pub(super) fn select_face_for_cluster_split(
    collection: &FontCollection,
    query: &ClusterFaceQuery<'_>,
    cluster: &GraphemeCluster,
    family_buf: &mut Vec<FamilyId>,
) -> Option<SelectedFace> {
    let is_emoji = cluster.is_emoji();
    let mut best: Option<(SelectedFace, Coverage)> = None;
    let best_cell = RefCell::new(&mut best);
    let _cf = collection.for_each_cluster_face(
        query.families,
        query.explicit_len,
        query.attrs,
        is_emoji,
        query.script,
        query.language,
        family_buf,
        |fid, face| {
            probe_face_coverage(
                fid,
                face,
                query.attrs,
                is_emoji,
                cluster,
                None,
                *best_cell.borrow_mut(),
            )
        },
        || has_usable_coverage(&best_cell.borrow()),
    );
    best.map(|(f, _)| f)
}

#[cold]
#[inline(never)]
pub(super) fn mask_ascii_cov_for_ranges(face: &FaceInfo, (mut mask, mut punct_mask): (u128, u16)) -> (u128, u16) {
    for b in ASCII_START..=ASCII_END {
        if (mask & (1_u128 << b)) != 0 && !face.allows_codepoint(u32::from(b)) {
            mask &= !(1_u128 << b);
        }
    }
    for (slot, &ch) in PUNCT_CHARS.iter().enumerate() {
        if (punct_mask & (1_u16 << slot)) != 0 && !is_format_ignorable_punct(slot) && !face.allows_char(ch) {
            punct_mask &= !(1_u16 << slot);
        }
    }
    (mask, punct_mask)
}

#[cold]
#[inline(never)]
pub(super) fn face_covers_ascii(face: &FaceInfo, used_mask: u128) -> bool {
    let Some(cm) = face.charmap_index().charmap(face.blob().data()) else { return false };
    for b in ASCII_START..=ASCII_END {
        if (used_mask & (1_u128 << b)) != 0
            && (!face.allows_codepoint(u32::from(b)) || cm.map(u32::from(b)).is_none_or(|g| g == 0))
        {
            return false;
        }
    }
    true
}

#[cold]
#[inline(never)]
pub(super) fn fallback_ascii_sub_run(
    shaper: &mut Shaper,
    env: &AsciiRunEnv<'_, '_, '_>,
    sub: AsciiSubRun,
    state: &mut AsciiRunState,
    builder: &mut ShapedParagraphBuilder,
    grew: &mut bool,
) -> bool {
    let infos = env.analysis.char_info();
    let seg_bytes = &env.text.as_bytes()[env.byte_range.clone()];
    let style_indices = &env.flattened.char_style_indices[env.char_range.clone()];
    let is_ascii = seg_bytes.len() == style_indices.len();
    let (mut gc, mut gb) = (sub.chars.start, sub.bytes.start);
    while gc < sub.chars.end {
        let (_, g_step) = step_scalar(seg_bytes, gb, is_ascii);
        let (mut g_end_c, mut g_end_b) = (gc + 1, gb + g_step);
        while g_end_c < sub.chars.end && !infos[env.char_range.start + g_end_c].is_grapheme_start() {
            let (_, step) = step_scalar(seg_bytes, g_end_b, is_ascii);
            g_end_c += 1;
            g_end_b += step;
        }
        let g_si = style_indices[gc];
        let g_style = &env.flattened.styles[g_si as usize];
        shaper.cluster_scratch.populate(
            env.text,
            infos,
            (env.char_range.start + gc)..(env.char_range.start + g_end_c),
            (env.byte_range.start + gb)..(env.byte_range.start + g_end_b),
        );
        let Some(next_face) = select_face_for_cluster_cached(
            env.collection,
            g_si,
            &g_style.families,
            g_style.families.explicit_len(),
            g_style.attributes(),
            env.script,
            g_style.locale,
            &shaper.cluster_scratch,
            &mut shaper.family_scratch,
            &mut shaper.face_buckets,
        ) else {
            (state.cur_mask, state.cur_single_style, gc, gb) = (None, false, g_end_c, g_end_b);
            continue;
        };
        let Some(next_req) =
            face_allowed(env.win_policy, next_face.face.blob(), next_face.face.index())
        else {
            return false;
        };
        let next_ref = SelectedFaceRef::from_selected(&next_face);
        let same = state.cur_face.as_ref().is_some_and(|prev| {
            let pr = prev.as_ref(shaper.face_buckets.first_face());
            pr.same_instance(next_ref) && pr.is_emoji == next_ref.is_emoji
        });
        if same {
            (state.cur_mask, state.cur_single_style) = (None, false);
        } else {
            if let Some(face) = state.cur_face.take() {
                let rb = (env.byte_range.start + state.run_start_b)..(env.byte_range.start + gb);
                let rc = (env.char_range.start + state.run_start_c)..(env.char_range.start + gc);
                let rs = style_indices[state.run_start_c];
                if !shaper.shape_single_run(
                    env.text,
                    env.analysis,
                    env.flattened,
                    &env.flattened.styles[rs as usize],
                    rs,
                    rb,
                    rc,
                    env.script,
                    env.bidi_level,
                    face,
                    state.cur_mask,
                    state.cur_single_style,
                    builder,
                    grew,
                    env.allow_segmented_ascii,
                    state.cur_req_ascii,
                    HotProbe::Lookup,
                ) {
                    return false;
                }
            }
            (state.run_start_c, state.run_start_b) = (gc, gb);
            (state.cur_face, state.cur_req_ascii, state.cur_mask, state.cur_single_style) =
                (Some(CachedFace::Owned(next_face)), next_req, None, false);
        }
        gc = g_end_c;
        gb = g_end_b;
    }
    debug_assert_eq!(gb, sub.bytes.end);
    true
}

impl Shaper {
    /// Takes the reusable pre-selected exact-spacing scratch buffer for one cold layout pass.
    #[cold]
    #[inline(never)]
    pub(crate) fn take_pre_trak_scratch(&mut self) -> Vec<(Range<usize>, f32)> {
        let mut buf = std::mem::take(&mut self.pre_trak_scratch);
        buf.clear();
        buf
    }

    /// Clears `buf` (capping retained capacity), stores it back on `Shaper`, and refreshes the
    /// `rune.text.shaper` retained-byte counter if its capacity changed.
    #[cold]
    #[inline(never)]
    pub(crate) fn put_pre_trak_scratch(&mut self, mut buf: Vec<(Range<usize>, f32)>) {
        buf.clear();
        if buf.capacity() > PRE_TRAK_SCRATCH_CAP_LIMIT {
            buf.shrink_to(PRE_TRAK_SCRATCH_CAP_LIMIT);
        }
        self.pre_trak_scratch = buf;
        self.sync_retained_bytes();
    }

    /// Dry-run of `(StyleRun × Script × BidiLevel)` itemization and grapheme-cluster face
    /// selection over an already-computed [`Analysis`] (no inline boxes, no glyph shaping).
    ///
    /// Invokes `on_run(byte_range, font_size, blob, face_index)` in ascending logical order,
    /// stopping and returning `false` on any missing face or `false` callback result.
    #[cold]
    #[inline(never)]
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
        let identity = collection.cache_identity();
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
                let mut last_ok_si = seg.style_index;
                let uniform_font = seg.uniform_font_query
                    || !flattened.has_multiple_styles
                    || flattened.char_style_indices[char_range.clone()].iter().all(|&si| {
                        if si == last_ok_si || si == seg.style_index {
                            return true;
                        }
                        let ok = flattened.styles[si as usize].same_font_query_as(style);
                        if ok { last_ok_si = si; }
                        ok
                    });
                if uniform_font
                    && let Some(matched) = self.face_buckets.select_ascii_face_cached(
                        collection, identity, &style.families, style.attributes(), used_mask, None, None,
                    )
                {
                    let sel = matched.as_ref(self.face_buckets.first_face());
                    if !on_run(byte_range, style.font_size, sel.face.blob(), sel.face.index()) {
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
        self.sync_retained_bytes();
        ok
    }
}
