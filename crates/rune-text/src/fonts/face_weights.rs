//! The weights each of an app's own faces answers, as a stylesheet's `@font-face` declares them
//! with a `font-weight` range. Without a declaration a face answers its own weight, and CSS's
//! matching then sends a weight above 500 to the next heavier face: with IBM Plex Mono's Text
//! (450) and Bold (700) cuts, inline code at 530 drew in Bold, where OpenCode's Desktop, which
//! declares Text for 100-599 and Bold for 600-900, draws it in Text.

use std::sync::{Arc, Mutex};

use parley::fontique::{
    Blob, Collection, FamilyId, FontInfo, FontInfoOverride, FontStyle, FontWeight, FontWidth,
};
use skrifa::raw::{
    FileRef, FontRef, TableProvider as _, TopLevelTable as _,
    tables::{
        cmap::Cmap,
        head::{Head, MacStyle},
        name::{Name, NameString},
        os2::{Os2, SelectionFlags},
    },
    types::{NameId, Tag},
};

/// One face's declared weights: the face of `family` whose own weight (its `OS/2` weight class)
/// is `weight` answers every weight in `range`, of either style.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FaceWeights {
    pub family: &'static str,
    pub weight: f32,
    pub range: (f32, f32),
}

static DECLARED: Mutex<&'static [FaceWeights]> = Mutex::new(&[]);

/// Declares the weights the app's faces answer, as its `@font-face` rules would. Call it before
/// the first [`crate::TextSystem`] is made: faces are registered then.
pub fn set_face_weights(faces: &'static [FaceWeights]) {
    let Ok(mut d) = DECLARED.lock() else { return };
    *d = faces;
}

/// The range declared for the face of `family` with its own `weight` (a browser's page fonts
/// declare it too).
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[doc(hidden)]
pub fn declared(family: &str, weight: f32) -> Option<(f32, f32)> {
    let faces = *DECLARED.lock().ok()?;
    range_in(faces, family, weight)
}

fn range_in(faces: &[FaceWeights], family: &str, weight: f32) -> Option<(f32, f32)> {
    faces.iter().find(|f| f.family.eq_ignore_ascii_case(family) && f.weight == weight).map(|f| f.range)
}

/// Returns the process-wide declared face-weight overrides set via [`set_face_weights`].
pub(crate) fn declared_snapshot() -> &'static [FaceWeights] {
    DECLARED.lock().map_or(&[][..], |d| *d)
}

/// Value equality for [`FaceWeights`] slices with an O(1) pointer+length fast path.
/// Compares `f32::to_bits()` so cache keys stay deterministic across `-0.0` / `NaN` edge cases.
pub(crate) fn same_declared(a: &[FaceWeights], b: &[FaceWeights]) -> bool {
    if std::ptr::eq(a.as_ptr(), b.as_ptr()) && a.len() == b.len() {
        return true;
    }
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.family == y.family
                && x.weight.to_bits() == y.weight.to_bits()
                && x.range.0.to_bits() == y.range.0.to_bits()
                && x.range.1.to_bits() == y.range.1.to_bits()
        })
}

type ProbedTarget = (String, FontWidth, FontStyle, FontWeight);

/// Mirrors `fontique::scan::english_or_first` so probed family names match
/// `Collection::register_fonts` identically.
fn english_or_first<'a>(names: &Name<'a>, id: NameId) -> Option<NameString<'a>> {
    let mut best_rank = -1i8;
    let mut best_record = None;
    for (i, record) in names.name_record().iter().enumerate().filter(|x| x.1.name_id() == id) {
        let rank = match (i, record.language_id()) {
            (_, 0x0409) => {
                best_record = Some(record);
                break;
            }
            (_, 0) => 2,
            (0, _) => 1,
            _ => continue,
        };
        if rank > best_rank {
            best_rank = rank;
            best_record = Some(record);
        }
    }
    best_record.and_then(|record| record.string(names.string_data()).ok())
}

/// Mirrors `fontique::CharmapIndex::new` without constructing a throwaway `Collection`.
fn has_usable_cmap(font: &FontRef<'_>) -> bool {
    let Ok(cmap) = font.cmap() else { return false };
    let Some(cmap_offset) = font
        .table_directory()
        .table_records()
        .iter()
        .find(|rec| rec.tag() == Cmap::TAG)
        .map(|rec| rec.offset())
    else {
        return false;
    };
    let Some((_, rec, _)) = cmap.best_subtable() else {
        return false;
    };
    cmap_offset.checked_add(rec.subtable_offset().to_u32()).is_some()
}

fn width_from_width_class(width_class: u16) -> FontWidth {
    FontWidth::from_ratio(match width_class {
        0..=1 => 0.5,
        2 => 0.625,
        3 => 0.75,
        4 => 0.875,
        5 => 1.0,
        6 => 1.125,
        7 => 1.25,
        8 => 1.5,
        _ => 2.0,
    })
}

fn from_os2(font: &FontRef<'_>, os2: &Os2<'_>) -> (FontWidth, FontStyle, FontWeight) {
    let width = width_from_width_class(os2.us_width_class());
    let fs_selection = os2.fs_selection();
    let style = if fs_selection.contains(SelectionFlags::ITALIC) {
        FontStyle::Italic
    } else if fs_selection.contains(SelectionFlags::OBLIQUE) {
        let angle = font.post().ok().map(|p| p.italic_angle().to_f64() as f32);
        FontStyle::Oblique(angle)
    } else {
        FontStyle::Normal
    };
    let weight = FontWeight::new(f32::from(os2.us_weight_class()));
    (width, style, weight)
}

fn from_head(head: &Head<'_>) -> (FontWidth, FontStyle, FontWeight) {
    let mac_style = head.mac_style();
    let style = if mac_style.contains(MacStyle::ITALIC) {
        FontStyle::Italic
    } else {
        FontStyle::default()
    };
    let weight = if mac_style.contains(MacStyle::BOLD) {
        FontWeight::BOLD
    } else {
        FontWeight::default()
    };
    (FontWidth::default(), style, weight)
}

/// Mirrors `fontique::font::read_attributes` (`OS/2` + `post`, falling back to `head`).
fn read_face_attributes(font: &FontRef<'_>) -> (FontWidth, FontStyle, FontWeight) {
    if let Ok(os2) = font.os2() {
        from_os2(font, &os2)
    } else if let Ok(head) = font.head() {
        from_head(&head)
    } else {
        (FontWidth::default(), FontStyle::Normal, FontWeight::default())
    }
}

/// Extracts `(family_name, width, style, native_weight)` from one SFNT face using `skrifa`,
/// skipping faces that `fontique::Collection::register_fonts` itself rejects (`hvgl`, missing or
/// empty `name`, or unusable `cmap`).
fn probe_face(font: &FontRef<'_>) -> Option<ProbedTarget> {
    if font.table_data(Tag::new(b"hvgl")).is_some() {
        return None;
    }
    let name_table = font.name().ok()?;
    let name_str = english_or_first(&name_table, NameId::TYPOGRAPHIC_FAMILY_NAME)
        .or_else(|| english_or_first(&name_table, NameId::FAMILY_NAME))?;
    let family: String = name_str.chars().collect();
    if family.is_empty() || !has_usable_cmap(font) {
        return None;
    }
    let (width, style, weight) = read_face_attributes(font);
    Some((family, width, style, weight))
}

/// Inspects `blob` directly via `skrifa::raw::FileRef` without allocating a throwaway
/// `fontique::Collection`, returning each registerable face's effective
/// `(family_name, width, style, weight)` and any single-face weight override.
fn probe_faces(
    blob: &Blob<u8>,
    faces: &[FaceWeights],
) -> Option<(Vec<ProbedTarget>, Option<FontWeight>)> {
    let file = FileRef::new(blob.as_ref()).ok()?;
    let mut targets = Vec::new();
    for face in file.fonts().flatten() {
        if let Some(target) = probe_face(&face) {
            targets.push(target);
        }
    }
    if targets.is_empty() {
        return None;
    }
    // An override applies to every face of the file, so a collection file stays as it is.
    let override_weight = if targets.len() == 1 {
        range_in(faces, &targets[0].0, targets[0].3.value())
            .map(|range| FontWeight::new(range.1))
    } else {
        None
    };
    if let Some(weight) = override_weight {
        targets[0].3 = weight;
    }
    Some((targets, override_weight))
}

/// Lightweight probe for additive registration (`register_blob_with`): returns `None` when `blob`
/// contains zero registerable faces, `Some(Some(weight))` for a single registerable face matching
/// `faces`, or `Some(None)` for unmatched single faces and multi-face collections (stopping at
/// the second valid face without scanning the rest of a TTC).
fn probe_single_face_override(
    blob: &Blob<u8>,
    faces: &[FaceWeights],
) -> Option<Option<FontWeight>> {
    let file = FileRef::new(blob.as_ref()).ok()?;
    let mut first: Option<(String, FontWeight)> = None;
    for face in file.fonts().flatten() {
        let Some((family, _, _, weight)) = probe_face(&face) else {
            continue;
        };
        if first.is_some() {
            return Some(None);
        }
        first = Some((family, weight));
    }
    let (family, weight) = first?;
    Some(range_in(faces, &family, weight.value()).map(|range| FontWeight::new(range.1)))
}

fn unique_family_ids(added: Vec<(FamilyId, Vec<FontInfo>)>) -> Vec<FamilyId> {
    let mut ids = Vec::with_capacity(added.len());
    for (id, _) in added {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// Registers the font file `data`, a declared face at the top of its range. Parley's matching
/// knows a face by one weight; at the tops of their ranges, CSS's rules pick each face for every
/// weight its range holds when the ranges meet end to end and each ends above 500, as Desktop's
/// Plex Mono's (599, 900) do: above 500 they take the lightest face at or above the weight asked
/// for, and at or below 500, with no face there, the lightest. Synthetic bold follows the range
/// too: it's added only for a weight more than 200 above the face's top.
pub(crate) fn register(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    data: &'static [u8],
) -> Vec<FamilyId> {
    register_with(collection, aliases, data, declared_snapshot())
}

/// Registers the static font file `data` using an explicit [`FaceWeights`] snapshot so a whole
/// font set is registered consistently even if [`set_face_weights`] runs concurrently.
pub(crate) fn register_with(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    data: &'static [u8],
    faces: &[FaceWeights],
) -> Vec<FamilyId> {
    let Some(blob) = super::woff2::normalize_static_font(data) else {
        return Vec::new();
    };
    register_blob_with(collection, aliases, blob, faces)
}

pub(crate) fn register_blob(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    blob: Blob<u8>,
    data: &[u8],
) -> Vec<FamilyId> {
    let blob = if super::woff2::is_woff2(data) {
        let Some(decoded) = super::woff2::decode_woff2_for_registration(
            data,
            super::woff2::MAX_WOFF2_DECOMPRESSED_BYTES,
        ) else {
            return Vec::new();
        };
        Blob::new(Arc::new(Arc::<[u8]>::from(decoded)))
    } else {
        blob
    };
    register_blob_with(collection, aliases, blob, declared_snapshot())
}

/// Registers an already-normalized SFNT `blob` (never WOFF2) additively, applying
/// [`set_face_weights`].
pub(crate) fn register_blob_normalized(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    blob: Blob<u8>,
) -> Vec<FamilyId> {
    register_blob_with(collection, aliases, blob, declared_snapshot())
}

/// Replaces any existing faces matching the incoming `blob`'s family, width, style, and effective
/// (overridden or native) weight, applying `faces` overrides and recording localized aliases
/// identically to boot-time [`register`]. Expects `blob` to already be normalized SFNT (never
/// WOFF2). Probing runs in a temporary collection so unrelated faces at an un-overridden native
/// weight are never removed.
pub(crate) fn replace_blob_with(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    blob: Blob<u8>,
    faces: &[FaceWeights],
) -> Vec<FamilyId> {
    let Some((targets, override_weight)) = probe_faces(&blob, faces) else {
        return Vec::new();
    };
    for (family_name, width, style, effective_weight) in targets {
        if let Some(id) = collection.family_id(&family_name) {
            collection.unregister_font(id, width, style, effective_weight);
        }
    }
    let info = override_weight.map(|weight| FontInfoOverride {
        weight: Some(weight),
        ..Default::default()
    });
    let added = collection.register_fonts(blob.clone(), info);
    aliases.record_faces(collection, blob.as_ref(), &added);
    unique_family_ids(added)
}

/// Registers an already-normalized SFNT `blob` additively (preserving any earlier faces sharing
/// the same family, width, style, and weight — such as multi-subset icon fonts), applying `faces`
/// overrides and recording localized aliases.
pub(crate) fn register_blob_with(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    blob: Blob<u8>,
    faces: &[FaceWeights],
) -> Vec<FamilyId> {
    let override_weight = if faces.is_empty() {
        None
    } else {
        let Some(weight) = probe_single_face_override(&blob, faces) else {
            return Vec::new();
        };
        weight
    };
    let info = override_weight.map(|weight| FontInfoOverride {
        weight: Some(weight),
        ..Default::default()
    });
    let added = collection.register_fonts(blob.clone(), info);
    aliases.record_faces(collection, blob.as_ref(), &added);
    unique_family_ids(added)
}

/// Registers a bundled canonical SFNT face whose family name (`canonical_family`), native weight
/// (`native_weight`), and absence of localized `name`-table aliases are known at compile time,
/// using an explicit [`FaceWeights`] declaration snapshot `faces`. Resolves any declared override
/// in O(1) without constructing a probe `Collection` and skips scanning OpenType `name` records on
/// startup.
#[cfg(any(test, feature = "embedded-fonts"))]
pub(crate) fn register_canonical_blob_with(
    collection: &mut Collection,
    blob: Blob<u8>,
    canonical_family: &str,
    native_weight: f32,
    faces: &[FaceWeights],
) -> Vec<FamilyId> {
    let info = range_in(faces, canonical_family, native_weight).map(|range| FontInfoOverride {
        weight: Some(FontWeight::new(range.1)),
        ..Default::default()
    });
    let added = collection.register_fonts(blob, info);
    unique_family_ids(added)
}

/// Initializes the process-wide shared default font collection (`SharedDefaultFonts::global()`)
/// on the calling thread, publishing `Regular400` first so `TextSystem::for_window` unblocks
/// immediately and then inflating `Medium500` / `SemiBold600` off-thread into the shared store.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[doc(hidden)]
pub fn warm_default_fonts() {
    let shared = crate::system::shared_fonts::SharedDefaultFonts::global();
    #[cfg(any(test, feature = "embedded-fonts"))]
    shared.warm_remaining_bundled_inter();
    #[cfg(not(any(test, feature = "embedded-fonts")))]
    let _ = shared;
}

/// Initializes the process-wide shared font collection for `fonts` (`SharedDefaultFonts::global()`
/// when `fonts` is empty, or `SharedDefaultFonts::for_custom(fonts)` when non-empty) on the
/// calling thread so the first window's `TextSystem::for_window` hits an already-warmed `OnceLock`
/// without parsing unused bundled default fonts.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[doc(hidden)]
pub fn warm_fonts(fonts: &'static [&'static [u8]]) {
    if fonts.is_empty() {
        warm_default_fonts();
    } else {
        let _ = crate::system::shared_fonts::SharedDefaultFonts::for_custom(fonts);
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
thread_local! {
    static BOOT_ASYNC_WAKER: std::cell::RefCell<Option<Arc<dyn Fn() + Send + Sync>>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs `f` with a thread-local async system-fallback waker active so `TextSystem::for_window`
/// enables non-blocking background system fallbacks before running `load_installed` /
/// `load_slot_fallbacks`. Restores the previous slot on return or unwind.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[doc(hidden)]
pub fn with_boot_async_system_fallbacks<R>(
    waker: Arc<dyn Fn() + Send + Sync>,
    f: impl FnOnce() -> R,
) -> R {
    struct Guard(Option<Arc<dyn Fn() + Send + Sync>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            BOOT_ASYNC_WAKER.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let prev = BOOT_ASYNC_WAKER.with(|slot| slot.borrow_mut().replace(waker));
    let _guard = Guard(prev);
    f()
}

/// Returns a clone of the active thread-local boot async fallback waker, if any.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[cfg_attr(all(target_arch = "wasm32", not(target_os = "unknown")), allow(dead_code))]
pub(crate) fn boot_async_fallback_waker() -> Option<Arc<dyn Fn() + Send + Sync>> {
    BOOT_ASYNC_WAKER.with(|slot| slot.borrow().clone())
}

#[cfg(test)]
#[path = "face_weights_tests.rs"]
mod tests;
