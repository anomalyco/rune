//! Which face of a system font family draws text of a given weight, as Chromium picks it on
//! Windows. Chromium finds a system family's face through Skia's DirectWrite font manager
//! (`IDWriteFontFamily::GetFirstMatchingFont`), and fallback text the same way
//! (`font_cache_skia_win.cc`): DirectWrite takes the face whose weight is nearest, and of two
//! as near, the one further from 400 on the side of the weight asked for. CSS's matching, which
//! Parley's font query runs, tries heavier faces first above 500, so Han text at 530 drew in
//! Microsoft YaHei Bold where Chromium draws Microsoft YaHei, and kana in Yu Gothic Bold where
//! Chromium draws Yu Gothic Medium. After shaping, [`corrections`] names the runs whose face
//! DirectWrite wouldn't pick, with the weight of the face it would, and the text shapes again
//! with those weights, which CSS then matches exactly.

use std::rc::Rc;

use parley::Layout;

use crate::Ink;
use super::blob::BlobBytes;
use super::collection::{FamilyId, FontCollection};
use super::locale::{FontStyle, FontWidth};
use super::system_fonts::LoadedFiles;
use rune_core::HashMap as FxHashMap;

/// A face of a system family.
#[derive(Clone, Copy)]
pub(super) struct Sibling {
    weight: f32,
    style: FontStyle,
    width: FontWidth,
}

type CachedSiblings = Option<(Rc<[Sibling]>, Sibling)>;

/// Each system face's family, by blob and face index, for the system families loaded so far.
#[derive(Default)]
pub(crate) struct Faces {
    /// The faces of each face's family, and the face itself among them; None for faces of no
    /// system family (the app's own fonts).
    map: FxHashMap<(u64, u32), CachedSiblings>,
    /// How many files `map` knew of; a file loaded since can add faces to a family.
    files: usize,
    /// Reusable spill table for `heap_bytes()` when more than 32 distinct system families are loaded.
    seen_scratch: std::cell::RefCell<rune_core::HashSet<usize>>,
}

impl Faces {
    /// Whether `(blob_id, index)` was recognized as a non-variable Windows system face during the
    /// preceding [`corrections`] pass (so its DirectWrite weight match has already been verified).
    #[inline]
    pub(crate) fn is_non_variable_system_face(&self, blob_id: u64, index: u32) -> bool {
        self.map.get(&(blob_id, index)).is_some_and(Option::is_some)
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        let table = self.map.capacity() * (std::mem::size_of::<((u64, u32), CachedSiblings)>() + 1);
        // Faces of one family share one `Rc` slice: count each once by address. Deduplicate on the
        // stack up to 32 distinct families to keep idle gauge reads allocation-free, spilling into
        // a reusable `RefCell<HashSet>` scratch table only when more than 32 distinct slices exist.
        let mut stack = [0usize; 32];
        let mut stack_len = 0usize;
        let mut spilled: Option<std::cell::RefMut<'_, rune_core::HashSet<usize>>> = None;
        let mut slices = 0usize;
        for (sibs, _) in self.map.values().filter_map(|v| v.as_ref()) {
            let addr = Rc::as_ptr(sibs).cast::<Sibling>().addr();
            let is_new = if let Some(set) = spilled.as_mut() {
                set.insert(addr)
            } else if stack[..stack_len].contains(&addr) {
                false
            } else if stack_len < stack.len() {
                stack[stack_len] = addr;
                stack_len += 1;
                true
            } else {
                let mut set = self.seen_scratch.borrow_mut();
                set.clear();
                set.reserve(stack_len + 1);
                for &prev in &stack[..stack_len] {
                    set.insert(prev);
                }
                let inserted = set.insert(addr);
                spilled = Some(set);
                inserted
            };
            if is_new {
                slices += std::mem::size_of_val(sibs.as_ref());
            }
        }
        let scratch = if let Some(mut set) = spilled {
            let keep = set.len();
            set.clear();
            if set.capacity() > crate::hash_usable_cap(keep) {
                set.shrink_to(keep);
            }
            set.capacity() * (std::mem::size_of::<usize>() + 1)
        } else {
            let mut set = self.seen_scratch.borrow_mut();
            if set.capacity() > 0 {
                *set = rune_core::HashSet::default();
            }
            0
        };
        table + slices + scratch
    }
}

/// The runs of `layout` in a system face DirectWrite wouldn't pick for the weight they ask for
/// (`wanted` at a byte), each with the weight of the face it would.
pub(crate) fn corrections(
    faces: &mut Faces,
    fonts: &FontCollection,
    files: &LoadedFiles,
    layout: &Layout<Ink>,
    wanted: impl Fn(usize) -> f32,
) -> Vec<(std::ops::Range<usize>, f32)> {
    if faces.files != files.len() {
        faces.map.clear();
        if faces.seen_scratch.get_mut().capacity() > 0 {
            *faces.seen_scratch.get_mut() = rune_core::HashSet::default();
        }
        faces.files = files.len();
    }
    let mut out: Vec<(std::ops::Range<usize>, f32)> = Vec::new();
    for line in layout.lines() {
        for run in line.runs() {
            let range = run.text_range();
            if range.is_empty() {
                continue;
            }
            let font = run.font();
            let Some((siblings, face)) = family_of(faces, fonts, files, &font.data, font.index) else { continue };
            let wanted = wanted(range.start);
            let near = nearest(wanted, siblings.iter().filter(|s| s.style == face.style && s.width == face.width).map(|s| s.weight));
            let Some(weight) = near.filter(|&w| w != face.weight) else { continue };
            match out.last_mut() {
                Some((last, w)) if last.end == range.start && *w == weight => last.end = range.end,
                _ => out.push((range, weight)),
            }
        }
    }
    out
}

/// The runs of `layout` Chromium draws in synthetic bold on Windows: text asking for 600 or
/// more in a system face under 600, which its family has no bolder face to replace
/// (`font_cache_skia_win.cc`: `Weight() >= BoldThreshold() && !typeface->isBold()`). A family
/// with a `wght` axis draws the weight itself.
pub(crate) fn synthetic_bold(
    faces: &mut Faces,
    fonts: &FontCollection,
    files: &LoadedFiles,
    layout: &Layout<Ink>,
    wanted: impl Fn(usize) -> f32,
) -> Vec<std::ops::Range<usize>> {
    const BOLD: f32 = 600.0;
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    for line in layout.lines() {
        for run in line.runs() {
            let range = run.text_range();
            if range.is_empty() || wanted(range.start) < BOLD {
                continue;
            }
            let font = run.font();
            let Some((_, face)) = family_of(faces, fonts, files, &font.data, font.index) else { continue };
            if face.weight >= BOLD {
                continue;
            }
            match out.last_mut() {
                Some(last) if last.end == range.start => last.end = range.end,
                _ => out.push(range),
            }
        }
    }
    out
}

/// DirectWrite's pick among `weights` for `wanted`: the nearest, and of two as near, the one
/// whose distance from 400 points the same way as `wanted`'s (`GetFirstMatchingFont`).
fn nearest(wanted: f32, weights: impl Iterator<Item = f32>) -> Option<f32> {
    let lean = |w: f32| (w - 400.0) * (wanted - 400.0);
    weights.min_by(|a, b| (a - wanted).abs().total_cmp(&(b - wanted).abs()).then_with(|| lean(*b).total_cmp(&lean(*a))))
}

/// The family of the face `index` of `data` among the loaded system families, with that face.
/// Families with a `wght` axis are left out: the weight asked for sets the axis.
fn family_of(faces: &mut Faces, fonts: &FontCollection, files: &LoadedFiles, data: &(impl BlobBytes + ?Sized), index: u32) -> Option<(Rc<[Sibling]>, Sibling)> {
    let key = (data.blob_id(), index);
    if let Some(found) = faces.map.get(&key) {
        return found.clone();
    }
    let ids: Vec<FamilyId> = files.family_ids();
    for id in ids {
        let Some(family) = fonts.family(id) else { continue };
        if family.fonts().iter().any(|f| f.has_weight_axis()) {
            continue;
        }
        let siblings: Rc<[Sibling]> = family.fonts().iter().map(|f| Sibling { weight: f.weight().value(), style: f.style(), width: f.width() }).collect();
        let keys: Vec<(u64, u32)> = family.fonts().iter().map(|f| (f.blob().id(), f.index())).collect();
        if !keys.contains(&key) {
            continue;
        }
        for (k, s) in keys.into_iter().zip(siblings.iter()) {
            faces.map.insert(k, Some((siblings.clone(), *s)));
        }
        return faces.map.get(&key).cloned().flatten();
    }
    faces.map.insert(key, None);
    None
}
