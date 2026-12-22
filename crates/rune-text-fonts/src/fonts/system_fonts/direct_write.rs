//! Windows: system font files found through DirectWrite, so the Fonts folder is never listed and
//! no font file is opened until a text needs it. A family's files come by name from the system
//! font collection (the font cache service already knows every installed face), and a text the
//! app's fonts lack goes to Windows' own fallback (`IDWriteFontFallback::MapCharacters`, what
//! Edge and Notepad fall back with), which names the one font that covers it.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use rune_core::com::{
    ComInterface, ComPtr, ComServer, Guid, HResult, base_from_slot, ffi_guard_or,
    iunknown_vtbl_for_slot,
};
use rune_win32::core::BOOL;

use rune_core::dwrite_com::*;

const IID_IAGILE_OBJECT: Guid = Guid::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);

/// The factory's system collections and fallback, made the first time a text needs a system font.
pub struct DirectWrite {
    /// Typographic family collection (`IDWriteFactory6`, Windows 10 1803+), unifying multi-axis
    /// variable and optical-size families such as `"Segoe UI Variable"` and `"Sitka"`.
    pub typographic: Option<ComPtr<IDWriteFontCollection1>>,
    /// Legacy Weight-Stretch-Style (WSS) collection (`IDWriteFactory3`), kept as fallback for
    /// pre-1803 Windows 10 and legacy WSS optical-size sub-family names such as
    /// `"Segoe UI Variable Display"` and `"Sitka Banner"`.
    wss: ComPtr<IDWriteFontCollection1>,
    fallback: ComPtr<IDWriteFontFallback>,
}

thread_local! {
    pub static DW: Option<DirectWrite> = make();
    // `None` = uninitialized or rested, `Some(None)` = unavailable, `Some(Some(dw))` = live.
    static DW_SLOT: RefCell<Option<Option<DirectWrite>>> = const { RefCell::new(None) };
}

fn with_dw<R>(f: impl FnOnce(Option<&DirectWrite>) -> R) -> R {
    DW_SLOT.with(|cell| {
        if cell.borrow().is_none() {
            let built = make();
            *cell.borrow_mut() = Some(built);
        }
        let slot = cell.borrow();
        f(slot.as_ref().and_then(Option::as_ref))
    })
}

/// Releases this thread's cached DirectWrite collections and fallback table outside the borrow;
/// the next lookup lazily recreates them.
pub fn rest() {
    let Ok(dropped) = DW_SLOT.try_with(|cell| {
        cell.try_borrow_mut().ok().and_then(|mut slot| {
            if matches!(*slot, Some(Some(_))) { slot.take().flatten() } else { None }
        })
    }) else {
        return;
    };
    drop(dropped);
}

fn make() -> Option<DirectWrite> {
    let factory = create_factory::<IDWriteFactory3>(DWRITE_FACTORY_TYPE_SHARED)?;
    let mut raw_wss = ptr::null_mut();
    // SAFETY: `factory` is a live shared `IDWriteFactory3` used on this thread only.
    let hr_wss = unsafe { (factory.vtbl().GetSystemFontCollection)(factory.as_raw(), 0, &mut raw_wss, 0) };
    // SAFETY: `GetSystemFontCollection` succeeded and transferred one owned reference.
    let wss = hr_wss.is_ok().then(|| unsafe { ComPtr::<IDWriteFontCollection1>::from_raw(raw_wss) }).flatten()?;
    let typographic = factory
        .query_interface::<IDWriteFactory6>()
        .ok()
        .and_then(|f6| {
            let mut raw_c2 = ptr::null_mut();
            // SAFETY: `f6` is a live `IDWriteFactory6` queried from the shared factory on this
            // thread; the returned typographic collection stays on this thread only.
            let hr = unsafe {
                (f6.vtbl().GetSystemFontCollection)(
                    f6.as_raw(),
                    0,
                    DWRITE_FONT_FAMILY_MODEL_TYPOGRAPHIC,
                    &mut raw_c2,
                )
            };
            // SAFETY: `GetSystemFontCollection` succeeded and transferred one owned reference.
            hr.is_ok().then(|| unsafe { ComPtr::<IDWriteFontCollection2>::from_raw(raw_c2) }).flatten()
        })
        .and_then(|c2| c2.query_interface::<IDWriteFontCollection1>().ok());
    let mut raw_fb = ptr::null_mut();
    // SAFETY: `factory` inherits `IDWriteFactory2` and stays live on this thread.
    let hr_fb = unsafe { (factory.vtbl().base.GetSystemFontFallback)(factory.as_raw(), &mut raw_fb) };
    // SAFETY: `GetSystemFontFallback` succeeded and transferred one owned reference.
    let fallback = hr_fb.is_ok().then(|| unsafe { ComPtr::<IDWriteFontFallback>::from_raw(raw_fb) }).flatten()?;
    Some(DirectWrite { typographic, wss, fallback })
}

/// Maps the user locale's single primary upright CJK font file (`zh`/`ja`/`ko`) in the
/// background via [`super::blobs::load_blob`] without initializing DirectWrite's system font
/// collection. Does nothing (and spawns no thread) for non-CJK locales or after the first call.
pub fn prewarm() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let wide = locale_name(None);
    let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    let tag = String::from_utf16_lossy(&wide[..len]);
    let Some(files) = super::windows_fast_path::primary_files_for_locale(Some(&tag)) else {
        return;
    };
    if std::thread::Builder::new()
        .name("rune-font-prewarm".into())
        .spawn(move || {
            if !super::system_fonts_enabled() {
                return;
            }
            let dir = super::windows_fast_path::fonts_dir();
            for &name in files {
                if super::blobs::load_blob(&dir.join(name)).is_some() {
                    break;
                }
            }
        })
        .is_err()
    {
        STARTED.store(false, Ordering::Release);
    }
}

/// Non-blocking cache-only lookup (DirectWrite resolves on demand).
pub fn try_cached_family_files(names: &[&str]) -> Option<Vec<PathBuf>> {
    names.is_empty().then(Vec::new)
}

/// Non-blocking cache-only lookup (DirectWrite resolves on demand).
pub fn try_cached_fallback_family_files(chars: &[char], _: Option<&str>) -> Option<Vec<PathBuf>> {
    chars.is_empty().then(Vec::new)
}

/// Single primary regular upright font file for the first installed family in `names` (used by
/// `ui-monospace` so Frame 1 maps one primary monospace face instead of up to 12 fallback files).
pub fn primary_mono_file(names: &[&str]) -> Option<PathBuf> {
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
unsafe fn get_font_family(
    collection: &ComPtr<IDWriteFontCollection1>,
    index: u32,
) -> Option<ComPtr<IDWriteFontFamily1>> {
    let mut raw = ptr::null_mut();
    // SAFETY: caller guarantees `collection` is a live `IDWriteFontCollection1`.
    let hr = unsafe { (collection.vtbl().GetFontFamily)(collection.as_raw(), index, &mut raw) };
    // SAFETY: `GetFontFamily` succeeded and transferred one owned reference.
    hr.is_ok().then(|| unsafe { ComPtr::<IDWriteFontFamily1>::from_raw(raw) }).flatten()
}

unsafe fn get_family_font(
    family: &ComPtr<IDWriteFontFamily1>,
    index: u32,
) -> Option<ComPtr<IDWriteFont3>> {
    let mut raw = ptr::null_mut();
    // SAFETY: caller guarantees `family` is a live `IDWriteFontFamily1`.
    let hr = unsafe { (family.vtbl().GetFont)(family.as_raw(), index, &mut raw) };
    // SAFETY: `GetFont` succeeded and transferred one owned reference.
    hr.is_ok().then(|| unsafe { ComPtr::<IDWriteFont3>::from_raw(raw) }).flatten()
}

unsafe fn get_family_face_ref(
    family: &ComPtr<IDWriteFontFamily1>,
    index: u32,
) -> Option<ComPtr<IDWriteFontFaceReference>> {
    let mut raw = ptr::null_mut();
    // SAFETY: caller guarantees `family` is a live `IDWriteFontFamily1`.
    let hr = unsafe { (family.vtbl().GetFontFaceReference)(family.as_raw(), index, &mut raw) };
    // SAFETY: `GetFontFaceReference` succeeded and transferred one owned reference.
    hr.is_ok().then(|| unsafe { ComPtr::<IDWriteFontFaceReference>::from_raw(raw) }).flatten()
}

unsafe fn get_font_face_ref(font: &ComPtr<IDWriteFont3>) -> Option<ComPtr<IDWriteFontFaceReference>> {
    let mut raw = ptr::null_mut();
    // SAFETY: caller guarantees `font` is a live `IDWriteFont3`.
    let hr = unsafe { (font.vtbl().GetFontFaceReference)(font.as_raw(), &mut raw) };
    // SAFETY: `GetFontFaceReference` succeeded and transferred one owned reference.
    hr.is_ok().then(|| unsafe { ComPtr::<IDWriteFontFaceReference>::from_raw(raw) }).flatten()
}

unsafe fn find_family(dw: &DirectWrite, name: &[u16]) -> Option<ComPtr<IDWriteFontFamily1>> {
    for collection in [dw.typographic.as_ref(), Some(&dw.wss)].into_iter().flatten() {
        let (mut index, mut exists) = (0u32, 0 as BOOL);
        // SAFETY: `collection` is a live thread-local `IDWriteFontCollection1`; `name` is
        // NUL-terminated UTF-16 and `FindFamilyName` reads immutable metadata only.
        unsafe {
            if (collection.vtbl().base.FindFamilyName)(
                collection.as_raw(),
                name.as_ptr(),
                &mut index,
                &mut exists,
            )
            .is_ok()
                && exists != 0
                && let Some(family) = get_font_family(collection, index)
            {
                return Some(family);
            }
        }
    }
    None
}

/// The files of the installed families `names` (any of their names, case aside), in order, each
/// file once. Nothing is opened: the paths come from the font cache.
pub fn family_files(names: &[&str]) -> Vec<PathBuf> {
    with_dw(|dw| {
        let Some(dw) = dw else { return Vec::new() };
        let mut out: Vec<PathBuf> = Vec::new();
        for name in names {
            let query = to_wide(name);
            // SAFETY: `dw`'s collections are live on this thread; family face references are read only.
            unsafe {
                let Some(family) = find_family(dw, &query) else { continue };
                let count = (family.vtbl().base.base.GetFontCount)(family.as_raw());
                for i in 0..count {
                    if let Some(path) = get_family_face_ref(&family, i).and_then(|r| path_of(&r))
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

pub fn default_face_path_and_index(name: &str) -> Option<(PathBuf, u32)> {
    with_dw(|dw| {
        let dw = dw?;
        let query = to_wide(name);
        // SAFETY: `dw`'s collections are live thread-local `IDWriteFontCollection1`s; all calls
        // read immutable system font metadata without retaining raw pointers beyond the call.
        unsafe {
            let family = find_family(dw, &query)?;
            let font = pick_default_font(&family)?;
            let face_ref = get_font_face_ref(&font)?;
            let path = path_of(&face_ref)?;
            Some((path, (face_ref.vtbl().GetFontFaceIndex)(face_ref.as_raw())))
        }
    })
}

/// The default (regular upright, or first available) local face `(path, index)` of `name` in
/// DirectWrite's system font collection, read from Windows' font cache without opening font files.
pub fn default_face(name: &str) -> Option<super::installed::FamilyFace> {
    let (path, index) = default_face_path_and_index(name)?;
    Some(super::installed::FamilyFace::from_path(path, index))
}

/// Picks the family's regular upright normal-stretch face, preferring non-simulated faces over
/// DirectWrite-synthesized bold/oblique faces, and falling back to the matched or first face.
unsafe fn pick_default_font(family: &ComPtr<IDWriteFontFamily1>) -> Option<ComPtr<IDWriteFont3>> {
    // SAFETY: `family` is a live `IDWriteFontFamily1`; queried strictly within `GetFontCount()`.
    unsafe {
        let mut raw_matched = ptr::null_mut();
        let hr = (family.vtbl().base.GetFirstMatchingFont)(
            family.as_raw(),
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            &mut raw_matched,
        );
        let matched = hr
            .is_ok()
            .then(|| ComPtr::<IDWriteFont>::from_raw(raw_matched))
            .flatten()
            .and_then(|f| f.query_interface::<IDWriteFont3>().ok());
        if let Some(ref font) = matched
            && (font.vtbl().base.base.base.GetSimulations)(font.as_raw()) == DWRITE_FONT_SIMULATIONS_NONE
        {
            return matched;
        }
        let count = (family.vtbl().base.base.GetFontCount)(family.as_raw());
        let mut best: Option<((u8, u32, u32), ComPtr<IDWriteFont3>)> = None;
        for i in 0..count {
            let Some(font) = get_family_font(family, i) else { continue };
            let f_vtbl = &font.vtbl().base.base.base;
            if (f_vtbl.GetSimulations)(font.as_raw()) != DWRITE_FONT_SIMULATIONS_NONE {
                continue;
            }
            let style_rank = match (f_vtbl.GetStyle)(font.as_raw()) {
                DWRITE_FONT_STYLE_NORMAL => 0u8,
                DWRITE_FONT_STYLE_OBLIQUE => 1,
                _ => 2,
            };
            let stretch_dist = (f_vtbl.GetStretch)(font.as_raw()).abs_diff(DWRITE_FONT_STRETCH_NORMAL);
            let weight_dist = (f_vtbl.GetWeight)(font.as_raw()).abs_diff(DWRITE_FONT_WEIGHT_NORMAL);
            let rank = (style_rank, stretch_dist, weight_dist);
            if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
                best = Some((rank, font));
            }
        }
        best.map(|(_, font)| font)
            .or(matched)
            .or_else(|| (count > 0).then(|| get_family_font(family, 0)).flatten())
    }
}

/// Every installed font family in DirectWrite's system font collection, read from Windows' font
/// cache without listing the Fonts folder or opening font files.
pub fn installed_families() -> Vec<super::installed::RawFamily> {
    with_dw(|dw| {
        let Some(dw) = dw else { return Vec::new() };
        let collection = dw.typographic.as_ref().unwrap_or(&dw.wss);
        let mut out = Vec::new();
        // SAFETY: `collection` is a live `IDWriteFontCollection1` queried for read-only metadata.
        unsafe {
            let count = (collection.vtbl().base.GetFontFamilyCount)(collection.as_raw());
            for i in 0..count {
                let Some(family) = get_font_family(collection, i) else { continue };
                let Some(name) = localized_family_name(&family) else { continue };
                if name.is_empty() || name.starts_with('.') {
                    continue;
                }
                let mut monospace = false;
                let mut weights = Vec::new();
                let font_count = (family.vtbl().base.base.GetFontCount)(family.as_raw());
                for j in 0..font_count {
                    let Some(font) = get_family_font(&family, j) else { continue };
                    let f1_vtbl = &font.vtbl().base.base;
                    if (f1_vtbl.base.GetSimulations)(font.as_raw()) != DWRITE_FONT_SIMULATIONS_NONE {
                        continue;
                    }
                    monospace |= (f1_vtbl.IsMonospacedFont)(font.as_raw()) != 0;
                    weights.push(super::installed::clamp_weight(
                        (f1_vtbl.base.GetWeight)(font.as_raw()) as f32,
                    ));
                }
                // Variable fonts: collect each face's `wght` axis range from the family's font set
                // (Windows 10 1703+) without opening font files.
                if let Ok(family2) = family.query_interface::<IDWriteFontFamily2>() {
                    let mut raw_set = ptr::null_mut();
                    if (family2.vtbl().GetFontSet)(family2.as_raw(), &mut raw_set).is_ok()
                        && let Some(set) = ComPtr::<IDWriteFontSet1>::from_raw(raw_set)
                    {
                        collect_weight_axes(&set, &mut weights);
                    }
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
unsafe fn localized_family_name(family: &ComPtr<IDWriteFontFamily1>) -> Option<String> {
    // SAFETY: `family` is a live `IDWriteFontFamily1`; the returned strings are read only.
    unsafe {
        let mut raw_names = ptr::null_mut();
        if (family.vtbl().base.GetFamilyNames)(family.as_raw(), &mut raw_names).is_err() {
            return None;
        }
        let names = ComPtr::<IDWriteLocalizedStrings>::from_raw(raw_names)?;
        if (names.vtbl().GetCount)(names.as_raw()) == 0 {
            return None;
        }
        const EN_US: [u16; 6] = [b'e' as u16, b'n' as u16, b'-' as u16, b'U' as u16, b'S' as u16, 0];
        let (mut index, mut exists) = (0u32, 0 as BOOL);
        let index = if (names.vtbl().FindLocaleName)(
            names.as_raw(),
            EN_US.as_ptr(),
            &mut index,
            &mut exists,
        )
        .is_ok()
            && exists != 0
        {
            index
        } else {
            0
        };
        let mut len = 0u32;
        if (names.vtbl().GetStringLength)(names.as_raw(), index, &mut len).is_err() {
            return None;
        }
        let len = len as usize;
        let mut buf = vec![0u16; len + 1];
        if (names.vtbl().GetString)(names.as_raw(), index, buf.as_mut_ptr(), buf.len() as u32).is_err() {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

/// Appends hundred-step weights for any variable `wght` axis in `set`, querying each face
/// individually so static weights in the same family are never merged into a fake range.
unsafe fn collect_weight_axes(set: &ComPtr<IDWriteFontSet1>, weights: &mut Vec<u16>) {
    // SAFETY: `set` is a live `IDWriteFontSet1`; axis buffers are sized from DirectWrite's count.
    unsafe {
        let mut ranges = Vec::new();
        let count = (set.vtbl().base.GetFontCount)(set.as_raw());
        for index in 0..count {
            let mut actual = 0u32;
            let _hr = (set.vtbl().GetFontAxisRanges)(set.as_raw(), index, ranges.as_mut_ptr(), 0, &mut actual);
            if actual == 0 || actual > 64 {
                continue;
            }
            ranges.resize(actual as usize, DWRITE_FONT_AXIS_RANGE::default());
            if (set.vtbl().GetFontAxisRanges)(
                set.as_raw(),
                index,
                ranges.as_mut_ptr(),
                ranges.len() as u32,
                &mut actual,
            )
            .is_err()
            {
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
pub fn fallback_files(chars: &[char], locale: Option<&str>) -> Vec<PathBuf> {
    mapped_files(chars, locale, false)
}

/// [`fallback_files`], each with every other face of its family: a script's fallback then
/// draws a medium or bold label in the family's own Semibold or Bold (Segoe UI's for Arabic and
/// Hebrew) rather than the Regular face, faked bold.
pub fn fallback_family_files(chars: &[char], locale: Option<&str>) -> Vec<PathBuf> {
    mapped_files(chars, locale, true)
}

fn mapped_files(chars: &[char], locale: Option<&str>, whole_family: bool) -> Vec<PathBuf> {
    with_dw(|dw| {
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
    let source = SourceCom::create(text.to_vec(), len, locale);
    let mut out: Vec<PathBuf> = Vec::new();
    let mut had_unmapped = false;
    let mut at = 0;
    while at < len {
        let (mut mapped, mut raw_font, mut scale) = (0u32, ptr::null_mut(), 0f32);
        // SAFETY: `source` lives across the call; the mapped font is read for its file only.
        // A regular face: the file is what's loaded, and its family brings its own weights.
        let ok = unsafe {
            (dw.fallback.vtbl().MapCharacters)(
                dw.fallback.as_raw(),
                source.as_raw(),
                at,
                len - at,
                ptr::null_mut(),
                ptr::null(),
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                &mut mapped,
                &mut raw_font,
                &mut scale,
            )
        };
        if ok.is_err() || mapped == 0 {
            had_unmapped = true;
            break;
        }
        // SAFETY: `MapCharacters` succeeded and transferred an optional owned `IDWriteFont`.
        let font = unsafe { ComPtr::<IDWriteFont>::from_raw(raw_font) };
        // SAFETY: as above.
        let path = font
            .as_ref()
            .and_then(|f| f.query_interface::<IDWriteFont3>().ok())
            .and_then(|f| unsafe { get_font_face_ref(&f) })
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
            .and_then(|f| {
                let mut raw_fam = ptr::null_mut();
                // SAFETY: `f` is a live `IDWriteFont` returned by `MapCharacters`.
                let hr = unsafe { (f.vtbl().GetFontFamily)(f.as_raw(), &mut raw_fam) };
                // SAFETY: `GetFontFamily` succeeded and transferred one owned reference.
                hr.is_ok().then(|| unsafe { ComPtr::<IDWriteFontFamily>::from_raw(raw_fam) }).flatten()
            })
            .and_then(|f| f.query_interface::<IDWriteFontFamily1>().ok());
        // Preserve DirectWrite's `scale` out-parameter for undersized system fallback fonts
        // (e.g. `Microsoft Himalaya` for Tibetan) so shaping renders them at full optical size.
        if let Some(ref fam) = family
            // SAFETY: `fam` is a valid `IDWriteFontFamily1` returned by DirectWrite.
            && let Some(name) = unsafe { localized_family_name(fam) }
            && let Some(effective_scale) = crate::fonts::optical_scale::effective_fallback_scale(&name, scale)
        {
            crate::fonts::optical_scale::record_family_scale(&name, effective_scale);
        }
        if whole_family && let Some(family) = family {
            // SAFETY: `family` is a valid `IDWriteFontFamily1` returned by DirectWrite.
            let count = unsafe { (family.vtbl().base.base.GetFontCount)(family.as_raw()) };
            for i in 0..count {
                // SAFETY: `i` is below `GetFontCount()`, and `path_of` reads only the reference
                // key owned by `r`'s font file.
                if let Some(path) = unsafe { get_family_face_ref(&family, i) }.and_then(|r| unsafe { path_of(&r) })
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
unsafe fn path_of(face: &ComPtr<IDWriteFontFaceReference>) -> Option<PathBuf> {
    // SAFETY: the reference key belongs to `file` and is read while it lives.
    unsafe {
        let mut raw_file = ptr::null_mut();
        if (face.vtbl().GetFontFile)(face.as_raw(), &mut raw_file).is_err() {
            return None;
        }
        let file = ComPtr::<IDWriteFontFile>::from_raw(raw_file)?;
        let (mut key, mut size) = (ptr::null_mut(), 0u32);
        if (file.vtbl().GetReferenceKey)(file.as_raw(), &mut key, &mut size).is_err() {
            return None;
        }
        let mut raw_loader = ptr::null_mut();
        if (file.vtbl().GetLoader)(file.as_raw(), &mut raw_loader).is_err() {
            return None;
        }
        let loader = ComPtr::<IDWriteFontFileLoader>::from_raw(raw_loader)?
            .query_interface::<IDWriteLocalFontFileLoader>()
            .ok()?;
        let mut len = 0u32;
        if (loader.vtbl().GetFilePathLengthFromKey)(loader.as_raw(), key, size, &mut len).is_err() {
            return None;
        }
        let len = len as usize;
        let mut path = vec![0u16; len + 1];
        if (loader.vtbl().GetFilePathFromKey)(
            loader.as_raw(),
            key,
            size,
            path.as_mut_ptr(),
            path.len() as u32,
        )
        .is_err()
        {
            return None;
        }
        Some(std::ffi::OsString::from_wide(&path[..len]).into())
    }
}

/// `locale` NUL-terminated, or the user's locale. Bare `"zh"` maps to `"zh-CN"` so
/// DirectWrite's built-in fallback table picks Simplified Chinese (Microsoft YaHei) rather than
/// falling through to the default CJK face (Yu Gothic).
pub fn locale_name(locale: Option<&str>) -> Vec<u16> {
    if let Some(tag) = locale {
        if tag.is_empty() {
            return vec![0];
        }
        let tag = if tag.eq_ignore_ascii_case("zh") { "zh-CN" } else { tag };
        return to_wide(tag);
    }
    let mut buf = [0u16; 85];
    // SAFETY: a buffer of LOCALE_NAME_MAX_LENGTH characters.
    let n = unsafe {
        rune_win32::Win32::Globalization::GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32)
    };
    if n <= 0 {
        return to_wide("en-US");
    }
    buf[..n as usize].to_vec()
}

/// The text `MapCharacters` reads: one left-to-right run in one locale.
#[repr(C)]
struct SourceCom {
    vtbl: *const IDWriteTextAnalysisSourceVtbl,
    refs: AtomicU32,
    text: Vec<u16>,
    len: u32,
    locale: Vec<u16>,
}

// SAFETY: `SourceCom` is `#[repr(C)]` with its single vtable pointer at slot 0, heap-allocated via
// `Box::into_raw` with initial refcount 1, and holds only immutable `Send + Sync` UTF-16 buffers.
unsafe impl ComServer for SourceCom {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }

    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        if *iid == IDWriteTextAnalysisSource::IID || *iid == IID_IAGILE_OBJECT {
            Some(this.cast::<c_void>())
        } else {
            None
        }
    }
}

impl SourceCom {
    const VTBL: IDWriteTextAnalysisSourceVtbl = IDWriteTextAnalysisSourceVtbl {
        base: iunknown_vtbl_for_slot::<Self, 0>(),
        GetTextAtPosition: Self::get_text_at_position,
        GetTextBeforePosition: Self::get_text_before_position,
        GetParagraphReadingDirection: Self::get_paragraph_reading_direction,
        GetLocaleName: Self::get_locale_name,
        GetNumberSubstitution: Self::get_number_substitution,
    };

    fn create(text: Vec<u16>, len: u32, locale: Vec<u16>) -> ComPtr<IDWriteTextAnalysisSource> {
        let raw = Box::into_raw(Box::new(Self {
            vtbl: &Self::VTBL,
            refs: AtomicU32::new(1),
            text,
            len,
            locale,
        }))
        .cast::<c_void>();
        // SAFETY: `raw` is a non-null `SourceCom` starting with `IDWriteTextAnalysisSourceVtbl`.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    unsafe extern "system" fn get_text_at_position(
        this: *mut c_void,
        at: u32,
        text: *mut *mut u16,
        len: *mut u32,
    ) -> HResult {
        if this.is_null() || text.is_null() || len.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_or(HResult::E_FAIL, || {
            // SAFETY: `this` is a live `SourceCom` and `text`/`len` are verified non-null out ptrs.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            let avail = base.len.min(base.text.len() as u32);
            // SAFETY: out pointers are non-null; `base.text` lives as long as `SourceCom`.
            unsafe {
                if at >= avail {
                    *text = ptr::null_mut();
                    *len = 0;
                } else {
                    *text = base.text.as_ptr().add(at as usize).cast_mut();
                    *len = avail - at;
                }
            }
            Ok(())
        })
    }

    unsafe extern "system" fn get_text_before_position(
        this: *mut c_void,
        at: u32,
        text: *mut *mut u16,
        len: *mut u32,
    ) -> HResult {
        if this.is_null() || text.is_null() || len.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_or(HResult::E_FAIL, || {
            // SAFETY: `this` is a live `SourceCom` and `text`/`len` are verified non-null out ptrs.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            let avail = base.len.min(base.text.len() as u32);
            // SAFETY: out pointers are non-null; `base.text` lives as long as `SourceCom`.
            unsafe {
                if at == 0 || at > avail {
                    *text = ptr::null_mut();
                    *len = 0;
                } else {
                    *text = base.text.as_ptr().cast_mut();
                    *len = at;
                }
            }
            Ok(())
        })
    }

    unsafe extern "system" fn get_paragraph_reading_direction(
        _this: *mut c_void,
    ) -> DWRITE_READING_DIRECTION {
        DWRITE_READING_DIRECTION_LEFT_TO_RIGHT
    }

    unsafe extern "system" fn get_locale_name(
        this: *mut c_void,
        at: u32,
        len: *mut u32,
        locale: *mut *mut u16,
    ) -> HResult {
        if this.is_null() || len.is_null() || locale.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_or(HResult::E_FAIL, || {
            // SAFETY: `this` is a live `SourceCom` and `len`/`locale` are verified non-null.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            // SAFETY: out pointers are non-null; `base.locale` is NUL-terminated and owned by `base`.
            unsafe {
                *len = base.len.saturating_sub(at);
                *locale = base.locale.as_ptr().cast_mut();
            }
            Ok(())
        })
    }

    unsafe extern "system" fn get_number_substitution(
        this: *mut c_void,
        at: u32,
        len: *mut u32,
        substitution: *mut *mut c_void,
    ) -> HResult {
        if this.is_null() || len.is_null() || substitution.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_or(HResult::E_FAIL, || {
            // SAFETY: `this` is a live `SourceCom` and `len`/`substitution` are verified non-null.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            // SAFETY: out pointers are non-null; no number substitution is provided.
            unsafe {
                *len = base.len.saturating_sub(at);
                *substitution = ptr::null_mut();
            }
            Ok(())
        })
    }
}

#[cfg(test)]
#[path = "direct_write_tests.rs"]
mod tests;
