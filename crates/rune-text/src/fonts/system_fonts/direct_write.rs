//! Windows: system font files found through DirectWrite, so the Fonts folder is never listed and
//! no font file is opened until a text needs it. A family's files come by name from the system
//! font collection (the font cache service already knows every installed face), and a text the
//! app's fonts lack goes to Windows' own fallback (`IDWriteFontFallback::MapCharacters`, what
//! Edge and Notepad fall back with), which names the one font that covers it.

#![allow(unsafe_code)]

use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows::Win32::Graphics::DirectWrite::*;
use windows::core::{BOOL, HSTRING, Interface, PCWSTR, implement};

/// The factory's system collections and fallback, made the first time a text needs a system font.
struct DirectWrite {
    /// Typographic family collection (`IDWriteFactory6`, Windows 10 1803+), unifying multi-axis
    /// variable and optical-size families such as `"Segoe UI Variable"` and `"Sitka"`.
    typographic: Option<IDWriteFontCollection1>,
    /// Legacy Weight-Stretch-Style (WSS) collection (`IDWriteFactory3`), kept as fallback for
    /// pre-1803 Windows 10 and legacy WSS optical-size sub-family names such as
    /// `"Segoe UI Variable Display"` and `"Sitka Banner"`.
    wss: IDWriteFontCollection1,
    fallback: IDWriteFontFallback,
}

thread_local! {
    static DW: Option<DirectWrite> = make();
}

fn make() -> Option<DirectWrite> {
    // SAFETY: the shared factory and what it hands out, used on this thread only.
    unsafe {
        let factory: IDWriteFactory3 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
        let mut wss = None;
        factory.GetSystemFontCollection(false, &mut wss, false).ok()?;
        let typographic = factory
            .cast::<IDWriteFactory6>()
            .ok()
            .and_then(|f6| {
                // SAFETY: `f6` is a live `IDWriteFactory6` queried from the shared factory on this
                // thread; the returned typographic collection stays on this thread only.
                unsafe { f6.GetSystemFontCollection(false, DWRITE_FONT_FAMILY_MODEL_TYPOGRAPHIC) }
                    .ok()
            })
            .and_then(|c2| c2.cast::<IDWriteFontCollection1>().ok());
        Some(DirectWrite {
            typographic,
            wss: wss?,
            fallback: factory.GetSystemFontFallback().ok()?,
        })
    }
}

/// DirectWrite reads from Windows' system font cache service and needs no eager build.
pub(super) fn prewarm() {}

/// Non-blocking cache-only lookup (DirectWrite resolves on demand).
pub(super) fn try_cached_family_files(names: &[&str]) -> Option<Vec<PathBuf>> {
    names.is_empty().then(Vec::new)
}

/// Non-blocking cache-only lookup (DirectWrite resolves on demand).
pub(super) fn try_cached_fallback_family_files(chars: &[char], _: Option<&str>) -> Option<Vec<PathBuf>> {
    chars.is_empty().then(Vec::new)
}

/// Single primary regular upright font file for the first installed family in `names` (used by
/// `ui-monospace` so Frame 1 maps one primary monospace face instead of up to 12 fallback files).
pub(super) fn primary_mono_file(names: &[&str]) -> Option<PathBuf> {
    for &name in names {
        if let Some((path, _)) = default_face_path_and_index(name) {
            return Some(path);
        }
    }
    None
}

/// Looks up `name` in the typographic collection first (resolving unified multi-axis families such
/// as `"Segoe UI Variable"` and `"Sitka"`), falling back to the legacy WSS collection when absent
/// so WSS sub-family names (such as `"Segoe UI Variable Display"` or `"Sitka Banner"`) continue
/// resolving.
unsafe fn find_family(dw: &DirectWrite, name: &HSTRING) -> Option<IDWriteFontFamily1> {
    for collection in [dw.typographic.as_ref(), Some(&dw.wss)].into_iter().flatten() {
        let (mut index, mut exists) = (0u32, BOOL(0));
        // SAFETY: `collection` is a live thread-local `IDWriteFontCollection1`; `FindFamilyName`
        // and `GetFontFamily` read immutable system font metadata without retaining raw pointers.
        unsafe {
            if collection.FindFamilyName(name, &mut index, &mut exists).is_ok()
                && exists.as_bool()
                && let Ok(family) = collection.GetFontFamily(index)
            {
                return Some(family);
            }
        }
    }
    None
}

/// The files of the installed families `names` (any of their names, case aside), in order, each
/// file once. Nothing is opened: the paths come from the font cache.
pub(super) fn family_files(names: &[&str]) -> Vec<PathBuf> {
    DW.with(|dw| {
        let Some(dw) = dw else { return Vec::new() };
        let mut out: Vec<PathBuf> = Vec::new();
        for name in names {
            let query = HSTRING::from(*name);
            // SAFETY: `dw`'s collections are live on this thread; family face references are read only.
            unsafe {
                let Some(family) = find_family(dw, &query) else { continue };
                for i in 0..family.GetFontCount() {
                    if let Some(path) = family.GetFontFaceReference(i).ok().and_then(|r| path_of(&r))
                        && !out.contains(&path)
                    {
                        out.push(path);
                    }
                }
            }
        }
        out
    })
}

fn default_face_path_and_index(name: &str) -> Option<(PathBuf, u32)> {
    DW.with(|dw| {
        let dw = dw.as_ref()?;
        let query = HSTRING::from(name);
        // SAFETY: `dw`'s collections are live thread-local `IDWriteFontCollection1`s; all calls
        // read immutable system font metadata without retaining raw pointers beyond the call.
        unsafe {
            let family = find_family(dw, &query)?;
            let font = pick_default_font(&family)?;
            let face_ref = font.GetFontFaceReference().ok()?;
            let path = path_of(&face_ref)?;
            Some((path, face_ref.GetFontFaceIndex()))
        }
    })
}

/// The default (regular upright, or first available) local face `(path, index)` of `name` in
/// DirectWrite's system font collection, read from Windows' font cache without opening font files.
pub(super) fn default_face(name: &str) -> Option<super::installed::FamilyFace> {
    let (path, index) = default_face_path_and_index(name)?;
    Some(super::installed::FamilyFace::from_path(path, index))
}

/// Picks the family's regular upright normal-stretch face, preferring non-simulated faces over
/// DirectWrite-synthesized bold/oblique faces, and falling back to the matched or first face.
unsafe fn pick_default_font(family: &IDWriteFontFamily1) -> Option<IDWriteFont3> {
    // SAFETY: `family` is a live `IDWriteFontFamily1`; queried strictly within `GetFontCount()`.
    unsafe {
        let matched = family
            .GetFirstMatchingFont(
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
            )
            .ok()
            .and_then(|f| f.cast::<IDWriteFont3>().ok());
        if let Some(ref font) = matched
            && font.GetSimulations() == DWRITE_FONT_SIMULATIONS_NONE
        {
            return matched;
        }
        let count = family.GetFontCount();
        let mut best: Option<((u8, u32, u32), IDWriteFont3)> = None;
        for i in 0..count {
            let Ok(font) = family.GetFont(i) else { continue };
            if font.GetSimulations() != DWRITE_FONT_SIMULATIONS_NONE {
                continue;
            }
            let style_rank = match font.GetStyle() {
                DWRITE_FONT_STYLE_NORMAL => 0u8,
                DWRITE_FONT_STYLE_OBLIQUE => 1,
                _ => 2,
            };
            let stretch_dist = font.GetStretch().0.abs_diff(DWRITE_FONT_STRETCH_NORMAL.0);
            let weight_dist = font.GetWeight().0.abs_diff(DWRITE_FONT_WEIGHT_NORMAL.0);
            let rank = (style_rank, stretch_dist, weight_dist);
            if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
                best = Some((rank, font));
            }
        }
        best.map(|(_, font)| font)
            .or(matched)
            .or_else(|| (count > 0).then(|| family.GetFont(0).ok()).flatten())
    }
}

/// Every installed font family in DirectWrite's system font collection, read from Windows' font
/// cache without listing the Fonts folder or opening font files.
pub(super) fn installed_families() -> Vec<super::installed::RawFamily> {
    DW.with(|dw| {
        let Some(dw) = dw else { return Vec::new() };
        let collection = dw.typographic.as_ref().unwrap_or(&dw.wss);
        let mut out = Vec::new();
        // SAFETY: `collection` is a live `IDWriteFontCollection1` queried for read-only metadata.
        unsafe {
            let count = collection.GetFontFamilyCount();
            for i in 0..count {
                let Ok(family) = collection.GetFontFamily(i) else { continue };
                let Some(name) = localized_family_name(&family) else { continue };
                if name.is_empty() || name.starts_with('.') {
                    continue;
                }
                let mut monospace = false;
                let mut weights = Vec::new();
                for j in 0..family.GetFontCount() {
                    let Ok(font) = family.GetFont(j) else { continue };
                    if font.GetSimulations() != DWRITE_FONT_SIMULATIONS_NONE {
                        continue;
                    }
                    monospace |= font.IsMonospacedFont().as_bool();
                    weights.push(super::installed::clamp_weight(font.GetWeight().0 as f32));
                }
                // Variable fonts: collect each face's `wght` axis range from the family's font set
                // (Windows 10 1703+) without opening font files.
                if let Ok(family2) = family.cast::<IDWriteFontFamily2>()
                    && let Ok(set) = family2.GetFontSet()
                {
                    collect_weight_axes(&set, &mut weights);
                }
                if !weights.is_empty() {
                    out.push(super::installed::RawFamily { name, monospace, weights });
                }
            }
        }
        out
    })
}

/// Reads the preferred family name (`en-US` when present, else index 0) from `family`.
unsafe fn localized_family_name(family: &IDWriteFontFamily1) -> Option<String> {
    // SAFETY: `family` is a live `IDWriteFontFamily1`; the returned strings are read only.
    unsafe {
        let names = family.GetFamilyNames().ok()?;
        if names.GetCount() == 0 {
            return None;
        }
        let (mut index, mut exists) = (0u32, BOOL(0));
        let index = if names.FindLocaleName(&HSTRING::from("en-US"), &mut index, &mut exists).is_ok() && exists.as_bool() {
            index
        } else {
            0
        };
        let len = names.GetStringLength(index).ok()? as usize;
        let mut buf = vec![0u16; len + 1];
        names.GetString(index, &mut buf).ok()?;
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

/// Appends hundred-step weights for any variable `wght` axis in `set`, querying each face
/// individually so static weights in the same family are never merged into a fake range.
unsafe fn collect_weight_axes(set: &IDWriteFontSet1, weights: &mut Vec<u16>) {
    // SAFETY: `set` is a live `IDWriteFontSet1`; axis buffers are sized from DirectWrite's count.
    unsafe {
        let mut ranges = Vec::new();
        for index in 0..set.GetFontCount() {
            let mut actual = 0u32;
            set.GetFontAxisRanges(index, &mut [], &mut actual).ok();
            if actual == 0 || actual > 64 {
                continue;
            }
            ranges.resize(actual as usize, DWRITE_FONT_AXIS_RANGE::default());
            if set.GetFontAxisRanges(index, &mut ranges, &mut actual).is_err() {
                continue;
            }
            for range in &ranges[..actual.min(ranges.len() as u32) as usize] {
                if range.axisTag == DWRITE_FONT_AXIS_TAG_WEIGHT && range.maxValue > range.minValue {
                    super::installed::push_weight_range(weights, range.minValue, range.maxValue);
                }
            }
        }
    }
}

/// The files of the fonts Windows falls back to for `chars` in `locale` (a BCP 47 tag; the
/// user's locale when None), each file once: usually one per script. Chars no installed font
/// covers add nothing.
pub(super) fn fallback_files(chars: &[char], locale: Option<&str>) -> Vec<PathBuf> {
    mapped_files(chars, locale, false)
}

/// [`fallback_files`], each with every other face of its family: a script's fallback then
/// draws a medium or bold label in the family's own Semibold or Bold (Segoe UI's for Arabic and
/// Hebrew) rather than the Regular face, faked bold.
pub(super) fn fallback_family_files(chars: &[char], locale: Option<&str>) -> Vec<PathBuf> {
    mapped_files(chars, locale, true)
}

fn mapped_files(chars: &[char], locale: Option<&str>, whole_family: bool) -> Vec<PathBuf> {
    DW.with(|dw| {
        let Some(dw) = dw else { return Vec::new() };
        // Encode straight to UTF-16 without an intermediate `String`.
        let mut text: Vec<u16> = Vec::with_capacity(chars.len());
        let mut unit = [0u16; 2];
        for &c in chars {
            text.extend_from_slice(c.encode_utf16(&mut unit));
        }
        let (mut out, had_unmapped) = mapped_files_for_locale(dw, &text, locale_name(locale), whole_family);
        if !out.is_empty() && !had_unmapped {
            return out;
        }
        for retry in super::script_fallbacks::fallback_retry_locales(chars, locale) {
            let (retry_files, retry_unmapped) =
                mapped_files_for_locale(dw, &text, locale_name(Some(retry)), whole_family);
            for path in retry_files {
                if !out.contains(&path) {
                    out.push(path);
                }
            }
            if !out.is_empty() && !retry_unmapped {
                break;
            }
        }
        out
    })
}

fn mapped_files_for_locale(
    dw: &DirectWrite,
    text: &[u16],
    locale: Vec<u16>,
    whole_family: bool,
) -> (Vec<PathBuf>, bool) {
    let len = text.len() as u32;
    let source: IDWriteTextAnalysisSource = Source { text: text.to_vec(), len, locale }.into();
    let mut out: Vec<PathBuf> = Vec::new();
    let mut had_unmapped = false;
    let mut at = 0;
    while at < len {
        let (mut mapped, mut font, mut scale) = (0u32, None, 0f32);
        // SAFETY: `source` lives across the call; the mapped font is read for its file only.
        // A regular face: the file is what's loaded, and its family brings its own weights.
        let ok = unsafe {
            dw.fallback.MapCharacters(
                &source,
                at,
                len - at,
                None::<&IDWriteFontCollection>,
                PCWSTR::null(),
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                &mut mapped,
                &mut font,
                &mut scale,
            )
        };
        if ok.is_err() || mapped == 0 {
            had_unmapped = true;
            break;
        }
        // SAFETY: as above.
        let path = font
            .as_ref()
            .and_then(|f| f.cast::<IDWriteFont3>().ok())
            .and_then(|f| unsafe { f.GetFontFaceReference() }.ok())
            .and_then(|r| unsafe { path_of(&r) });
        if let Some(path) = path {
            if !out.contains(&path) {
                out.push(path);
            }
        } else {
            had_unmapped = true;
        }
        // SAFETY: the mapped font's family and its localized name / face references, read only.
        let family = font
            .and_then(|f| unsafe { f.GetFontFamily() }.ok())
            .and_then(|f| f.cast::<IDWriteFontFamily1>().ok());
        // Preserve DirectWrite's `scale` out-parameter for undersized system fallback fonts
        // (e.g. `Microsoft Himalaya` for Tibetan) so shaping renders them at full optical size.
        if let Some(effective_scale) = crate::fonts::optical_scale::sanitize_scale(scale)
            && let Some(ref fam) = family
            // SAFETY: `fam` is a valid `IDWriteFontFamily1` returned by DirectWrite.
            && let Some(name) = unsafe { localized_family_name(fam) }
        {
            crate::fonts::optical_scale::record_family_scale(&name, effective_scale);
        }
        if whole_family && let Some(family) = family {
            // SAFETY: `family` is a valid `IDWriteFontFamily1` returned by DirectWrite.
            for i in 0..unsafe { family.GetFontCount() } {
                // SAFETY: `i` is below `family.GetFontCount()`, and `path_of` reads only the
                // reference key owned by `r`'s font file.
                if let Some(path) = unsafe { family.GetFontFaceReference(i) }.ok().and_then(|r| unsafe { path_of(&r) })
                    && !out.contains(&path)
                {
                    out.push(path);
                }
            }
        }
        at += mapped;
    }
    (out, had_unmapped)
}

/// The local file behind a face; None for a font that isn't a file on this machine.
unsafe fn path_of(face: &IDWriteFontFaceReference) -> Option<PathBuf> {
    // SAFETY: the reference key belongs to `file` and is read while it lives.
    unsafe {
        let file = face.GetFontFile().ok()?;
        let (mut key, mut size) = (std::ptr::null_mut(), 0u32);
        file.GetReferenceKey(&mut key, &mut size).ok()?;
        let loader: IDWriteLocalFontFileLoader = file.GetLoader().ok()?.cast().ok()?;
        let len = loader.GetFilePathLengthFromKey(key, size).ok()? as usize;
        let mut path = vec![0u16; len + 1];
        loader.GetFilePathFromKey(key, size, &mut path).ok()?;
        Some(std::ffi::OsString::from_wide(&path[..len]).into())
    }
}

/// `locale` NUL-terminated, or the user's locale. Bare `"zh"` maps to `"zh-CN"` so
/// DirectWrite's built-in fallback table picks Simplified Chinese (Microsoft YaHei) rather than
/// falling through to the default CJK face (Yu Gothic).
fn locale_name(locale: Option<&str>) -> Vec<u16> {
    if let Some(tag) = locale {
        if tag.is_empty() {
            return vec![0];
        }
        let tag = if tag.eq_ignore_ascii_case("zh") { "zh-CN" } else { tag };
        return tag.encode_utf16().chain([0]).collect();
    }
    let mut buf = [0u16; 85];
    // SAFETY: a buffer of LOCALE_NAME_MAX_LENGTH characters.
    let n = unsafe { windows::Win32::Globalization::GetUserDefaultLocaleName(&mut buf) };
    if n <= 0 {
        return "en-US".encode_utf16().chain([0]).collect();
    }
    buf[..n as usize].to_vec()
}

/// The text `MapCharacters` reads: one left-to-right run in one locale.
#[implement(IDWriteTextAnalysisSource)]
struct Source {
    text: Vec<u16>,
    len: u32,
    locale: Vec<u16>,
}

impl IDWriteTextAnalysisSource_Impl for Source_Impl {
    fn GetTextAtPosition(&self, at: u32, text: *mut *mut u16, len: *mut u32) -> windows::core::Result<()> {
        // SAFETY: DirectWrite's out parameters; the text lives as long as the source.
        unsafe {
            if at >= self.len {
                *text = std::ptr::null_mut();
                *len = 0;
            } else {
                *text = self.text.as_ptr().add(at as usize).cast_mut();
                *len = self.len - at;
            }
        }
        Ok(())
    }

    fn GetTextBeforePosition(&self, at: u32, text: *mut *mut u16, len: *mut u32) -> windows::core::Result<()> {
        // SAFETY: as above.
        unsafe {
            if at == 0 || at > self.len {
                *text = std::ptr::null_mut();
                *len = 0;
            } else {
                *text = self.text.as_ptr().cast_mut();
                *len = at;
            }
        }
        Ok(())
    }

    fn GetParagraphReadingDirection(&self) -> DWRITE_READING_DIRECTION {
        DWRITE_READING_DIRECTION_LEFT_TO_RIGHT
    }

    fn GetLocaleName(&self, at: u32, len: *mut u32, locale: *mut *mut u16) -> windows::core::Result<()> {
        // SAFETY: as above; the locale lives as long as the source.
        unsafe {
            *len = self.len.saturating_sub(at);
            *locale = self.locale.as_ptr().cast_mut();
        }
        Ok(())
    }

    fn GetNumberSubstitution(&self, at: u32, len: *mut u32, substitution: windows::core::OutRef<IDWriteNumberSubstitution>) -> windows::core::Result<()> {
        // SAFETY: as above.
        unsafe { *len = self.len.saturating_sub(at) };
        substitution.write(None)
    }
}
#[cfg(test)]
mod tests {
    use parley::PositionedLayoutItem;
    use parley::fontique::Language;
    use rune_core::tok::{Family, TextStyle};
    use windows::core::{BOOL, HSTRING};

    use super::{
        DW, default_face, default_face_path_and_index, fallback_family_files, family_files,
        locale_name,
    };
    use crate::TextSystem;

    #[test]
    fn empty_locale_tag_encodes_invariant_nul_without_user_default() {
        assert_eq!(locale_name(Some("")), vec![0u16]);
    }

    #[test]
    fn pa_arab_pk_resolves_local_arabic_font_with_zero_tofu() {
        let files = fallback_family_files(&['گ', 'ھ', 'ر', 'ں'], Some("pa-Arab-PK"));
        assert!(!files.is_empty(), "pa-Arab-PK must fall back to a local Arabic font on Windows");

        let mut ts = TextSystem::new_local(&[], ("Inter", "Inter"));
        ts.set_language(Language::parse("pa-Arab-PK").ok());
        let sample = "گھر سیشن لبھو نواں";
        let layout = ts.layout_rich(sample, &[], TextStyle::new(13.0, 400.0), 1.5, None);
        let mut count = 0usize;
        for line in layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                for g in gr.glyphs() {
                    assert_ne!(g.id, 0, "unexpected .notdef (tofu) in Shahmukhi Punjabi {sample:?}");
                    count += 1;
                }
            }
        }
        assert!(count > 0, "expected shaped Punjabi glyphs");
    }

    #[test]
    fn tibetan_dz_resolves_fallback_and_preserves_map_characters_scale() {
        let files = fallback_family_files(&['\u{0F40}', '\u{0F56}'], Some("dz"));
        assert!(!files.is_empty(), "dz Tibetan must resolve a local fallback font on Windows");
        assert!(
            files.iter().any(|p| p.to_string_lossy().to_ascii_lowercase().contains("himalaya")),
            "expected Microsoft Himalaya for Windows dz Tibetan fallback, got {files:?}"
        );
        let factor = crate::fonts::optical_scale::scale_for_family("Microsoft Himalaya")
            .expect("Microsoft Himalaya fallback must record DirectWrite MapCharacters scale");
        assert!(
            factor > 1.0,
            "expected Microsoft Himalaya MapCharacters scale > 1.0, got {factor}"
        );

        let mut ts = TextSystem::new_local(&[], ("Inter", "Inter"));
        ts.set_language(Language::parse("dz").ok());
        let sample = "Latin \u{0F40}\u{0F56}\u{0F7C}\u{0F51}";
        let base_pt = 13.0;
        let dpi_scale = 1.5;
        let layout = ts.layout_rich(sample, &[], TextStyle::new(base_pt, 400.0), dpi_scale, None);
        let mut saw_tibetan = false;
        for line in layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                let run = gr.run();
                if sample[run.text_range()].contains('\u{0F40}') {
                    saw_tibetan = true;
                    assert!(
                        (run.font_size() - base_pt * dpi_scale * factor).abs() < 0.05,
                        "expected Tibetan fallback run to apply recorded {factor}x scale: got {}",
                        run.font_size()
                    );
                }
            }
        }
        assert!(saw_tibetan, "expected shaped Tibetan fallback run");

        // Explicitly choosing Microsoft Himalaya must NOT apply the fallback optical scale.
        let tibetan = "\u{0F40}\u{0F56}\u{0F7C}\u{0F51}";
        let explicit_style = TextStyle::new(base_pt, 400.0)
            .family(rune_core::tok::Family::Named("Microsoft Himalaya"));
        let explicit_layout = ts.layout_rich(tibetan, &[], explicit_style, dpi_scale, None);
        let mut saw_explicit = false;
        for line in explicit_layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                let run = gr.run();
                if tibetan[run.text_range()].contains('\u{0F40}') {
                    saw_explicit = true;
                    assert!(
                        (run.font_size() - base_pt * dpi_scale).abs() < 0.05,
                        "explicit Microsoft Himalaya run must stay unscaled: got {}",
                        run.font_size()
                    );
                }
            }
        }
        assert!(saw_explicit, "expected shaped explicit Microsoft Himalaya run");
    }

    fn windows_font_installed(file: &str) -> bool {
        let windir =
            std::env::var_os("WINDIR").unwrap_or_else(|| std::ffi::OsString::from("C:\\Windows"));
        std::path::PathBuf::from(windir).join("Fonts").join(file).is_file()
    }

    fn assert_typographic_family_resolves_and_shapes(
        family_name: &'static str,
        expected_file_fragment: &str,
        expected_weights: &[u16],
    ) {
        let families = crate::installed_families();
        let entry = families
            .iter()
            .find(|f| f.name().eq_ignore_ascii_case(family_name))
            .unwrap_or_else(|| {
                panic!("installed_families() must include typographic family {family_name:?}")
            });
        for &w in expected_weights {
            assert!(
                entry.weights().contains(&w),
                "expected {family_name:?} to report variable weight {w}, got {:?}",
                entry.weights()
            );
        }

        let files = family_files(&[family_name]);
        assert!(!files.is_empty(), "family_files(&[{family_name:?}]) must resolve local paths");
        assert!(
            files.iter().any(|p| p.to_string_lossy().to_ascii_lowercase().contains(expected_file_fragment)),
            "expected {family_name:?} files to include {expected_file_fragment:?}, got {files:?}"
        );

        assert!(default_face(family_name).is_some(), "default_face({family_name:?}) must resolve");
        let (face_path, _) = default_face_path_and_index(family_name)
            .unwrap_or_else(|| panic!("default_face_path_and_index({family_name:?}) must resolve"));
        assert!(
            face_path.to_string_lossy().to_ascii_lowercase().contains(expected_file_fragment),
            "expected {family_name:?} default face path to include {expected_file_fragment:?}, got {face_path:?}"
        );

        let mut ts = TextSystem::new_local(&[], ("Inter", "Inter"));
        let sample = "Hello typographic variable font 0123";
        let style = TextStyle::new(14.0, 400.0).family(Family::Named(family_name));
        let layout = ts.layout_rich(sample, &[], style, 1.0, None);
        let mut shaped_glyphs = 0usize;
        for line in layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                let font = gr.run().font();
                let resolved_family = skrifa::FontRef::from_index(font.data.as_ref(), font.index)
                    .ok()
                    .and_then(|f| {
                        use skrifa::MetadataProvider;
                        f.localized_strings(skrifa::string::StringId::TYPOGRAPHIC_FAMILY_NAME)
                            .english_or_first()
                            .or_else(|| {
                                f.localized_strings(skrifa::string::StringId::FAMILY_NAME)
                                    .english_or_first()
                            })
                            .map(|n| n.to_string())
                    })
                    .unwrap_or_default();
                assert!(
                    resolved_family.eq_ignore_ascii_case(family_name),
                    "Family::Named({family_name:?}) must shape without fallback, got {resolved_family:?}"
                );
                for g in gr.glyphs() {
                    assert_ne!(g.id, 0, "unexpected .notdef glyph while shaping {family_name:?}");
                    shaped_glyphs += 1;
                }
            }
        }
        assert!(shaped_glyphs > 0, "expected shaped glyphs for {family_name:?}");
    }

    #[test]
    fn typographic_variable_families_enumerate_resolve_and_shape() {
        if windows_font_installed("SegUIVar.ttf") {
            assert_typographic_family_resolves_and_shapes(
                "Segoe UI Variable",
                "seguivar",
                &[300, 400, 500, 600, 700],
            );
        }
        if windows_font_installed("SitkaVF.ttf") {
            assert_typographic_family_resolves_and_shapes(
                "Sitka",
                "sitkavf",
                &[400, 500, 600, 700],
            );
        }
    }

    fn assert_wss_only_subfamily_falls_back(wss_name: &str, expected_file_fragment: &str) {
        DW.with(|dw| {
            let dw = dw.as_ref().expect("DirectWrite must initialize on Windows");
            if let Some(ref typographic) = dw.typographic {
                let (mut index, mut exists) = (0u32, BOOL(0));
                // SAFETY: `typographic` is a live thread-local `IDWriteFontCollection1`;
                // `FindFamilyName` reads immutable system font metadata only.
                let ok = unsafe {
                    typographic.FindFamilyName(&HSTRING::from(wss_name), &mut index, &mut exists)
                };
                assert!(
                    ok.is_err() || !exists.as_bool(),
                    "expected {wss_name:?} to be absent from the typographic collection"
                );
            }
        });

        let files = family_files(&[wss_name]);
        assert!(!files.is_empty(), "legacy WSS sub-family {wss_name:?} must resolve files");
        assert!(
            files.iter().any(|p| p.to_string_lossy().to_ascii_lowercase().contains(expected_file_fragment)),
            "expected {expected_file_fragment:?} for {wss_name:?} via WSS fallback, got {files:?}"
        );
        assert!(
            default_face(wss_name).is_some(),
            "default_face({wss_name:?}) must resolve via WSS fallback"
        );
        let (path, _) = default_face_path_and_index(wss_name)
            .unwrap_or_else(|| panic!("default_face_path_and_index({wss_name:?}) must resolve"));
        assert!(
            path.to_string_lossy().to_ascii_lowercase().contains(expected_file_fragment),
            "expected {expected_file_fragment:?} default face for {wss_name:?}, got {path:?}"
        );
    }

    #[test]
    fn legacy_wss_subfamily_resolves_via_wss_fallback() {
        if windows_font_installed("SegUIVar.ttf") {
            assert_wss_only_subfamily_falls_back("Segoe UI Variable Display", "seguivar");
        }
        if windows_font_installed("SitkaVF.ttf") {
            assert_wss_only_subfamily_falls_back("Sitka Banner", "sitkavf");
        }
    }
}
