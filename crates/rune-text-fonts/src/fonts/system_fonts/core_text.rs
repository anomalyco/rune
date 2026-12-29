//! Apple platforms: system font files found through CoreText, as DirectWrite finds them on Windows
//! (`direct_write`), so no font folder is walked and no font is parsed until a text needs it.
//! A text the app's fonts lack goes to CoreText's own fallback (`CTFontCreateForStringWithLanguage`,
//! what Safari and AppKit/UIKit fall back with), which names the font that covers it; a family's
//! files come from CoreText's descriptors for the family name. The system UI font's own families
//! are found from its file (`system_face_paths`).

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, TryLockError};

use rune_objc::cf::{
    CFArrayGetTypeID, CFDictionaryGetTypeID, CFGetTypeID, CFNumberGetTypeID, CFStringGetTypeID,
    CFStringRef,
};
use rune_objc::core_text::{
    CTFont, CTFontCollection, CTFontDescriptor, CTFontSymbolicTraits, CTFontUIFontType,
    create_font_descriptors_from_url, kCTFontCascadeListAttribute, kCTFontFamilyNameAttribute,
    kCTFontSymbolicTrait, kCTFontTraitsAttribute, kCTFontURLAttribute,
    kCTFontVariationAxesAttribute, kCTFontVariationAxisIdentifierKey,
    kCTFontVariationAxisMaximumValueKey, kCTFontVariationAxisMinimumValueKey, kCTFontWeightTrait,
};
use rune_objc::{
    CFArray, CFDictionary, CFIndex, CFNumber, CFRange, CFString, CFType, CFTypeID, CFURL,
    CFURLPathStyle, CfRef,
};

use super::apple_names::{
    SystemFace, cjk_candidates, fallback_files, is_hidden, is_last_resort, is_pingfang,
    sibling_file, system_family,
};
use super::chinese::ChineseFallbacks;

/// Runs `f` inside an Objective-C autorelease pool so CoreText/Foundation temporaries created on
/// plain background threads (such as `"rune-font-fallback"`, which have no `CFRunLoop`) are
/// drained immediately on return or unwind instead of accumulating until thread exit.
#[inline]
fn with_autorelease_pool<R>(f: impl FnOnce() -> R) -> R {
    rune_objc::autoreleasepool(f)
}

/// Casts `value` to `CfRef<T>` when its runtime CoreFoundation type ID matches `type_id`.
///
/// # Safety
///
/// `type_id` must be the exact CoreFoundation `CFTypeID` for `T`.
unsafe fn cf_downcast<T>(value: CfRef<CFType>, type_id: CFTypeID) -> Option<CfRef<T>> {
    if value.type_id() != type_id {
        return None;
    }
    // SAFETY: `value.type_id()` matched `type_id`, which caller guarantees is `T`'s type ID.
    Some(unsafe { value.cast::<T>() })
}

/// Retained element `index` of `array` if its runtime CoreFoundation type ID matches `type_id`.
///
/// # Safety
///
/// `type_id` must be the exact CoreFoundation `CFTypeID` for `T`, and `array` must store
/// valid CoreFoundation objects.
unsafe fn array_get_cf<T>(array: &CFArray, index: usize, type_id: CFTypeID) -> Option<CfRef<T>> {
    let raw = array.get_raw(index)?;
    if raw.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `array` stores valid CoreFoundation objects and `raw` is non-null.
    if unsafe { CFGetTypeID(raw) } != type_id {
        return None;
    }
    // SAFETY: `raw` matched `type_id` and `CFArrayGetValueAtIndex` follows the Get Rule.
    unsafe { CfRef::from_get_rule(raw.cast::<T>()) }
}

/// Looks up a retained `CFNumber` for `key` in a `CFDictionary` storing CoreFoundation objects.
///
/// # Safety
///
/// `key` must be a valid `CFStringRef` compatible with `dict`, and `dict` must store valid
/// CoreFoundation objects.
unsafe fn dict_get_number(dict: &CFDictionary, key: CFStringRef) -> Option<CfRef<CFNumber>> {
    // SAFETY: Caller guarantees `key` is compatible with `dict`.
    let raw = unsafe { dict.get_raw(key.cast()) }?;
    if raw.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `dict` stores valid CoreFoundation objects and `raw` is non-null.
    let is_num = unsafe { CFGetTypeID(raw) == CFNumberGetTypeID() };
    if !is_num {
        return None;
    }
    // SAFETY: `raw` matched `CFNumberGetTypeID()` and `CFDictionaryGetValue` follows the Get Rule.
    unsafe { CfRef::from_get_rule(raw.cast::<CFNumber>()) }
}

/// The file behind a CoreText attribute holder's `kCTFontURLAttribute`.
fn path_of(url: Option<CfRef<CFType>>) -> Option<PathBuf> {
    // SAFETY: `CFURL::cf_type_id()` is the exact `CFTypeID` for `CFURL`.
    let url = unsafe { cf_downcast::<CFURL>(url?, CFURL::cf_type_id()) }?;
    Some(PathBuf::from(
        url.copy_file_system_path(CFURLPathStyle::CFURLPOSIXPathStyle)?.to_string_utf8(),
    ))
}

/// The family name of `font` via CoreText's nullable `kCTFontFamilyNameAttribute`, or `None` when
/// the font's `name` table lacks a family name or is empty.
unsafe fn font_family_name(font: &CTFont) -> Option<String> {
    // SAFETY: `font` is a live `CTFont` and `kCTFontFamilyNameAttribute` is CoreText's
    // read-only family-name attribute key.
    let raw = unsafe { font.copy_attribute(kCTFontFamilyNameAttribute) }?;
    // SAFETY: `CFStringGetTypeID()` is the exact `CFTypeID` for `CFString`.
    unsafe { cf_downcast::<CFString>(raw, CFStringGetTypeID()) }
        .map(|s| s.to_string_utf8())
        .filter(|s| !s.is_empty())
}

/// Every available public font family from CoreText's font collection, read from CoreText's
/// descriptor metadata without walking font directories or opening font files.
pub fn installed_families() -> Vec<super::installed::RawFamily> {
    with_autorelease_pool(|| {
        const WGHT_TAG: i64 = u32::from_be_bytes(*b"wght") as i64;
        let mut out = Vec::new();
        // SAFETY: Passing `None` uses CoreText's default available-font collection options.
        let collection = unsafe { CTFontCollection::from_available_fonts(None) };
        let Some(collection) = collection else {
            return out;
        };
        let Some(descriptors) = collection.matching_font_descriptors() else {
            return out;
        };
        let desc_ty = CTFontDescriptor::cf_type_id();
        for i in 0..descriptors.len() {
            with_autorelease_pool(|| {
                // SAFETY: `descriptors` is a retained `CFArray` of `CTFontDescriptor` elements and
                // all queried CoreText descriptor attributes and type IDs are read-only.
                unsafe {
                    let Some(descriptor) = array_get_cf::<CTFontDescriptor>(&descriptors, i, desc_ty) else {
                        return;
                    };
                    let Some(name) = descriptor
                        .copy_attribute(kCTFontFamilyNameAttribute)
                        .and_then(|v| cf_downcast::<CFString>(v, CFStringGetTypeID()))
                        .map(|s| s.to_string_utf8())
                    else {
                        return;
                    };
                    if name.is_empty() || is_hidden(&name) {
                        return;
                    }
                    let mut monospace = false;
                    let mut weights = Vec::new();
                    if let Some(traits_raw) = descriptor.copy_attribute(kCTFontTraitsAttribute)
                        && let Some(traits) = cf_downcast::<CFDictionary>(traits_raw, CFDictionaryGetTypeID())
                    {
                        if let Some(sym) = dict_get_number(&traits, kCTFontSymbolicTrait)
                            .and_then(|n| n.to_i64().or_else(|| n.to_i32().map(i64::from)))
                        {
                            monospace = ((sym as u32) & CTFontSymbolicTraits::TraitMonoSpace.0) != 0;
                        }
                        if let Some(weight) = dict_get_number(&traits, kCTFontWeightTrait)
                            .and_then(|n| n.to_f64())
                        {
                            weights.push(super::installed::apple_weight_trait_to_css(weight));
                        }
                    }
                    if let Some(axes_raw) = descriptor.copy_attribute(kCTFontVariationAxesAttribute)
                        && let Some(axes) = cf_downcast::<CFArray>(axes_raw, CFArrayGetTypeID())
                    {
                        let dict_ty = CFDictionaryGetTypeID();
                        for j in 0..axes.len() {
                            let Some(axis) = array_get_cf::<CFDictionary>(&axes, j, dict_ty) else {
                                continue;
                            };
                            let tag = dict_get_number(&axis, kCTFontVariationAxisIdentifierKey)
                                .and_then(|n| n.to_i64().or_else(|| n.to_i32().map(i64::from)));
                            if tag != Some(WGHT_TAG) {
                                continue;
                            }
                            let min = dict_get_number(&axis, kCTFontVariationAxisMinimumValueKey)
                                .and_then(|n| n.to_f64());
                            let max = dict_get_number(&axis, kCTFontVariationAxisMaximumValueKey)
                                .and_then(|n| n.to_f64());
                            if let (Some(min), Some(max)) = (min, max) {
                                super::installed::push_weight_range(
                                    &mut weights,
                                    min as f32,
                                    max as f32,
                                );
                            }
                        }
                    }
                    out.push(super::installed::RawFamily { name, monospace, weights });
                }
            });
        }
        out
    })
}

/// CoreText's font registry is process-wide and needs no eager collection build.
pub fn prewarm() {}

fn take_if_nonempty<T: Default>(
    mutex: &Mutex<T>,
    is_empty: impl FnOnce(&T) -> bool,
) -> Option<T> {
    let mut guard = match mutex.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return None,
    };
    (!is_empty(&guard)).then(|| std::mem::take(&mut *guard))
}

/// Releases cached Chinese fallback cascades (including retained `CTFont` handles) and
/// hidden-family public-name lookups on idle rest, dropping them outside their mutexes.
pub fn rest() {
    let chinese = take_if_nonempty(&CHINESE, ChineseFallbacks::is_empty);
    let public_families = take_if_nonempty(&PUBLIC_FAMILIES, PublicFamilyCache::is_empty);
    drop(public_families);
    if let Some(chinese) = chinese {
        with_autorelease_pool(|| drop(chinese));
    }
}

/// Non-blocking cache-only lookup (CoreText resolves on demand).
pub fn try_cached_family_files(names: &[&str]) -> Option<Vec<PathBuf>> {
    names.is_empty().then(Vec::new)
}

/// Non-blocking cache-only lookup (CoreText resolves on demand).
pub fn try_cached_fallback_family_files(chars: &[char], _: Option<&str>) -> Option<Vec<PathBuf>> {
    chars.is_empty().then(Vec::new)
}

/// Single primary upright font file for the first installed family in `names` (used by
/// `ui-monospace` so Frame 1 maps one primary monospace face instead of up to 12 fallback files).
pub fn primary_mono_file(names: &[&str]) -> Option<PathBuf> {
    with_autorelease_pool(|| {
        for &name in names {
            if let Some(face) = system_family(name) {
                let ui = CTFont::new_ui_font_for_language(CTFontUIFontType::System, 0.0, None)?;
                // SAFETY: `ui` is a live `CTFont` and `kCTFontURLAttribute` is a read-only key.
                let ui_file = path_of(unsafe { ui.copy_attribute(kCTFontURLAttribute) })?;
                let Some(suffix) = face.suffix() else {
                    return Some(ui_file);
                };
                let stem = ui_file.file_stem().and_then(|s| s.to_str())?;
                let primary = ui_file.with_file_name(sibling_file(stem, &suffix));
                if primary.exists() {
                    return Some(primary);
                }
                continue;
            }
            if is_hidden(name) {
                continue;
            }
            for descriptor in matching(name) {
                // SAFETY: `descriptor` is live and `kCTFontURLAttribute` is a read-only key.
                if let Some(path) = path_of(unsafe { descriptor.copy_attribute(kCTFontURLAttribute) }) {
                    return Some(path);
                }
            }
        }
        None
    })
}

/// The files of the installed families `names`, in order, each file once.
pub fn family_files(names: &[&str]) -> Vec<PathBuf> {
    with_autorelease_pool(|| {
        let mut out: Vec<PathBuf> = Vec::with_capacity(names.len());
        let mut seen_sys: Vec<SystemFace<'_>> = Vec::new();
        for name in names {
            if let Some(face) = system_family(name) {
                if seen_sys.contains(&face) { continue; }
                seen_sys.push(face);
            }
            for path in family_paths(name) {
                if !out.contains(&path) {
                    out.push(path);
                }
            }
        }
        out
    })
}

/// The files of `face` of the system UI font. The UI font and its italic say where their own
/// files are; SF Mono and the other families named after it report no file, and sit beside the
/// UI font's, named after it (`SFNS.ttf` and `SFNSMono.ttf` on macOS, `SFUI.ttf` and
/// `SFUIMono.ttf` on iOS). A family with no such file has none.
fn system_face_paths(face: SystemFace<'_>) -> Vec<PathBuf> {
    let Some(ui) = CTFont::new_ui_font_for_language(CTFontUIFontType::System, 0.0, None) else {
        return Vec::new();
    };
    // SAFETY: `ui` is a live `CTFont` and `kCTFontURLAttribute` is a read-only key.
    let Some(file) = path_of(unsafe { ui.copy_attribute(kCTFontURLAttribute) }) else {
        return Vec::new();
    };
    let Some(suffix) = face.suffix() else {
        let italic = ui
            .copy_with_symbolic_traits(
                0.0,
                None,
                CTFontSymbolicTraits::TraitItalic,
                CTFontSymbolicTraits::TraitItalic,
            )
            .and_then(|f| {
                // SAFETY: `f` is a live `CTFont` and `kCTFontURLAttribute` is a read-only key.
                path_of(unsafe { f.copy_attribute(kCTFontURLAttribute) })
            });
        return std::iter::once(file.clone()).chain(italic.filter(|p| *p != file)).collect();
    };
    let Some(stem) = file.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let italic = format!("{suffix}Italic");
    // Move the owned `suffix` instead of cloning it.
    [suffix, italic]
        .into_iter()
        .map(|s| file.with_file_name(sibling_file(stem, &s)))
        .filter(|p| p.exists())
        .collect()
}

/// Every face file of family `name`, as CoreText matches the family name. The system UI font's
/// families (`System Font`, `.SF NS`, `.SF UI Mono`...) are hidden from CoreText's lists and
/// come from the UI font's file instead. Any other hidden name has no files: it is never given
/// to CoreText to match.
fn family_paths(name: &str) -> Vec<PathBuf> {
    if let Some(face) = system_family(name) {
        return system_face_paths(face);
    }
    if is_hidden(name) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for descriptor in matching(name) {
        // SAFETY: `descriptor` is live and `kCTFontURLAttribute` is a read-only key.
        if let Some(path) = path_of(unsafe { descriptor.copy_attribute(kCTFontURLAttribute) })
            && !out.contains(&path)
        {
            out.push(path);
        }
    }
    out
}

/// CoreText's descriptors for the faces of family `name`.
fn matching(name: &str) -> Vec<CfRef<CTFontDescriptor>> {
    let value = CFString::from_str(name);
    // SAFETY: `kCTFontFamilyNameAttribute` is a static `CFStringRef`, `value` is a live
    // `CFString`, and CoreText documents `matching_font_descriptors` as returning an array of
    // `CTFontDescriptor` elements.
    unsafe {
        let attrs =
            CFDictionary::from_pairs(&[kCTFontFamilyNameAttribute.cast()], &[value.as_type_ref()]);
        let Some(descriptor) = CTFontDescriptor::with_attributes(&attrs) else {
            return Vec::new();
        };
        let Some(matches) = descriptor.matching_font_descriptors(None) else {
            return Vec::new();
        };
        let desc_ty = CTFontDescriptor::cf_type_id();
        (0..matches.len())
            .filter_map(|i| array_get_cf::<CTFontDescriptor>(&matches, i, desc_ty))
            .collect()
    }
}

/// Whether a resolved font is PingFang and lacks readable SFNT outlines, evaluated lazily so
/// non-PingFang faces skip the table-directory query.
fn is_unsupported_pingfang_with(
    family: &str,
    path: Option<&Path>,
    has_supported_outlines: impl FnOnce() -> bool,
) -> bool {
    is_pingfang(family, path) && !has_supported_outlines()
}

/// Whether `font` is a PingFang face without supported SFNT outlines (`glyf`, `CFF `, `CFF2`,
/// or `hvgl`). Standard outlines render directly and `hvgl`-only faces (iOS 18+ / macOS 15+)
/// rasterize through CoreText in `rune-text-raster`.
fn is_unsupported_pingfang(font: &CTFont, family: &str, path: Option<&Path>) -> bool {
    is_unsupported_pingfang_with(family, path, || font.has_supported_outlines())
}

/// The files of family `name` as a stand-in for an unsupported PingFang face, or none when the
/// system answers the name with PingFang lacking readable outlines: each face CoreText matches is
/// made a font, and that font's own family, file, and tables are what count, not the name asked
/// for.
fn chinese_family_paths(name: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for descriptor in matching(name) {
        let Some(font) = CTFont::with_font_descriptor(&descriptor, 0.0, None) else {
            continue;
        };
        // SAFETY: `font` is a live `CTFont` and `kCTFontURLAttribute` is a read-only key.
        let (family, path) =
            unsafe { (font_family_name(&font), path_of(font.copy_attribute(kCTFontURLAttribute))) };
        if is_unsupported_pingfang(&font, family.as_deref().unwrap_or(""), path.as_deref()) {
            return Vec::new();
        }
        if let Some(path) = path
            && !out.contains(&path)
        {
            out.push(path);
        }
    }
    out
}

/// Whether `font` has a glyph for `ch`.
fn covers(font: &CTFont, ch: char) -> bool {
    let mut units = [0u16; 2];
    let units = ch.encode_utf16(&mut units);
    let mut glyphs = [0u16; 2];
    font.glyphs_for_characters(units, &mut glyphs)
}

/// A font of CoreText's cascade list. An entry is a font with a file, or only a role
/// (`.AppleJapaneseFont`, `.AppleSimplifiedChineseFont`) that says which characters it has and
/// names no file; `via` is then the system font with that one role as its whole cascade, which
/// CoreText's fallback resolves to the font standing behind the role for a character.
#[derive(Clone)]
pub struct CascadeFont {
    font: CfRef<CTFont>,
    via: Option<CfRef<CTFont>>,
}

// SAFETY: a `CTFont` is immutable once made, and CoreText documents its font objects as safe
// to use from several threads at once. This wrapper holds two of them and nothing else: no
// cell, no lock, no state of its own that a second thread could change.
unsafe impl Send for CascadeFont {}
// SAFETY: same as `Send` above — both `CTFont` handles are immutable and thread-safe.
unsafe impl Sync for CascadeFont {}

/// What Chinese falls back to, kept between lookups.
pub type Chinese = ChineseFallbacks<CascadeFont>;

static CHINESE: Mutex<Chinese> = Mutex::new(ChineseFallbacks::new());

enum ChineseStore<'a> {
    Global,
    #[cfg_attr(not(test), allow(dead_code))]
    Local(&'a mut Chinese),
}

impl ChineseStore<'_> {
    fn family(
        &mut self,
        candidates: &'static [&'static str],
        mut files_of: impl FnMut(&str) -> Vec<PathBuf>,
    ) -> Option<Vec<PathBuf>> {
        match self {
            ChineseStore::Global => {
                let hit = {
                    let guard = CHINESE.lock().unwrap_or_else(|e| e.into_inner());
                    guard.cached_family(candidates)
                };
                if let Some(hit) = hit {
                    return hit;
                }
                let chosen = candidates.iter().map(|name| files_of(name)).find(|files| !files.is_empty());
                let mut guard = CHINESE.lock().unwrap_or_else(|e| e.into_inner());
                guard.store_family(candidates, chosen);
                guard.cached_family(candidates).flatten()
            }
            ChineseStore::Local(state) => state.family(candidates, files_of).map(<[PathBuf]>::to_vec),
        }
    }

    fn cascade(
        &mut self,
        locale: Option<&str>,
        build: impl FnOnce() -> Vec<CascadeFont>,
    ) -> Vec<CascadeFont> {
        match self {
            ChineseStore::Global => {
                let hit = {
                    let guard = CHINESE.lock().unwrap_or_else(|e| e.into_inner());
                    guard.cached_cascade(locale)
                };
                if let Some(hit) = hit {
                    return hit;
                }
                let built = build();
                CHINESE.lock().unwrap_or_else(|e| e.into_inner()).store_cascade(locale, built)
            }
            ChineseStore::Local(state) => state.cascade(locale, build),
        }
    }
}

/// The fonts of `base`'s cascade list for `language`, omitting PingFang entries that lack
/// readable outlines (`glyf`, `CFF `, or `CFF2`).
fn cascade_fonts(base: &CTFont, language: Option<&CFString>) -> Vec<CascadeFont> {
    let desc_ty = CTFontDescriptor::cf_type_id();
    // SAFETY: `language` (when present) is a live `CFString`, CoreText documents the cascade
    // list as an array of `CTFontDescriptor` elements, and `kCTFontCascadeListAttribute` expects
    // a `CFArray` of `CTFontDescriptor` elements.
    unsafe {
        let languages = language.map(|l| CFArray::from_ptrs(&[std::ptr::from_ref(l).cast()]));
        let Some(list) = base.copy_default_cascade_list_for_languages(languages.as_deref()) else {
            return Vec::new();
        };
        (0..list.len())
            .filter_map(|i| array_get_cf::<CTFontDescriptor>(&list, i, desc_ty))
            .filter_map(|descriptor| {
                let font = CTFont::with_font_descriptor(&descriptor, 0.0, None)?;
                let family = font_family_name(&font);
                let path = path_of(font.copy_attribute(kCTFontURLAttribute));
                if is_unsupported_pingfang(&font, family.as_deref().unwrap_or(""), path.as_deref()) {
                    return None;
                }
                let via = if path.is_none() {
                    let only = CFArray::from_ptrs(&[descriptor.as_type_ref()]);
                    let attrs = CFDictionary::from_pairs(
                        &[kCTFontCascadeListAttribute.cast()],
                        &[only.as_type_ref()],
                    );
                    let desc = CTFontDescriptor::with_attributes(&attrs)?;
                    Some(base.copy_with_attributes(0.0, None, Some(&desc))?)
                } else {
                    None
                };
                Some(CascadeFont { font, via })
            })
            .collect()
    }
}

/// The first of `fonts` that has `ch` and, once a role is resolved to the font behind it, is
/// in a file and is neither an unsupported PingFang face nor the last-resort font.
fn stand_in(fonts: &[CascadeFont], ch: char, text: &CFString) -> Option<CfRef<CTFont>> {
    fonts.iter().find_map(|entry| {
        if !covers(&entry.font, ch) {
            return None;
        }
        let font = match &entry.via {
            Some(via) => via.for_string(text, CFRange::new(0, text.utf16_len() as CFIndex))?,
            None => entry.font.clone(),
        };
        // SAFETY: `font` is a live `CTFont` and `kCTFontURLAttribute` is a read-only key.
        let (family, path) =
            unsafe { (font_family_name(&font), path_of(font.copy_attribute(kCTFontURLAttribute))) };
        let fam = family.as_deref().unwrap_or("");
        let path = path?;
        (!is_unsupported_pingfang(&font, fam, Some(&path)) && !is_last_resort(fam)).then_some(font)
    })
}

/// The files of the fonts CoreText falls back to for `chars` in `locale` (a BCP 47 tag), each
/// with the rest of its family's files, so a bold label draws in the family's own bold (Hiragino
/// Sans W6, not W3 emboldened). A char no installed font covers adds nothing: CoreText answers
/// with its last-resort font, which is skipped.
pub fn fallback_family_files(chars: &[char], locale: Option<&str>) -> Vec<PathBuf> {
    fallback_family_files_with(chars, locale, &mut ChineseStore::Global, public_family)
}

fn fallback_family_files_with(
    chars: &[char],
    locale: Option<&str>,
    chinese: &mut ChineseStore<'_>,
    resolve_public: impl FnMut(&CTFont) -> Option<String>,
) -> Vec<PathBuf> {
    with_autorelease_pool(|| {
        let Some(base) = CTFont::new_ui_font_for_language(CTFontUIFontType::System, 0.0, None)
        else {
            return Vec::new();
        };
        fallback_family_files_for_base(&base, chars, locale, chinese, resolve_public, family_paths)
    })
}

fn fallback_family_files_for_base(
    base: &CTFont,
    chars: &[char],
    locale: Option<&str>,
    chinese: &mut ChineseStore<'_>,
    mut resolve_public: impl FnMut(&CTFont) -> Option<String>,
    mut resolve_family: impl FnMut(&str) -> Vec<PathBuf>,
) -> Vec<PathBuf> {
    with_autorelease_pool(|| {
        let mut out: Vec<PathBuf> = Vec::new();
        let mut families: Vec<String> = Vec::new();
        // Raw family names CoreText already answered with in this call: later characters from the
        // same family add nothing and are skipped before reading font descriptors again.
        let mut seen: Vec<String> = Vec::new();
        // SAFETY: CoreText fonts made for the lookup and read for their names and files only.
        unsafe {
            let base_name = font_family_name(base);
            let base_path = path_of(base.copy_attribute(kCTFontURLAttribute));
            let skip = |family: &Option<String>, path: &Option<PathBuf>, seen: &[String]| {
                match family.as_deref() {
                    Some(fam) => {
                        base_name.as_deref() == Some(fam)
                            || is_last_resort(fam)
                            || seen.iter().any(|s| s == fam)
                    }
                    None => path.is_none() || *path == base_path,
                }
            };
            let language = locale.map(CFString::from_str);
            for ch in chars {
                let text = CFString::from_str(ch.encode_utf8(&mut [0; 4]));
                let range = CFRange::new(0, text.utf16_len() as CFIndex);
                let Some(mut font) =
                    base.for_string_with_language(&text, range, language.as_deref())
                else {
                    continue;
                };
                let mut family = font_family_name(&font);
                let mut path = path_of(font.copy_attribute(kCTFontURLAttribute));
                // The system font itself (`.AppleSystemUIFont`, which is hidden too) already
                // covered the character, and `.LastResort` means no installed font covers it
                // (loading it as a fallback face would box every later fallback symbol). Check
                // both before `resolve_public`, which reads every face name in the file (369 faces
                // in `SFNS.ttf`).
                if skip(&family, &path, &seen) {
                    continue;
                }
                // PingFang faces exposing `glyf`, `CFF `, `CFF2`, or `hvgl` load directly
                // (`hvgl`-only faces rasterize through CoreText). When a PingFang face has none,
                // Chinese takes the first of `cjk_candidates` the system has as a font of its own:
                // Hiragino Sans GB, or Heiti TC for Traditional. Where it has none (or has Heiti
                // only as another name for unsupported PingFang, as on iOS 18+), the character
                // goes to the first font of CoreText's cascade that has it and isn't unsupported
                // PingFang, or to none. `chinese` remembers the family and the cascade, so only
                // the first Chinese character of a kind asks CoreText for them.
                if is_unsupported_pingfang(&font, family.as_deref().unwrap_or(""), path.as_deref()) {
                    if let Some(files) = chinese.family(
                        cjk_candidates(family.as_deref().unwrap_or(""), locale),
                        chinese_family_paths,
                    ) {
                        if let Some(fam) = family {
                            seen.push(fam);
                        }
                        for file in files {
                            if !out.contains(&file) {
                                out.push(file);
                            }
                        }
                        continue;
                    }
                    // Do not add PingFang to `seen` when using the per-character cascade: two
                    // Chinese characters can fall back to different cascade fonts (or one to none
                    // and the next to a Japanese font).
                    let fonts =
                        chinese.cascade(locale, || cascade_fonts(base, language.as_deref()));
                    let Some(other) = stand_in(&fonts, *ch, &text) else {
                        continue;
                    };
                    family = font_family_name(&other);
                    path = path_of(other.copy_attribute(kCTFontURLAttribute));
                    font = other;
                    if skip(&family, &path, &seen) {
                        continue;
                    }
                }
                // A nameless fallback font has no family to deduplicate or match by name: load its
                // file directly without calling `resolve_public` (which could pick a sibling face's
                // family in a font collection) or `matching("")`.
                let Some(family) = family else {
                    if let Some(file) = path
                        && !out.contains(&file)
                    {
                        out.push(file);
                    }
                    continue;
                };
                seen.push(family.clone());
                // A hidden family (`.Hiragino Kaku Gothic Interface`, CoreText's Japanese
                // fallback) can't be asked for by name, so its weights would never load: take the
                // family of its file's first public face instead (Hiragino Sans, W0-W9). A file
                // with no public face (`.SF Arabic`'s) is loaded from its own file only.
                let family = if is_hidden(&family) {
                    resolve_public(&font).filter(|s| !s.is_empty()).unwrap_or(family)
                } else {
                    family
                };
                if base_name.as_deref() == Some(family.as_str()) || families.contains(&family) {
                    continue;
                }
                for file in fallback_files(path, &family, &mut resolve_family) {
                    if !out.contains(&file) {
                        out.push(file);
                    }
                }
                families.push(family);
            }
        }
        out
    })
}

/// Bounds for `PublicFamilyCache` (entry count and slot + heap bytes).
const MAX_PUBLIC_FAMILY_ENTRIES: usize = 64;
const MAX_PUBLIC_FAMILY_BYTES: usize = 16 * 1024;

/// Bounded cache mapping a hidden-family font file path to the first public family name in that
/// file, so later fallback calls for the same hidden family avoid re-reading its descriptors.
#[derive(Default)]
struct PublicFamilyCache {
    entries: VecDeque<(Box<str>, Option<Box<str>>)>,
    bytes: usize,
}

impl PublicFamilyCache {
    const fn new() -> Self {
        Self { entries: VecDeque::new(), bytes: 0 }
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.entries.capacity() == 0
    }

    fn entry_bytes(key: &str, value: Option<&str>) -> usize {
        std::mem::size_of::<(Box<str>, Option<Box<str>>)>() + key.len() + value.map_or(0, str::len)
    }

    fn get(&self, key: &str) -> Option<Option<String>> {
        self.entries
            .iter()
            .find(|(k, _)| &**k == key)
            .map(|(_, v)| v.as_deref().map(str::to_owned))
    }

    fn insert(&mut self, key: String, value: Option<String>) {
        if self.entries.iter().any(|(k, _)| &**k == key) {
            return;
        }
        let cost = Self::entry_bytes(&key, value.as_deref());
        if cost > MAX_PUBLIC_FAMILY_BYTES {
            return;
        }
        while self.entries.len() >= MAX_PUBLIC_FAMILY_ENTRIES || self.bytes + cost > MAX_PUBLIC_FAMILY_BYTES {
            let Some((old_key, old_val)) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= Self::entry_bytes(&old_key, old_val.as_deref());
        }
        self.bytes += cost;
        self.entries.push_back((key.into_boxed_str(), value.map(String::into_boxed_str)));
    }
}

static PUBLIC_FAMILIES: Mutex<PublicFamilyCache> = Mutex::new(PublicFamilyCache::new());

/// The family of the first face in `font`'s file whose family isn't hidden (`.`-prefixed).
fn public_family(font: &CTFont) -> Option<String> {
    // SAFETY: `font` is a live `CTFont`, `kCTFontURLAttribute` is CoreText's constant URL
    // attribute key, and `CFURL::cf_type_id()` is the exact `CFTypeID` for `CFURL`.
    let url = unsafe {
        let raw = font.copy_attribute(kCTFontURLAttribute)?;
        cf_downcast::<CFURL>(raw, CFURL::cf_type_id())?
    };
    let Some(key) =
        url.copy_file_system_path(CFURLPathStyle::CFURLPOSIXPathStyle).map(|p| p.to_string_utf8())
    else {
        return scan_public_family(&url);
    };
    let hit = {
        let guard = PUBLIC_FAMILIES.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(&key)
    };
    if let Some(hit) = hit {
        return hit;
    }
    // Read SFNT `name` tables from the cached/mapped blob first so large variable collections
    // (e.g. `PingFangUI.ttc`, 268 instances) skip `CTFontManagerCreateFontDescriptorsFromURL`.
    let found = super::blobs::load_blob(Path::new(&key))
        .and_then(|blob| crate::fonts::collection::scan::first_public_family_name(blob.as_ref()))
        .map(|name| name.filter(|n| system_family(n).is_none()))
        .unwrap_or_else(|| scan_public_family(&url));
    let mut guard = PUBLIC_FAMILIES.lock().unwrap_or_else(|e| e.into_inner());
    guard.insert(key, found.clone());
    found
}

/// Reads the descriptors in `url` and returns the first non-hidden family name.
fn scan_public_family(url: &CFURL) -> Option<String> {
    let faces = create_font_descriptors_from_url(url)?;
    let desc_ty = CTFontDescriptor::cf_type_id();
    // SAFETY: CoreText documents `CTFontManagerCreateFontDescriptorsFromURL` as returning an
    // array of `CTFontDescriptor` elements; `kCTFontFamilyNameAttribute` is a read-only key.
    unsafe {
        let str_ty = CFStringGetTypeID();
        (0..faces.len()).filter_map(|i| array_get_cf::<CTFontDescriptor>(&faces, i, desc_ty)).find_map(|d| {
            let name = d
                .copy_attribute(kCTFontFamilyNameAttribute)
                .and_then(|v| cf_downcast::<CFString>(v, str_ty))?
                .to_string_utf8();
            (!name.is_empty() && !is_hidden(&name)).then_some(name)
        })
    }
}

#[cfg(test)]
#[path = "core_text_tests.rs"]
mod tests;
