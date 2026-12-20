//! Single-lock grapheme-cluster font fallback selector and per-shape matched-face bucket cache.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::cell::RefCell;
use std::ops::{ControlFlow, Range};

use crate::fonts::blob::FontBlob;
use crate::fonts::collection::{FaceInfo, FamilyId, FontCollection, MatchedFace, matching};
use crate::fonts::locale::{Attributes, Language, Script};

use super::super::BidiLevel;
use super::super::analyze::Analysis;
use super::super::ascii_table::{
    ASCII_END, ASCII_START, PRINTABLE_MASK, PUNCT_CHARS, decode_punct_at,
    is_format_ignorable_punct, punct_tok, scan_plain_ascii, scan_punct_bits,
};
use super::super::shaped::ShapedParagraphBuilder;
use super::super::spans::FlattenedSpans;
use super::cluster_map::{Coverage, GraphemeCluster, SelectedFace};
use super::{Shaper, window};

pub(super) const FIRST_FACE_CACHE_SLOTS: usize = 16;
const FIRST_FACE_MAX_PREFIX: usize = 4;
/// Unallocated `(collection_id, mutation_epoch)` sentinel (`collection_id` starts at `1`).
const EMPTY_CACHE_IDENTITY: (u64, u64) = (0, u64::MAX);

struct FirstFaceEntry {
    attrs: Attributes,
    prefix: [FamilyId; FIRST_FACE_MAX_PREFIX],
    prefix_len: u8,
    matched: Option<MatchedFace>,
}

/// Inline MRU cache of [`FontCollection::first_matching_face`] results keyed by sanitized
/// [`Attributes`] and the winning family prefix (up to 4 [`FamilyId`]s), validated against
/// `(collection_id, mutation_epoch)` and cleared on mismatch or [`Shaper::clear_caches`]
/// (zero TLS, zero heap `Vec`s).
pub(in crate::engine) struct FirstFaceCache {
    entries: [Option<FirstFaceEntry>; FIRST_FACE_CACHE_SLOTS],
    len: u8,
    identity: (u64, u64),
    #[cfg(test)]
    misses: usize,
}

impl Default for FirstFaceCache {
    #[inline]
    fn default() -> Self {
        Self {
            entries: [const { None }; FIRST_FACE_CACHE_SLOTS],
            len: 0,
            identity: EMPTY_CACHE_IDENTITY,
            #[cfg(test)]
            misses: 0,
        }
    }
}

impl FirstFaceCache {
    #[inline]
    fn clear(&mut self) {
        for slot in &mut self.entries[..usize::from(self.len)] { *slot = None; }
        self.len = 0;
        self.identity = EMPTY_CACHE_IDENTITY;
    }

    #[inline]
    fn sync_identity(&mut self, identity: (u64, u64)) {
        if self.identity != identity {
            for slot in &mut self.entries[..usize::from(self.len)] { *slot = None; }
            self.len = 0;
            self.identity = identity;
        }
    }

    /// Like [`Self::get_or_insert`], borrowing the cached [`MatchedFace`] without cloning its
    /// `Arc<FontBlob>` on hits or cacheable inserts, returning `Cow::Owned` only when an entry
    /// bypasses the inline prefix cap or `collection` changed identity during lookup.
    #[inline]
    pub(in crate::engine) fn get_or_insert_ref(
        &mut self,
        collection: &FontCollection,
        families: &[FamilyId],
        attrs: Attributes,
    ) -> Option<Cow<'_, MatchedFace>> {
        if families.is_empty() { return None; }
        let identity = collection.cache_identity();
        self.sync_identity(identity);
        let attrs = matching::sanitize_attributes(attrs);
        let hit_idx = (0..usize::from(self.len)).find(|&i| {
            let Some(entry) = self.entries[i].as_ref() else { return false };
            if entry.attrs != attrs { return false; }
            let plen = usize::from(entry.prefix_len);
            if entry.matched.is_some() {
                families.len() >= plen && families[..plen] == entry.prefix[..plen]
            } else {
                families == &entry.prefix[..plen]
            }
        });
        if let Some(i) = hit_idx {
            if i > 0 { self.entries[..=i].rotate_right(1); }
            return self.entries[0].as_ref()?.matched.as_ref().map(Cow::Borrowed);
        }
        self.insert_slow_ref(collection, identity, families, attrs)
    }

    #[inline]
    pub(in crate::engine) fn get_or_insert(
        &mut self,
        collection: &FontCollection,
        families: &[FamilyId],
        attrs: Attributes,
    ) -> Option<MatchedFace> {
        self.get_or_insert_ref(collection, families, attrs).map(Cow::into_owned)
    }

    #[cold]
    fn insert_slow_ref(
        &mut self, collection: &FontCollection, identity: (u64, u64), families: &[FamilyId], attrs: Attributes,
    ) -> Option<Cow<'_, MatchedFace>> {
        #[cfg(test)]
        { self.misses = self.misses.saturating_add(1); }
        let matched = collection.first_matching_face(families, attrs);
        if collection.cache_identity() != identity { return matched.map(Cow::Owned); }
        let prefix_len = match &matched {
            Some(m) => {
                let Some(pos) = families.iter().position(|&id| id == m.family) else {
                    return matched.map(Cow::Owned);
                };
                if pos >= FIRST_FACE_MAX_PREFIX { return matched.map(Cow::Owned); }
                pos + 1
            }
            None => {
                if families.len() > FIRST_FACE_MAX_PREFIX { return None; }
                families.len()
            }
        };
        let mut prefix = [FamilyId::new(0); FIRST_FACE_MAX_PREFIX];
        prefix[..prefix_len].copy_from_slice(&families[..prefix_len]);
        let keep = usize::from(self.len).min(FIRST_FACE_CACHE_SLOTS - 1);
        self.entries[keep] = Some(FirstFaceEntry {
            attrs, prefix, prefix_len: prefix_len as u8, matched,
        });
        if keep > 0 { self.entries[..=keep].rotate_right(1); }
        self.len = (keep + 1) as u8;
        self.entries[0].as_ref()?.matched.as_ref().map(Cow::Borrowed)
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn misses(&self) -> usize { self.misses }

    #[cfg(test)]
    #[inline]
    pub(super) fn len(&self) -> usize { usize::from(self.len) }
}

pub(super) const ASCII_COV_CACHE_SLOTS: usize = 16;

#[derive(Clone, Copy, Default)]
struct AsciiCovEntry {
    mask: u128,
    blob_id: u64,
    face_index: u32,
    punct_mask: u16,
    has_charmap: bool,
}

/// Small inline per-[`Shaper`] LRU cache of printable-ASCII and admitted UI-punctuation `cmap`
/// coverage bitmasks keyed by `(blob_id, face_index)` and invalidated on `FontCollection` epoch
/// changes or [`Shaper::clear_caches`] (zero TLS, zero heap allocation).
#[derive(Default)]
struct AsciiCoverageCache {
    entries: [AsciiCovEntry; ASCII_COV_CACHE_SLOTS],
    len: u8,
    epoch: Option<u64>,
    #[cfg(test)]
    misses: usize,
}

impl AsciiCoverageCache {
    #[inline]
    fn clear(&mut self) {
        self.len = 0;
        self.epoch = None;
    }

    #[inline]
    fn sync_epoch(&mut self, epoch: u64) {
        if self.epoch != Some(epoch) {
            self.len = 0;
            self.epoch = Some(epoch);
        }
    }

    #[inline]
    fn get_or_insert(&mut self, face: &FaceInfo) -> Option<(u128, u16)> {
        let blob_id = face.blob().id();
        let face_index = face.index();
        let len = usize::from(self.len);
        for i in 0..len {
            let entry = self.entries[i];
            if entry.blob_id == blob_id && entry.face_index == face_index {
                if i > 0 {
                    self.entries.copy_within(0..i, 1);
                    self.entries[0] = entry;
                }
                return entry.has_charmap.then_some((entry.mask, entry.punct_mask));
            }
        }
        self.insert_slow(face, blob_id, face_index)
    }

    #[cold]
    fn insert_slow(
        &mut self,
        face: &FaceInfo,
        blob_id: u64,
        face_index: u32,
    ) -> Option<(u128, u16)> {
        #[cfg(test)]
        {
            self.misses = self.misses.saturating_add(1);
        }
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

/// Flat per-shape scratch cache of matched `(FamilyId, Attributes)` face slices, avoiding repeated
/// `FontCollection` read-lock acquisitions and `visit_matching_faces` scans across clusters.
/// Also holds the cross-shape inline [`AsciiCoverageCache`], invalidated only on collection epoch
/// changes or [`Self::clear_and_shrink`].
#[derive(Default)]
pub(super) struct FaceBucketCache {
    buckets: Vec<(FamilyId, Attributes, u32, u32)>,
    faces: Vec<FaceInfo>,
    last_query: Option<(u32, bool, bool, Script)>,
    collection_epoch: Option<u64>,
    ascii_cov: AsciiCoverageCache,
    first_face: FirstFaceCache,
    #[cfg(test)]
    cluster_select_calls: usize,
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
        self.ascii_cov.clear();
        self.first_face.clear();
    }

    #[inline]
    pub(in crate::engine) fn first_matching_face_cached(
        &mut self, collection: &FontCollection, families: &[FamilyId], attrs: Attributes,
    ) -> Option<MatchedFace> {
        self.first_face.get_or_insert(collection, families, attrs)
    }

    #[inline]
    pub(super) fn first_face_mut(&mut self) -> &mut FirstFaceCache {
        &mut self.first_face
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn first_face_misses(&self) -> usize { self.first_face.misses() }

    #[cfg(test)]
    #[inline]
    pub(super) fn first_face_len(&self) -> usize { self.first_face.len() }

    #[cfg(test)]
    #[inline]
    pub(super) fn cluster_select_calls(&self) -> usize { self.cluster_select_calls }

    #[inline]
    pub(super) fn retained_bytes(&self) -> usize {
        self.buckets.capacity() * std::mem::size_of::<(FamilyId, Attributes, u32, u32)>()
            + self.faces.capacity() * std::mem::size_of::<FaceInfo>()
    }

    #[cfg(test)]
    #[inline]
    fn get_faces(&self, fid: FamilyId, attrs: Attributes) -> Option<&[FaceInfo]> {
        get_faces_in(&self.buckets, &self.faces, fid, attrs)
    }

    /// Cached check for whether `face` covers every printable ASCII byte and admitted UI
    /// punctuation slot in `used_mask`, synced against `collection_epoch`.
    #[inline]
    pub(super) fn face_covers_ascii_or_punct(
        &mut self,
        collection_epoch: u64,
        face: &FaceInfo,
        used_mask: u128,
        ascii_covered: bool,
    ) -> bool {
        let punct_bits = scan_punct_bits(used_mask);
        if ascii_covered && punct_bits == 0 {
            return true;
        }
        self.ascii_cov.sync_epoch(collection_epoch);
        let Some((mask, punct_mask)) = self.ascii_cov.get_or_insert(face) else {
            return false;
        };
        let need_ascii = if ascii_covered { 0 } else { used_mask & PRINTABLE_MASK };
        (need_ascii & !mask) == 0 && (punct_bits & !punct_mask) == 0
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn ascii_cov_misses(&self) -> usize {
        self.ascii_cov.misses
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn ascii_cov_len(&self) -> usize {
        usize::from(self.ascii_cov.len)
    }
}

#[inline]
fn get_faces_in<'a>(
    buckets: &[(FamilyId, Attributes, u32, u32)],
    faces: &'a [FaceInfo],
    fid: FamilyId,
    attrs: Attributes,
) -> Option<&'a [FaceInfo]> {
    let attrs = matching::sanitize_attributes(attrs);
    let &(_, _, s, e) = buckets.iter().find(|&&(f, a, _, _)| f == fid && a == attrs)?;
    Some(&faces[s as usize..e as usize])
}

/// Evaluates `win_policy` for `(blob, idx)`, returning `None` to abort windowed shaping or
/// `Some(require_ascii_table)` when the face is permitted.
#[inline]
pub(super) fn face_allowed(
    win_policy: Option<window::WindowPolicy<'_>>,
    blob: &FontBlob,
    idx: u32,
) -> Option<bool> {
    let Some(pol) = win_policy else {
        return Some(false);
    };
    let window_safe = match pol.verified_faces {
        Some(vf) => vf.iter().find(|f| f.blob_id == blob.id() && f.face_index == idx)?.window_safe,
        None => super::super::incremental::face_is_window_safe(blob.data(), idx),
    };
    if !window_safe && !pol.require_ascii_table {
        return None;
    }
    Some(pol.require_ascii_table)
}

/// Evaluates `face` against `cluster` and updates `best`, returning `Break` on complete coverage.
#[inline]
fn probe_face_coverage(
    fid: FamilyId,
    face: &FaceInfo,
    attrs: Attributes,
    is_emoji: bool,
    cluster: &GraphemeCluster,
    ascii_cov: Option<&mut AsciiCoverageCache>,
    best: &mut Option<(SelectedFace, Coverage)>,
) -> ControlFlow<()> {
    let cov = if let Some(cov_cache) = ascii_cov
        && let &[(ch, false, true)] = cluster.chars.as_slice()
        && (ch as u32) >= u32::from(ASCII_START)
        && (ch as u32) <= u32::from(ASCII_END)
    {
        let Some((mask, _)) = cov_cache.get_or_insert(face) else {
            return ControlFlow::Continue(());
        };
        Coverage { covered: u8::from((mask & (1_u128 << (ch as u8))) != 0), total: 1, direct: true }
    } else {
        let Some(cm) = face.charmap_index().charmap(face.blob().data()) else {
            return ControlFlow::Continue(());
        };
        cluster.coverage(&cm)
    };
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
        |fid, face| probe_face_coverage(fid, face, attrs, is_emoji, cluster, None, *best_cell.borrow_mut()),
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
    #[cfg(test)]
    { cache.cluster_select_calls = cache.cluster_select_calls.saturating_add(1); }
    let epoch = collection.mutation_epoch();
    cache.ascii_cov.sync_epoch(epoch);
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
    let FaceBucketCache { buckets, faces: bucket_faces, ascii_cov, .. } = cache;
    for &fid in family_buf.iter() {
        let Some(faces) = get_faces_in(buckets, bucket_faces, fid, attrs) else { continue };
        for face in faces {
            if probe_face_coverage(fid, face, attrs, is_emoji, cluster, Some(&mut *ascii_cov), &mut best)
                .is_break()
            {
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
    let Some(cm) = face.charmap_index().charmap(face.blob().data()) else { return false };
    for b in ASCII_START..=ASCII_END {
        if (used_mask & (1_u128 << b)) != 0 && cm.map(u32::from(b)).is_none_or(|g| g == 0) {
            return false;
        }
    }
    true
}

const PRE_TRAK_SCRATCH_CAP_LIMIT: usize = 256;

impl Shaper {
    /// Shapes a plain-ASCII/punct LTR Latin segment with mixed font queries by grouping contiguous
    /// grapheme-aligned spans that share `same_font_query_as`, resolving each homogeneous sub-run
    /// once via [`Self::select_ascii_face`], and merging adjacent sub-runs that resolve to the
    /// same [`SelectedFace`] instance. Sub-runs whose primary matching face misses an ASCII glyph
    /// fall back to per-cluster selection while keeping the active run face live for merging.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn shape_ascii_font_runs(
        &mut self,
        text: &str,
        analysis: &Analysis,
        flattened: &FlattenedSpans<'_, '_>,
        byte_range: Range<usize>,
        char_range: Range<usize>,
        script: Script,
        bidi_level: BidiLevel,
        collection: &FontCollection,
        builder: &mut ShapedParagraphBuilder,
        grew: &mut bool,
        allow_segmented_ascii: bool,
        win_policy: Option<window::WindowPolicy<'_>>,
    ) -> bool {
        let infos = analysis.char_info();
        let seg_bytes = &text.as_bytes()[byte_range.clone()];
        let style_indices = &flattened.char_style_indices[char_range.clone()];
        #[inline(always)]
        fn step_scalar(seg_bytes: &[u8], bi: usize, is_ascii: bool) -> (u128, usize) {
            let byte = seg_bytes[bi];
            if is_ascii || byte < 0x80 {
                (1_u128 << byte, 1)
            } else {
                let (slot, nlen) = decode_punct_at(seg_bytes, bi).expect("verified ASCII/punct scalar");
                (1_u128 << punct_tok(slot), nlen)
            }
        }
        let len = style_indices.len();
        let is_ascii = seg_bytes.len() == len;
        let require_ascii = win_policy.is_some_and(|p| p.require_ascii_table);

        let (mut run_start_c, mut run_start_b) = (0_usize, 0_usize);
        let mut cur_face: Option<SelectedFace> = None;
        let mut cur_req_ascii = false;
        let mut cur_mask: Option<u128> = None;
        let (mut c, mut b) = (0_usize, 0_usize);

        while c < len {
            let sub_si = style_indices[c];
            let sub_style = &flattened.styles[sub_si as usize];
            let mut last_ok_si = sub_si;
            let (first_bit, first_len) = step_scalar(seg_bytes, b, is_ascii);
            let mut sub_mask = first_bit;
            let (mut sub_end_c, mut sub_end_b) = (c + 1, b + first_len);
            while sub_end_c < len {
                if infos[char_range.start + sub_end_c].is_grapheme_start() {
                    let si = style_indices[sub_end_c];
                    if si != sub_si && si != last_ok_si {
                        if !flattened.styles[si as usize].same_font_query_as(sub_style) {
                            break;
                        }
                        last_ok_si = si;
                    }
                }
                let (bit, step) = step_scalar(seg_bytes, sub_end_b, is_ascii);
                sub_mask |= bit;
                sub_end_c += 1;
                sub_end_b += step;
            }

            if let Some(next_face) = self.select_ascii_face(collection, sub_style, sub_mask) {
                let Some(next_req) =
                    face_allowed(win_policy, next_face.face.blob(), next_face.face.index())
                else {
                    return false;
                };
                if let Some(prev) = &cur_face
                    && prev.same_instance(&next_face)
                    && prev.is_emoji == next_face.is_emoji
                {
                    if let Some(m) = &mut cur_mask {
                        *m |= sub_mask;
                    }
                } else {
                    if let Some(face) = cur_face.take() {
                        let rb = (byte_range.start + run_start_b)..(byte_range.start + b);
                        let rc = (char_range.start + run_start_c)..(char_range.start + c);
                        let rs = style_indices[run_start_c];
                        if !self.shape_single_run(
                            text, analysis, flattened, &flattened.styles[rs as usize], rs, rb, rc,
                            script, bidi_level, face, cur_mask, builder, grew,
                            allow_segmented_ascii, cur_req_ascii,
                        ) {
                            return false;
                        }
                    }
                    run_start_c = c;
                    run_start_b = b;
                    cur_face = Some(next_face);
                    cur_req_ascii = next_req;
                    cur_mask = Some(sub_mask);
                }
                c = sub_end_c;
                b = sub_end_b;
                continue;
            }

            if require_ascii {
                return false;
            }
            let (mut gc, mut gb) = (c, b);
            while gc < sub_end_c {
                let (_, g_step) = step_scalar(seg_bytes, gb, is_ascii);
                let (mut g_end_c, mut g_end_b) = (gc + 1, gb + g_step);
                while g_end_c < sub_end_c && !infos[char_range.start + g_end_c].is_grapheme_start() {
                    let (_, step) = step_scalar(seg_bytes, g_end_b, is_ascii);
                    g_end_c += 1;
                    g_end_b += step;
                }
                let g_si = style_indices[gc];
                let g_style = &flattened.styles[g_si as usize];
                self.cluster_scratch.populate(
                    text,
                    infos,
                    (char_range.start + gc)..(char_range.start + g_end_c),
                    (byte_range.start + gb)..(byte_range.start + g_end_b),
                );
                let Some(next_face) = select_face_for_cluster_cached(
                    collection,
                    g_si,
                    &g_style.families,
                    g_style.families.explicit_len(),
                    g_style.attributes(),
                    script,
                    g_style.locale,
                    &self.cluster_scratch,
                    &mut self.family_scratch,
                    &mut self.face_buckets,
                ) else {
                    cur_mask = None;
                    gc = g_end_c;
                    gb = g_end_b;
                    continue;
                };
                let Some(next_req) =
                    face_allowed(win_policy, next_face.face.blob(), next_face.face.index())
                else {
                    return false;
                };
                if let Some(prev) = &cur_face
                    && prev.same_instance(&next_face)
                    && prev.is_emoji == next_face.is_emoji
                {
                    cur_mask = None;
                } else {
                    if let Some(face) = cur_face.take() {
                        let rb = (byte_range.start + run_start_b)..(byte_range.start + gb);
                        let rc = (char_range.start + run_start_c)..(char_range.start + gc);
                        let rs = style_indices[run_start_c];
                        if !self.shape_single_run(
                            text, analysis, flattened, &flattened.styles[rs as usize], rs, rb, rc,
                            script, bidi_level, face, cur_mask, builder, grew,
                            allow_segmented_ascii, cur_req_ascii,
                        ) {
                            return false;
                        }
                    }
                    run_start_c = gc;
                    run_start_b = gb;
                    cur_face = Some(next_face);
                    cur_req_ascii = next_req;
                    cur_mask = None;
                }
                gc = g_end_c;
                gb = g_end_b;
            }
            debug_assert_eq!(gb, sub_end_b);
            c = sub_end_c;
            b = sub_end_b;
        }
        debug_assert_eq!(b, seg_bytes.len());

        if let Some(face) = cur_face {
            let rb = (byte_range.start + run_start_b)..byte_range.end;
            let rc = (char_range.start + run_start_c)..char_range.end;
            let rs = style_indices[run_start_c];
            return self.shape_single_run(
                text, analysis, flattened, &flattened.styles[rs as usize], rs, rb, rc, script,
                bidi_level, face, cur_mask, builder, grew, allow_segmented_ascii, cur_req_ascii,
            );
        }
        true
    }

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
        self.sync_retained_bytes();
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
                let mut last_ok_si = seg.style_index;
                let uniform_font = !flattened.has_multiple_styles
                    || flattened.char_style_indices[char_range.clone()].iter().all(|&si| {
                        if si == last_ok_si || si == seg.style_index {
                            return true;
                        }
                        let ok = flattened.styles[si as usize].same_font_query_as(style);
                        if ok {
                            last_ok_si = si;
                        }
                        ok
                    });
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
        self.sync_retained_bytes();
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
