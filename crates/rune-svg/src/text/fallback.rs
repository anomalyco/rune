//! Per-character glyph fallback and lazy external font resolution for SVG `<text>`.
//!
//! Runs only when a run's primary face lacks at least one non-ignorable character. Resolved
//! fallback faces live in [`FallbackScratch`] for a single SVG compile pass and are dropped as
//! soon as compilation finishes, so callers retain zero extra font memory afterward.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use rune_font::{Cmap, FontRef, is_default_ignorable};

use crate::path_stroke::{PathBuf, PathBuilder};

use super::{
    FontSet, LoadedFace, MAX_SVG_TTC_FACES, NEXT_FONT_BLOB_ID, SvgFontData, TextCompileScratch,
    is_generic_family, load_face, read_be_u32, shape_run_into, shape_run_to_path,
    validate_sfnt_face_at,
};

/// Shared, immutable font byte backing (for example an `Arc<[u8]>` or read-only OS memory map).
pub type SharedFontBytes = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// Lazy fallback font resolver invoked with `(missing_chars, css_family_list)` only when a run
/// contains characters missing from every face already loaded in the [`FontSet`] and the current
/// compile's fallback cache.
pub type FontFallbackFn = Arc<dyn Fn(&[char], &str) -> Vec<SharedFontBytes> + Send + Sync>;

/// Maximum fallback font blobs loaded during a single SVG compile pass.
const MAX_FALLBACK_BLOBS: usize = 16;
/// Maximum byte length of a single fallback font blob (256 MiB, covering large OS-mapped CJK
/// `.ttc` collections).
const MAX_FALLBACK_BLOB_BYTES: usize = 256 << 20;
/// Maximum combined byte length of fallback font blobs held during one SVG compile pass.
const MAX_FALLBACK_TOTAL_BYTES: usize = 512 << 20;
/// Maximum fallback resolver invocations during a single SVG compile pass.
const MAX_FALLBACK_QUERIES: usize = 32;
/// Maximum distinct missing characters forwarded in a single fallback resolver call.
const MAX_MISSING_CHARS_PER_QUERY: usize = 64;
/// Maximum unmapped characters remembered in the per-compile negative cache.
const MAX_MISSED_CHARS: usize = 512;

/// Per-compile cache of lazily resolved fallback faces and unmapped characters.
#[derive(Default)]
pub(crate) struct FallbackScratch {
    faces: Vec<LoadedFace>,
    seen_blobs: Vec<(usize, usize)>,
    blob_count: usize,
    total_bytes: usize,
    queries: usize,
    missed: Vec<char>,
}

impl std::fmt::Debug for FallbackScratch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FallbackScratch")
            .field("faces", &self.faces.len())
            .field("blob_count", &self.blob_count)
            .field("queries", &self.queries)
            .field("missed", &self.missed.len())
            .finish()
    }
}

impl FallbackScratch {
    /// Creates an empty fallback cache with zero heap allocations.
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            faces: Vec::new(),
            seen_blobs: Vec::new(),
            blob_count: 0,
            total_bytes: 0,
            queries: 0,
            missed: Vec::new(),
        }
    }

    #[inline]
    fn is_missed(&self, ch: char) -> bool {
        self.missed.binary_search(&ch).is_ok()
    }

    fn record_missed(&mut self, ch: char) {
        if self.missed.len() >= MAX_MISSED_CHARS {
            return;
        }
        if let Err(pos) = self.missed.binary_search(&ch) {
            self.missed.insert(pos, ch);
        }
    }

    fn add_blob(&mut self, bytes: SharedFontBytes) -> bool {
        if self.blob_count >= MAX_FALLBACK_BLOBS {
            return false;
        }
        let raw = bytes.as_ref().as_ref();
        if raw.is_empty() || raw.len() > MAX_FALLBACK_BLOB_BYTES {
            return false;
        }
        let key = (raw.as_ptr().addr(), raw.len());
        if self.seen_blobs.contains(&key) {
            return false;
        }
        let Some(next_total) = self
            .total_bytes
            .checked_add(raw.len())
            .filter(|&n| n <= MAX_FALLBACK_TOTAL_BYTES)
        else {
            return false;
        };

        let data = SvgFontData::Erased(bytes);
        let raw = data.as_slice();
        let blob_id = NEXT_FONT_BLOB_ID.fetch_add(1, Ordering::Relaxed);
        let before = self.faces.len();

        if raw.get(0..4) == Some(b"ttcf") {
            let Some(version) = read_be_u32(raw, 4) else {
                return false;
            };
            if version != 0x0001_0000 && version != 0x0002_0000 {
                return false;
            }
            let Some(num_fonts) = read_be_u32(raw, 8) else {
                return false;
            };
            if num_fonts == 0 || num_fonts > MAX_SVG_TTC_FACES {
                return false;
            }
            let Some(table_end) = (num_fonts as usize)
                .checked_mul(4)
                .and_then(|n| 12usize.checked_add(n))
            else {
                return false;
            };
            if table_end > raw.len() {
                return false;
            }
            for idx in 0..num_fonts {
                let Some(off) = read_be_u32(raw, 12 + idx as usize * 4) else {
                    continue;
                };
                if validate_sfnt_face_at(raw, off as usize)
                    && let Some(face) = load_face(blob_id, &data, idx)
                {
                    self.faces.push(face);
                }
            }
        } else if validate_sfnt_face_at(raw, 0)
            && let Some(face) = load_face(blob_id, &data, 0)
        {
            self.faces.push(face);
        }

        if self.faces.len() == before {
            return false;
        }
        self.seen_blobs.push(key);
        self.blob_count += 1;
        self.total_bytes = next_total;
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FacePick {
    Primary,
    Set(usize),
    Fallback(usize),
}

#[inline]
fn cmap_covers(cmap: &Cmap<'_>, ch: char) -> bool {
    cmap.map(ch).is_some_and(|gid| gid.0 != 0)
}

#[inline]
fn face_cmap(face: &LoadedFace) -> Option<Cmap<'_>> {
    FontRef::from_index(face.data.as_slice(), face.index)
        .ok()
        .and_then(|f| f.cmap().ok())
}

fn face_covers_all(face: &LoadedFace, text: &str) -> bool {
    let Some(cmap) = face_cmap(face) else {
        return true;
    };
    text.chars()
        .all(|ch| is_default_ignorable(ch) || cmap_covers(&cmap, ch))
}

fn any_face_covers(faces: &[LoadedFace], ch: char) -> bool {
    faces
        .iter()
        .any(|face| face_cmap(face).is_some_and(|c| cmap_covers(&c, ch)))
}

fn best_covering_index(
    faces: &[LoadedFace],
    cmaps: &[Option<Cmap<'_>>],
    ch: char,
    weight: u16,
    italic: bool,
    family: Option<&str>,
) -> Option<usize> {
    let mut best: Option<(usize, (u8, u16))> = None;
    for (idx, (face, cmap)) in faces.iter().zip(cmaps.iter()).enumerate() {
        if let Some(fam) = family
            && !face.families.iter().any(|f| f.eq_ignore_ascii_case(fam))
        {
            continue;
        }
        let Some(cmap) = cmap.as_ref() else {
            continue;
        };
        if !cmap_covers(cmap, ch) {
            continue;
        }
        let score = (u8::from(face.italic != italic), face.weight.abs_diff(weight));
        if best.is_none_or(|(_, b_score)| score < b_score) {
            best = Some((idx, score));
        }
    }
    best.map(|(idx, _)| idx)
}

#[allow(clippy::too_many_arguments)]
fn pick_face_for_char(
    ch: char,
    family_list: &str,
    weight: u16,
    italic: bool,
    primary_cmap: Option<&Cmap<'_>>,
    set_faces: &[LoadedFace],
    set_cmaps: &[Option<Cmap<'_>>],
    fb_faces: &[LoadedFace],
    fb_cmaps: &[Option<Cmap<'_>>],
) -> FacePick {
    if primary_cmap.is_some_and(|c| cmap_covers(c, ch)) {
        return FacePick::Primary;
    }
    for raw in family_list.split(',') {
        let name = raw.trim().trim_matches('"').trim_matches('\'').trim();
        if name.is_empty() || is_generic_family(name) {
            continue;
        }
        if let Some(idx) =
            best_covering_index(set_faces, set_cmaps, ch, weight, italic, Some(name))
        {
            return FacePick::Set(idx);
        }
        if let Some(idx) = best_covering_index(fb_faces, fb_cmaps, ch, weight, italic, Some(name)) {
            return FacePick::Fallback(idx);
        }
    }
    if let Some(idx) = best_covering_index(set_faces, set_cmaps, ch, weight, italic, None) {
        return FacePick::Set(idx);
    }
    if let Some(idx) = best_covering_index(fb_faces, fb_cmaps, ch, weight, italic, None) {
        return FacePick::Fallback(idx);
    }
    FacePick::Primary
}

/// Shapes `text` with `primary`, falling back per character to other faces in `fonts` and, when
/// configured, to `fonts`'s lazy fallback resolver. Keeps the single-face fast path untouched when
/// `primary` already covers every character in `text`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn shape_run_with_fallback(
    fonts: &FontSet,
    primary: &LoadedFace,
    family_list: &str,
    text: &str,
    font_size: f32,
    font_weight: u16,
    font_italic: bool,
    letter_spacing: f32,
    origin_x: f32,
    baseline_y: f32,
    scratch: &mut TextCompileScratch,
) -> Option<(Option<PathBuf>, f32, f32, f32)> {
    if text.is_empty()
        || (fonts.faces.len() <= 1 && fonts.fallback.is_none())
        || face_covers_all(primary, text)
    {
        return shape_run_to_path(
            primary,
            text,
            font_size,
            font_weight,
            letter_spacing,
            origin_x,
            baseline_y,
            scratch,
        );
    }
    shape_run_segmented(
        fonts,
        primary,
        family_list,
        text,
        font_size,
        font_weight,
        font_italic,
        letter_spacing,
        origin_x,
        baseline_y,
        scratch,
    )
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn shape_run_segmented(
    fonts: &FontSet,
    primary: &LoadedFace,
    family_list: &str,
    text: &str,
    font_size: f32,
    font_weight: u16,
    font_italic: bool,
    letter_spacing: f32,
    origin_x: f32,
    baseline_y: f32,
    scratch: &mut TextCompileScratch,
) -> Option<(Option<PathBuf>, f32, f32, f32)> {
    let primary_metrics = primary.metrics?;
    let primary_scale = font_size / f32::from(primary_metrics.units_per_em).max(1.0);
    let primary_ascent = primary_metrics.ascender * primary_scale;
    let primary_descent = primary_metrics.descender * primary_scale;

    let primary_cmap = face_cmap(primary);
    let set_cmaps: Vec<Option<Cmap<'_>>> = fonts.faces.iter().map(face_cmap).collect();

    // Detach per-compile fallback storage so loaded fallback faces can be borrowed while
    // `shape_run_into` mutably borrows `scratch`'s shaping and outline buffers.
    let mut fallback = std::mem::take(&mut scratch.fallback);

    if let Some(resolver) = fonts.fallback.as_ref() {
        resolve_missing_chars(
            resolver,
            family_list,
            text,
            primary_cmap.as_ref(),
            &set_cmaps,
            &mut fallback,
        );
    }

    let fb_cmaps: Vec<Option<Cmap<'_>>> = fallback.faces.iter().map(face_cmap).collect();

    let mut pb = PathBuilder::new();
    let mut pen_x = origin_x;
    let mut emitted_any_glyph = false;
    let mut seg_start = 0usize;
    let mut seg_pick: Option<FacePick> = None;

    let resolve_face = |pick: FacePick| -> &LoadedFace {
        match pick {
            FacePick::Primary => primary,
            FacePick::Set(idx) => &fonts.faces[idx],
            FacePick::Fallback(idx) => &fallback.faces[idx],
        }
    };

    for (byte_idx, ch) in text.char_indices() {
        let pick = if is_default_ignorable(ch) {
            seg_pick.unwrap_or(FacePick::Primary)
        } else {
            pick_face_for_char(
                ch,
                family_list,
                font_weight,
                font_italic,
                primary_cmap.as_ref(),
                &fonts.faces,
                &set_cmaps,
                &fallback.faces,
                &fb_cmaps,
            )
        };
        match seg_pick {
            None => {
                seg_start = byte_idx;
                seg_pick = Some(pick);
            }
            Some(cur) if cur != pick => {
                let start_x = if emitted_any_glyph {
                    pen_x + letter_spacing
                } else {
                    pen_x
                };
                if let Some((adv, _, _, had_glyphs)) = shape_run_into(
                    resolve_face(cur),
                    &text[seg_start..byte_idx],
                    font_size,
                    font_weight,
                    letter_spacing,
                    start_x,
                    baseline_y,
                    &mut pb,
                    scratch,
                ) && had_glyphs
                {
                    pen_x = start_x + adv;
                    emitted_any_glyph = true;
                }
                seg_start = byte_idx;
                seg_pick = Some(pick);
            }
            Some(_) => {}
        }
    }

    if let Some(cur) = seg_pick {
        let start_x = if emitted_any_glyph {
            pen_x + letter_spacing
        } else {
            pen_x
        };
        if let Some((adv, _, _, had_glyphs)) = shape_run_into(
            resolve_face(cur),
            &text[seg_start..],
            font_size,
            font_weight,
            letter_spacing,
            start_x,
            baseline_y,
            &mut pb,
            scratch,
        ) && had_glyphs
        {
            pen_x = start_x + adv;
        }
    }

    drop(fb_cmaps);
    scratch.fallback = fallback;
    Some((pb.finish(), pen_x - origin_x, primary_ascent, primary_descent))
}

fn resolve_missing_chars(
    resolver: &FontFallbackFn,
    family_list: &str,
    text: &str,
    primary_cmap: Option<&Cmap<'_>>,
    set_cmaps: &[Option<Cmap<'_>>],
    fallback: &mut FallbackScratch,
) {
    let mut missing: Vec<char> = Vec::new();
    while fallback.queries < MAX_FALLBACK_QUERIES && fallback.blob_count < MAX_FALLBACK_BLOBS {
        missing.clear();
        for ch in text.chars() {
            if is_default_ignorable(ch) || fallback.is_missed(ch) || missing.contains(&ch) {
                continue;
            }
            if primary_cmap.is_some_and(|c| cmap_covers(c, ch)) {
                continue;
            }
            if set_cmaps
                .iter()
                .any(|c| c.as_ref().is_some_and(|cm| cmap_covers(cm, ch)))
            {
                continue;
            }
            if any_face_covers(&fallback.faces, ch) {
                continue;
            }
            missing.push(ch);
            if missing.len() >= MAX_MISSING_CHARS_PER_QUERY {
                break;
            }
        }
        if missing.is_empty() {
            break;
        }
        fallback.queries += 1;
        let blobs = resolver(&missing, family_list);
        let mut added = false;
        for blob in blobs {
            added |= fallback.add_blob(blob);
        }
        for &ch in &missing {
            if !any_face_covers(&fallback.faces, ch) {
                fallback.record_missed(ch);
            }
        }
        if !added {
            break;
        }
    }
}
