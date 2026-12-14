//! Apple platforms: system font files found through CoreText, as DirectWrite finds them on Windows
//! (`direct_write`), so no font folder is walked and no font is parsed until a text needs it.
//! A text the app's fonts lack goes to CoreText's own fallback (`CTFontCreateForStringWithLanguage`,
//! what Safari and AppKit/UIKit fall back with), which names the font that covers it; a family's
//! files come from CoreText's descriptors for the family name. The system UI font's own families
//! are found from its file (`system_face_paths`).

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::Mutex;

use objc2_core_foundation::{
    CFArray, CFDictionary, CFIndex, CFNumber, CFRange, CFRetained, CFString, CFType, CFURL,
    CFURLPathStyle,
};
use objc2_core_text::{
    CTFont, CTFontCollection, CTFontDescriptor, CTFontManagerCreateFontDescriptorsFromURL,
    CTFontSymbolicTraits, CTFontUIFontType, kCTFontCascadeListAttribute, kCTFontFamilyNameAttribute,
    kCTFontSymbolicTrait, kCTFontTraitsAttribute, kCTFontURLAttribute,
    kCTFontVariationAxesAttribute, kCTFontVariationAxisIdentifierKey,
    kCTFontVariationAxisMaximumValueKey, kCTFontVariationAxisMinimumValueKey, kCTFontWeightTrait,
};

use super::apple_names::{
    SystemFace, cjk_candidates, fallback_files, is_hidden, is_last_resort, is_pingfang,
    sibling_file, system_family,
};
use super::chinese::ChineseFallbacks;

#[link(name = "objc", kind = "dylib")]
unsafe extern "C-unwind" {
    fn objc_autoreleasePoolPush() -> *mut std::ffi::c_void;
    fn objc_autoreleasePoolPop(pool: *mut std::ffi::c_void);
}

/// Runs `f` inside an Objective-C autorelease pool so CoreText/Foundation temporaries created on
/// plain background threads (such as `"rune-font-fallback"`, which have no `CFRunLoop`) are
/// drained immediately on return or unwind instead of accumulating until thread exit.
#[inline]
fn with_autorelease_pool<R>(f: impl FnOnce() -> R) -> R {
    struct Pool(*mut std::ffi::c_void);
    impl Drop for Pool {
        #[inline]
        fn drop(&mut self) {
            // SAFETY: `self.0` was returned by `objc_autoreleasePoolPush` on this same thread,
            // and `Pool` is `!Send` so `drop` pops it on the pushing thread in LIFO order.
            unsafe { objc_autoreleasePoolPop(self.0) };
        }
    }
    // SAFETY: `objc_autoreleasePoolPush` is part of Apple's public `libobjc` ABI, always linked
    // alongside CoreFoundation and CoreText on Apple targets.
    let _pool = Pool(unsafe { objc_autoreleasePoolPush() });
    f()
}

/// The file behind a CoreText attribute holder's `kCTFontURLAttribute`.
fn path_of(url: Option<CFRetained<CFType>>) -> Option<PathBuf> {
    let url = url?.downcast::<CFURL>().ok()?;
    Some(PathBuf::from(url.file_system_path(CFURLPathStyle::CFURLPOSIXPathStyle)?.to_string()))
}

/// The family name of `font` via CoreText's nullable `kCTFontFamilyNameAttribute`, or `None` when
/// the font's `name` table lacks a family name or is empty. Calling `CTFont::family_name()` panics
/// in `objc2-core-text` when `CTFontCopyFamilyName` returns `NULL`.
unsafe fn font_family_name(font: &CTFont) -> Option<String> {
    // SAFETY: `font` is a live `CTFont` and `kCTFontFamilyNameAttribute` is CoreText's
    // read-only family-name attribute key.
    unsafe { font.attribute(kCTFontFamilyNameAttribute) }?
        .downcast::<CFString>()
        .ok()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
}

/// Every available public font family from CoreText's font collection, read from CoreText's
/// descriptor metadata without walking font directories or opening font files.
pub(super) fn installed_families() -> Vec<super::installed::RawFamily> {
    with_autorelease_pool(|| {
        const WGHT_TAG: i64 = u32::from_be_bytes(*b"wght") as i64;
        let mut out = Vec::new();
        // SAFETY: CoreText's available-font collection and descriptor array are read-only and
        // retain-counted.
        let descriptors: CFRetained<CFArray<CTFontDescriptor>> = unsafe {
            let collection = CTFontCollection::from_available_fonts(None);
            let Some(descriptors) = collection.matching_font_descriptors() else {
                return out;
            };
            CFRetained::cast_unchecked(descriptors)
        };
        for i in 0..descriptors.len() {
            with_autorelease_pool(|| {
                // SAFETY: `descriptors` is a retained `CFArray<CTFontDescriptor>` and all queried
                // CoreText descriptor attributes are read-only and retain-counted.
                unsafe {
                    let Some(descriptor) = descriptors.get(i) else { return };
                    let Some(name) = descriptor
                        .attribute(kCTFontFamilyNameAttribute)
                        .and_then(|v| v.downcast::<CFString>().ok())
                        .map(|s| s.to_string())
                    else {
                        return;
                    };
                    if name.is_empty() || is_hidden(&name) {
                        return;
                    }
                    let mut monospace = false;
                    let mut weights = Vec::new();
                    if let Some(traits_raw) = descriptor.attribute(kCTFontTraitsAttribute)
                        && let Ok(traits) = traits_raw.downcast::<CFDictionary>()
                    {
                        let traits: CFRetained<CFDictionary<CFString, CFType>> =
                            CFRetained::cast_unchecked(traits);
                        if let Some(sym) = traits
                            .get(kCTFontSymbolicTrait)
                            .and_then(|v| v.downcast::<CFNumber>().ok())
                            .and_then(|n| n.as_i64().or_else(|| n.as_i32().map(i64::from)))
                        {
                            monospace = ((sym as u32) & CTFontSymbolicTraits::TraitMonoSpace.0) != 0;
                        }
                        if let Some(weight) = traits
                            .get(kCTFontWeightTrait)
                            .and_then(|v| v.downcast::<CFNumber>().ok())
                            .and_then(|n| n.as_f64())
                        {
                            weights.push(super::installed::apple_weight_trait_to_css(weight));
                        }
                    }
                    if let Some(axes_raw) = descriptor.attribute(kCTFontVariationAxesAttribute)
                        && let Ok(axes) = axes_raw.downcast::<CFArray>()
                    {
                        let axes: CFRetained<CFArray<CFDictionary>> =
                            CFRetained::cast_unchecked(axes);
                        for j in 0..axes.len() {
                            let Some(axis_raw) = axes.get(j) else { continue };
                            let axis: CFRetained<CFDictionary<CFString, CFType>> =
                                CFRetained::cast_unchecked(axis_raw);
                            let tag = axis
                                .get(kCTFontVariationAxisIdentifierKey)
                                .and_then(|v| v.downcast::<CFNumber>().ok())
                                .and_then(|n| n.as_i64().or_else(|| n.as_i32().map(i64::from)));
                            if tag != Some(WGHT_TAG) {
                                continue;
                            }
                            let min = axis
                                .get(kCTFontVariationAxisMinimumValueKey)
                                .and_then(|v| v.downcast::<CFNumber>().ok())
                                .and_then(|n| n.as_f64());
                            let max = axis
                                .get(kCTFontVariationAxisMaximumValueKey)
                                .and_then(|v| v.downcast::<CFNumber>().ok())
                                .and_then(|n| n.as_f64());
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
pub(super) fn prewarm() {}

/// Non-blocking cache-only lookup (CoreText resolves on demand).
pub(super) fn try_cached_family_files(names: &[&str]) -> Option<Vec<PathBuf>> {
    names.is_empty().then(Vec::new)
}

/// Non-blocking cache-only lookup (CoreText resolves on demand).
pub(super) fn try_cached_fallback_family_files(chars: &[char], _: Option<&str>) -> Option<Vec<PathBuf>> {
    chars.is_empty().then(Vec::new)
}

/// Single primary upright font file for the first installed family in `names` (used by
/// `ui-monospace` so Frame 1 maps one primary monospace face instead of up to 12 fallback files).
pub(super) fn primary_mono_file(names: &[&str]) -> Option<PathBuf> {
    with_autorelease_pool(|| {
        for &name in names {
            if let Some(face) = system_family(name) {
                // SAFETY: queries the system UI font's URL only; no font file is opened.
                let ui_file = unsafe {
                    let ui = CTFont::new_ui_font_for_language(CTFontUIFontType::System, 0.0, None)?;
                    path_of(ui.attribute(kCTFontURLAttribute))?
                };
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
                // SAFETY: reads CoreText descriptor URL attribute only.
                if let Some(path) = path_of(unsafe { descriptor.attribute(kCTFontURLAttribute) }) {
                    return Some(path);
                }
            }
        }
        None
    })
}

/// The files of the installed families `names`, in order, each file once.
pub(super) fn family_files(names: &[&str]) -> Vec<PathBuf> {
    with_autorelease_pool(|| {
        let mut out: Vec<PathBuf> = Vec::with_capacity(names.len());
        for name in names {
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
    // SAFETY: the system UI font and its italic, read for their files only.
    let (file, italic) = unsafe {
        let Some(ui) = CTFont::new_ui_font_for_language(CTFontUIFontType::System, 0.0, None) else {
            return Vec::new();
        };
        let Some(file) = path_of(ui.attribute(kCTFontURLAttribute)) else {
            return Vec::new();
        };
        let italic = ui
            .copy_with_symbolic_traits(
                0.0,
                std::ptr::null(),
                CTFontSymbolicTraits::TraitItalic,
                CTFontSymbolicTraits::TraitItalic,
            )
            .and_then(|f| path_of(f.attribute(kCTFontURLAttribute)));
        (file, italic)
    };
    let Some(suffix) = face.suffix() else {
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
        // SAFETY: a CoreText descriptor, read for its file only.
        if let Some(path) = path_of(unsafe { descriptor.attribute(kCTFontURLAttribute) })
            && !out.contains(&path)
        {
            out.push(path);
        }
    }
    out
}

/// CoreText's descriptors for the faces of family `name`.
fn matching(name: &str) -> Vec<CFRetained<CTFontDescriptor>> {
    // SAFETY: CoreText descriptors built from and read for their attributes only.
    unsafe {
        let key: &CFString = kCTFontFamilyNameAttribute;
        let value = CFString::from_str(name);
        let attrs = CFDictionary::<CFString, CFType>::from_slices(&[key], &[value.as_ref()]);
        let descriptor = CTFontDescriptor::with_attributes(attrs.as_opaque());
        let Some(matches) = descriptor.matching_font_descriptors(None) else {
            return Vec::new();
        };
        // An array of font descriptors, as CoreText documents it.
        let matches: CFRetained<CFArray<CTFontDescriptor>> = CFRetained::cast_unchecked(matches);
        (0..matches.len()).filter_map(|i| matches.get(i)).collect()
    }
}

/// The files of family `name` as a stand-in for PingFang, or none when the system answers the
/// name with PingFang itself: each face CoreText matches is made a font, and that font's own
/// family and file are what count, not the name asked for.
fn chinese_family_paths(name: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for descriptor in matching(name) {
        // SAFETY: a font made from CoreText's descriptor, read for its name and file only.
        let (family, path) = unsafe {
            let font = CTFont::with_font_descriptor(&descriptor, 0.0, std::ptr::null());
            (font_family_name(&font), path_of(font.attribute(kCTFontURLAttribute)))
        };
        if is_pingfang(family.as_deref().unwrap_or(""), path.as_deref()) {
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
    let Some(chars_ptr) = NonNull::new(units.as_mut_ptr()) else {
        return false;
    };
    let Some(glyphs_ptr) = NonNull::new(glyphs.as_mut_ptr()) else {
        return false;
    };
    // SAFETY: both buffers hold at least `units.len()` `u16` elements (`UniChar` and `CGGlyph`).
    unsafe { font.glyphs_for_characters(chars_ptr, glyphs_ptr, units.len() as CFIndex) }
}

/// A font of CoreText's cascade list. An entry is a font with a file, or only a role
/// (`.AppleJapaneseFont`, `.AppleSimplifiedChineseFont`) that says which characters it has and
/// names no file; `via` is then the system font with that one role as its whole cascade, which
/// CoreText's fallback resolves to the font standing behind the role for a character.
#[derive(Clone)]
pub(super) struct CascadeFont {
    font: CFRetained<CTFont>,
    via: Option<CFRetained<CTFont>>,
}

// SAFETY: a `CTFont` is immutable once made, and CoreText documents its font objects as safe
// to use from several threads at once. This wrapper holds two of them and nothing else: no
// cell, no lock, no state of its own that a second thread could change.
unsafe impl Send for CascadeFont {}
// SAFETY: same as `Send` above — both `CTFont` handles are immutable and thread-safe.
unsafe impl Sync for CascadeFont {}

/// What Chinese falls back to, kept between lookups.
pub(super) type Chinese = ChineseFallbacks<CascadeFont>;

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

/// The fonts of `base`'s cascade list for `language`, PingFang's own entries left out.
fn cascade_fonts(base: &CTFont, language: Option<&CFString>) -> Vec<CascadeFont> {
    // SAFETY: CoreText's cascade list, an array of font descriptors as CoreText documents it,
    // fonts made from them, and copies of `base` with one of them as their cascade list.
    unsafe {
        let languages = language.map(|l| CFArray::from_objects(&[l]));
        let Some(list) = base.default_cascade_list_for_languages(languages.as_ref().map(|l| l.as_opaque())) else {
            return Vec::new();
        };
        let list: CFRetained<CFArray<CTFontDescriptor>> = CFRetained::cast_unchecked(list);
        (0..list.len())
            .filter_map(|i| list.get(i))
            .filter_map(|descriptor| {
                let font = CTFont::with_font_descriptor(&descriptor, 0.0, std::ptr::null());
                let family = font_family_name(&font);
                let path = path_of(font.attribute(kCTFontURLAttribute));
                if is_pingfang(family.as_deref().unwrap_or(""), path.as_deref()) {
                    return None;
                }
                let via = path.is_none().then(|| {
                    let key: &CFString = kCTFontCascadeListAttribute;
                    let only = CFArray::from_objects(&[&*descriptor]);
                    let attrs = CFDictionary::<CFString, CFType>::from_slices(&[key], &[only.as_ref()]);
                    base.copy_with_attributes(
                        0.0,
                        std::ptr::null(),
                        Some(&CTFontDescriptor::with_attributes(attrs.as_opaque())),
                    )
                });
                Some(CascadeFont { font, via })
            })
            .collect()
    }
}

/// The first of `fonts` that has `ch` and, once a role is resolved to the font behind it, is
/// in a file and is neither PingFang nor the last-resort font.
fn stand_in(fonts: &[CascadeFont], ch: char, text: &CFString) -> Option<CFRetained<CTFont>> {
    fonts.iter().find_map(|entry| {
        if !covers(&entry.font, ch) {
            return None;
        }
        // SAFETY: CoreText's fallback for one character, read for its name and file only.
        unsafe {
            let font = match &entry.via {
                Some(via) => CTFont::for_string(via, text, CFRange { location: 0, length: text.length() }),
                None => entry.font.clone(),
            };
            let family = font_family_name(&font);
            let fam = family.as_deref().unwrap_or("");
            let path = path_of(font.attribute(kCTFontURLAttribute))?;
            (!is_pingfang(fam, Some(&path)) && !is_last_resort(fam)).then_some(font)
        }
    })
}

/// The files of the fonts CoreText falls back to for `chars` in `locale` (a BCP 47 tag), each
/// with the rest of its family's files, so a bold label draws in the family's own bold (Hiragino
/// Sans W6, not W3 emboldened). A char no installed font covers adds nothing: CoreText answers
/// with its last-resort font, which is skipped.
pub(super) fn fallback_family_files(chars: &[char], locale: Option<&str>) -> Vec<PathBuf> {
    fallback_family_files_with(chars, locale, &mut ChineseStore::Global, public_family)
}

fn fallback_family_files_with(
    chars: &[char],
    locale: Option<&str>,
    chinese: &mut ChineseStore<'_>,
    resolve_public: impl FnMut(&CTFont) -> Option<String>,
) -> Vec<PathBuf> {
    with_autorelease_pool(|| {
        // SAFETY: queries the system UI font as CoreText's fallback base only.
        let Some(base) =
            (unsafe { CTFont::new_ui_font_for_language(CTFontUIFontType::System, 0.0, None) })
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
            let base_path = path_of(base.attribute(kCTFontURLAttribute));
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
                let range = CFRange { location: 0, length: text.length() };
                let mut font =
                    CTFont::for_string_with_language(base, &text, range, language.as_deref());
                let mut family = font_family_name(&font);
                let mut path = path_of(font.attribute(kCTFontURLAttribute));
                // The system font itself (`.AppleSystemUIFont`, which is hidden too) already
                // covered the character, and `.LastResort` means no installed font covers it
                // (loading it as a fallback face would box every later fallback symbol). Check
                // both before `resolve_public`, which reads every face name in the file (369 faces
                // in `SFNS.ttf`).
                if skip(&family, &path, &seen) {
                    continue;
                }
                // PingFang (CoreText's Chinese fallback) draws with `hvgl` outlines, which no
                // outline reader here can draw. Chinese takes the first of `cjk_candidates` the
                // system has as a font of its own: Hiragino Sans GB, or Heiti TC for Traditional.
                // Where it has none (or has Heiti only as another name for PingFang, as on iOS),
                // the character goes to the first font of CoreText's cascade that has it and isn't
                // PingFang, or to none. `chinese` remembers the family and the cascade, so only
                // the first Chinese character of a kind asks CoreText for them.
                if is_pingfang(family.as_deref().unwrap_or(""), path.as_deref()) {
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
                    path = path_of(other.attribute(kCTFontURLAttribute));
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
struct PublicFamilyCache {
    entries: VecDeque<(Box<str>, Option<Box<str>>)>,
    bytes: usize,
}

impl PublicFamilyCache {
    const fn new() -> Self {
        Self { entries: VecDeque::new(), bytes: 0 }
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

/// The family of the first face in `font`'s file whose family isn't hidden (`.`-prefixed).
fn public_family(font: &CTFont) -> Option<String> {
    static CACHE: Mutex<PublicFamilyCache> = Mutex::new(PublicFamilyCache::new());
    // SAFETY: `font` is a live `CTFont` and `kCTFontURLAttribute` is CoreText's constant URL attribute key.
    let url = unsafe { font.attribute(kCTFontURLAttribute) }?.downcast::<CFURL>().ok()?;
    let Some(key) = url.file_system_path(CFURLPathStyle::CFURLPOSIXPathStyle).map(|p| p.to_string()) else {
        return scan_public_family(&url);
    };
    let hit = {
        let guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(&key)
    };
    if let Some(hit) = hit {
        return hit;
    }
    let found = scan_public_family(&url);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    guard.insert(key, found.clone());
    found
}

/// Reads the descriptors in `url` and returns the first non-hidden family name.
fn scan_public_family(url: &CFURL) -> Option<String> {
    // SAFETY: CoreText's descriptors for the file, read for their family names only.
    unsafe {
        let faces = CTFontManagerCreateFontDescriptorsFromURL(url)?;
        // An array of font descriptors, as CoreText documents it.
        let faces: CFRetained<CFArray<CTFontDescriptor>> = CFRetained::cast_unchecked(faces);
        (0..faces.len()).filter_map(|i| faces.get(i)).find_map(|d| {
            let name = d.attribute(kCTFontFamilyNameAttribute)?.downcast::<CFString>().ok()?.to_string();
            (!name.is_empty() && !is_hidden(&name)).then_some(name)
        })
    }
}

#[cfg(test)]
#[path = "core_text_tests.rs"]
mod tests;
