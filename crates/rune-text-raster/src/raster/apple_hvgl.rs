//! Apple CoreText monochrome alpha-mask rasterizer for `hvgl`-only fonts (such as `PingFang.ttc`
//! and `PingFangUI.ttc` on macOS 15+ and iOS 18+).

#![cfg_attr(
    all(target_vendor = "apple", not(target_family = "wasm")),
    allow(unsafe_code)
)]

use rune_font::{FontRef, Tag, tags};
use rune_svg::Placement;

use crate::fonts::blob::FontBlob;

const HVGL_TAG: Tag = Tag::new(*b"hvgl");

/// Whether `font` stores glyphs in an `hvgl` table without `glyf`, `CFF `, or `CFF2` outlines.
#[inline]
pub fn is_hvgl_only(font: &FontRef<'_>) -> bool {
    font.table_data(HVGL_TAG).is_some()
        && [tags::GLYF, tags::CFF, tags::CFF2]
            .iter()
            .all(|&tag| font.table_data(tag).is_none())
}

#[cfg_attr(
    not(any(test, all(target_vendor = "apple", not(target_family = "wasm")))),
    allow(dead_code)
)]
mod url_fallback {
    use std::collections::VecDeque;

    pub const MAX_URL_FALLBACKS: usize = 32;

    /// Whether `name` refers to Apple's PingFang family (ASCII case-insensitive substring match,
    /// matching `rune_text_fonts::fonts::system_fonts::apple_names::is_pingfang`).
    pub fn is_pingfang_name(name: &str) -> bool {
        name.as_bytes()
            .windows(8)
            .any(|w| w.eq_ignore_ascii_case(b"pingfang"))
    }

    /// Public PingFang family names to query for a collection URL when `from_data` yields no
    /// descriptors and `blob` is not in `BlobCache`. Non-PingFang faces return an empty list so
    /// unrelated `hvgl` fonts never trigger CoreText family searches, and hidden `.`-prefixed
    /// names are never queried.
    pub fn pingfang_public_families(
        ps_name: Option<&str>,
        typo_family: Option<&str>,
        family: Option<&str>,
    ) -> Vec<String> {
        let all = [ps_name, typo_family, family];
        if !all.iter().flatten().any(|name| is_pingfang_name(name)) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut push_unique = |name: &str| {
            if !name.is_empty()
                && !name.starts_with('.')
                && !out.iter().any(|existing| existing == name)
            {
                out.push(name.to_owned());
            }
        };
        for name in [typo_family, family].into_iter().flatten() {
            if is_pingfang_name(name) {
                push_unique(name);
            }
        }
        push_unique("PingFang SC");
        for (region, public_family) in [
            ("TC", "PingFang TC"),
            ("HK", "PingFang HK"),
            ("MO", "PingFang MO"),
        ] {
            if all.iter().flatten().any(|name| name.contains(region)) {
                push_unique(public_family);
            }
        }
        out
    }

    /// Bounded LRU caching the base descriptor (or negative miss `None`) resolved via CoreText URL
    /// fallback per `(blob_id, face_index)`. Prevents unresolvable faces from repeating CoreText
    /// URL or family lookups on every repaint while keeping the in-memory `CFData` open retryable.
    pub struct UrlFallbackCache<D> {
        pub(super) entries: VecDeque<((u64, u32), Option<D>)>,
        #[cfg(test)]
        searches: usize,
    }

    impl<D> Default for UrlFallbackCache<D> {
        fn default() -> Self {
            Self {
                entries: VecDeque::new(),
                #[cfg(test)]
                searches: 0,
            }
        }
    }

    impl<D: Clone> UrlFallbackCache<D> {
        pub fn lookup(&mut self, key: (u64, u32)) -> Option<Option<D>> {
            let pos = self.entries.iter().position(|(k, _)| *k == key)?;
            if pos + 1 != self.entries.len()
                && let Some(entry) = self.entries.remove(pos)
            {
                self.entries.push_back(entry);
            }
            Some(self.entries.back().and_then(|(_, v)| v.clone()))
        }

        pub fn record(&mut self, key: (u64, u32), value: Option<D>) -> Option<D> {
            #[cfg(test)]
            {
                self.searches += 1;
            }
            if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
                self.entries.remove(pos);
            } else if self.entries.len() == MAX_URL_FALLBACKS {
                self.entries.pop_front();
            }
            self.entries.push_back((key, value.clone()));
            value
        }

        pub fn clear(&mut self) {
            self.entries.clear();
            self.entries.shrink_to(0);
        }

        pub fn heap_bytes(&self) -> usize {
            self.entries.capacity() * std::mem::size_of::<((u64, u32), Option<D>)>()
        }

        #[cfg(test)]
        pub fn searches(&self) -> usize {
            self.searches
        }
    }
}

#[cfg(test)]
use url_fallback::{MAX_URL_FALLBACKS, is_pingfang_name};
#[cfg(any(test, all(target_vendor = "apple", not(target_family = "wasm"))))]
use url_fallback::{UrlFallbackCache, pingfang_public_families};

/// Outcome of rasterizing one `hvgl`-only glyph via CoreText.
///
/// `Empty` denotes a glyph whose bounds resolved to an empty rectangle (or zero ink after drawing),
/// which callers may cache as blank; `Failed` covers descriptor/context/bounds errors so callers
/// leave the glyph uncached and retryable.
#[cfg_attr(
    not(all(target_vendor = "apple", not(target_family = "wasm"))),
    allow(dead_code)
)]
pub(crate) enum HvglRaster {
    Bitmap(Vec<u8>, Placement),
    Empty,
    Failed,
}

/// Inputs for rasterizing one `hvgl`-only glyph via CoreText into a monochrome alpha mask.
#[cfg_attr(
    not(all(target_vendor = "apple", not(target_family = "wasm"))),
    allow(dead_code)
)]
pub(crate) struct Job<'a> {
    pub blob: &'a FontBlob,
    pub index: u32,
    pub font: &'a FontRef<'a>,
    pub coords: &'a [i16],
    pub glyph: u32,
    pub ppem: f32,
    pub phase_x: f32,
    pub shift_y: f32,
    pub skew: u8,
    pub bold: bool,
    pub smooth: bool,
}

#[cfg(not(all(target_vendor = "apple", not(target_family = "wasm"))))]
mod platform {
    use super::{HvglRaster, Job};

    /// Inert `hvgl` face cache off Apple targets.
    #[derive(Default)]
    pub struct Faces;

    impl Faces {
        pub fn clear(&mut self) {}

        pub fn heap_bytes(&self) -> usize {
            0
        }
    }

    pub(crate) fn rasterize_alpha(_faces: &mut Faces, _job: &Job<'_>) -> HvglRaster {
        HvglRaster::Failed
    }
}

#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
mod platform {
    use std::collections::VecDeque;

    use rune_font::{F2Dot14, FontRef, name_id};
    use rune_objc::cf::{
        CFArray, CFDictionary, CFGetTypeID, CFIndex, CFNumber, CFRange, CFString,
        CFStringGetTypeID, CFType, CFTypeID, CFURL, CFURLPathStyle,
    };
    use rune_objc::core_graphics::{CGColorSpace, CGContext, CGImageAlphaInfo};
    use rune_objc::core_text::{
        CTFont, CTFontDescriptor, CTFontOrientation, CTFontUIFontType,
        create_font_descriptors_from_data, create_font_descriptors_from_url,
        kCTFontFamilyNameAttribute, kCTFontNameAttribute, kCTFontURLAttribute,
        kCTFontVariationAttribute,
    };
    use rune_objc::{CGAffineTransform, CGFloat, CGPoint, CfRef};
    use rune_svg::Placement;

    use super::{HvglRaster, Job, UrlFallbackCache, is_hvgl_only, pingfang_public_families};
    use crate::fonts::blob::FontBlob;
    use crate::raster::{apple_cf, synthetic_bold};

    const MAX_FACES: usize = 16;
    const MAX_SIDE: usize = 4096;
    const MARGIN: f64 = 2.0;
    const MAX_BOLD_RADIUS: f32 = 16.0;

    struct FaceEntry {
        blob_id: u64,
        index: u32,
        coords: Box<[i16]>,
        descriptor: CfRef<CTFontDescriptor>,
    }

    /// Bounded LRU of instantiated `CTFontDescriptor` handles keyed by exact
    /// `(blob_id, face_index, coords)`, paired with a bounded `(blob_id, face_index)` cache for
    /// CoreText URL fallback outcomes (including negative misses so unresolvable faces never
    /// repeat URL/family lookups on repaint while the in-memory `CFData` open stays retryable).
    #[derive(Default)]
    pub struct Faces {
        entries: VecDeque<FaceEntry>,
        url_fallbacks: UrlFallbackCache<CfRef<CTFontDescriptor>>,
    }

    impl Faces {
        fn get(
            &mut self,
            blob_id: u64,
            index: u32,
            coords: &[i16],
            open: impl FnOnce(
                &mut UrlFallbackCache<CfRef<CTFontDescriptor>>,
            ) -> Option<CfRef<CTFontDescriptor>>,
        ) -> Option<&CTFontDescriptor> {
            if let Some(pos) = self.entries.iter().position(|e| {
                e.blob_id == blob_id && e.index == index && e.coords.as_ref() == coords
            }) {
                if pos + 1 != self.entries.len()
                    && let Some(entry) = self.entries.remove(pos)
                {
                    self.entries.push_back(entry);
                }
                return Some(&self.entries.back()?.descriptor);
            }
            let descriptor = open(&mut self.url_fallbacks)?;
            if self.entries.len() == MAX_FACES {
                self.entries.pop_front();
            }
            self.entries.push_back(FaceEntry {
                blob_id,
                index,
                coords: coords.into(),
                descriptor,
            });
            Some(&self.entries.back()?.descriptor)
        }

        pub fn clear(&mut self) {
            self.entries.clear();
            self.entries.shrink_to(0);
            self.url_fallbacks.clear();
        }

        pub fn heap_bytes(&self) -> usize {
            let slots = self.entries.capacity() * std::mem::size_of::<FaceEntry>();
            let coords: usize = self
                .entries
                .iter()
                .map(|e| e.coords.len() * std::mem::size_of::<i16>())
                .sum();
            slots
                .saturating_add(coords)
                .saturating_add(self.url_fallbacks.heap_bytes())
        }

        #[cfg(test)]
        pub(super) fn url_search_count(&self) -> usize {
            self.url_fallbacks.searches()
        }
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
    unsafe fn array_get_cf<T>(
        array: &CFArray,
        index: usize,
        type_id: CFTypeID,
    ) -> Option<CfRef<T>> {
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

    fn descriptor_ps_name(desc: &CTFontDescriptor) -> Option<String> {
        // SAFETY: `kCTFontNameAttribute` is a valid CoreText attribute key global.
        let value = unsafe { desc.copy_attribute(kCTFontNameAttribute) }?;
        // SAFETY: `CFStringGetTypeID()` is the exact `CFTypeID` for `CFString`.
        let cf_str = unsafe { cf_downcast::<CFString>(value, CFStringGetTypeID()) }?;
        Some(cf_str.to_string_utf8())
    }

    fn descriptor_url(desc: &CTFontDescriptor) -> Option<CfRef<CFURL>> {
        // SAFETY: `kCTFontURLAttribute` is a valid CoreText attribute key global.
        let value = unsafe { desc.copy_attribute(kCTFontURLAttribute) }?;
        // SAFETY: `CFURL::cf_type_id()` is the exact `CFTypeID` for `CFURL`.
        unsafe { cf_downcast::<CFURL>(value, CFURL::cf_type_id()) }
    }

    fn font_url(font: &CTFont) -> Option<CfRef<CFURL>> {
        // SAFETY: `kCTFontURLAttribute` is a valid CoreText attribute key global.
        let value = unsafe { font.copy_attribute(kCTFontURLAttribute) }?;
        // SAFETY: `CFURL::cf_type_id()` is the exact `CFTypeID` for `CFURL`.
        unsafe { cf_downcast::<CFURL>(value, CFURL::cf_type_id()) }
    }

    fn descriptor_matches_font(desc: &CTFontDescriptor, font_ref: &FontRef<'_>) -> bool {
        let Ok(maxp) = font_ref.maxp() else {
            return false;
        };
        let Some(ct_font) = CTFont::with_font_descriptor(desc, 0.0, None) else {
            return false;
        };
        if usize::try_from(ct_font.glyph_count()).ok() != Some(usize::from(maxp.num_glyphs)) {
            return false;
        }
        if let Ok(head) = font_ref.head()
            && ct_font.units_per_em() != u32::from(head.units_per_em)
        {
            return false;
        }
        !ct_font.has_non_hvgl_outlines()
    }

    fn match_descriptor_in_array(
        descriptors: &CFArray,
        index: u32,
        want_ps: Option<&str>,
        verify_font: Option<&FontRef<'_>>,
    ) -> Option<CfRef<CTFontDescriptor>> {
        let len = descriptors.len();
        if len == 0 {
            return None;
        }
        let desc_ty = CTFontDescriptor::cf_type_id();
        let at = |i: usize| -> Option<CfRef<CTFontDescriptor>> {
            // SAFETY: `descriptors` is a CoreText array of `CTFontDescriptor` elements.
            unsafe { array_get_cf::<CTFontDescriptor>(descriptors, i, desc_ty) }
        };
        let check = |desc: &CTFontDescriptor| -> bool {
            verify_font.is_none_or(|font_ref| descriptor_matches_font(desc, font_ref))
        };
        let idx = index as usize;
        let at_idx = at(idx);
        match want_ps {
            Some(want) => {
                if let Some(desc) = at_idx
                    && descriptor_ps_name(&desc).as_deref() == Some(want)
                    && check(&desc)
                {
                    return Some(desc);
                }
                (0..len).filter(|&i| i != idx).find_map(|i| {
                    at(i).filter(|d| descriptor_ps_name(d).as_deref() == Some(want) && check(d))
                })
            }
            None => at_idx.filter(|d| check(d)),
        }
    }

    fn match_descriptor_from_url(
        url: &CFURL,
        index: u32,
        want_ps: Option<&str>,
        font_ref: &FontRef<'_>,
        allow_index_fallback: bool,
    ) -> Option<CfRef<CTFontDescriptor>> {
        if want_ps.is_none() && !allow_index_fallback {
            return None;
        }
        let descriptors = create_font_descriptors_from_url(url)?;
        match_descriptor_in_array(&descriptors, index, want_ps, Some(font_ref))
    }

    fn push_unique_url(out: &mut Vec<CfRef<CFURL>>, seen: &mut Vec<String>, url: CfRef<CFURL>) {
        if let Some(path) = url
            .copy_file_system_path(CFURLPathStyle::CFURLPOSIXPathStyle)
            .map(|s| s.to_string_utf8())
        {
            if seen.iter().any(|existing| existing == &path) {
                return;
            }
            seen.push(path);
        }
        out.push(url);
    }

    #[cfg_attr(test, allow(unreachable_pub))]
    pub(super) fn collect_family_urls(
        family: &str,
        out: &mut Vec<CfRef<CFURL>>,
        seen: &mut Vec<String>,
    ) {
        let value = CFString::from_str(family);
        // SAFETY: `kCTFontFamilyNameAttribute` is a static `CFStringRef`, `value` is a live
        // `CFString`, and CoreText returns `CTFontDescriptor` elements from
        // `matching_font_descriptors`.
        let matches = unsafe {
            let attrs = CFDictionary::from_pairs(
                &[kCTFontFamilyNameAttribute.cast()],
                &[value.as_type_ref()],
            );
            let Some(query) = CTFontDescriptor::with_attributes(&attrs) else {
                return;
            };
            query.matching_font_descriptors(None)
        };
        let Some(matches) = matches else {
            return;
        };
        let desc_ty = CTFontDescriptor::cf_type_id();
        for i in 0..matches.len() {
            // SAFETY: `matches` contains CoreText `CTFontDescriptor` elements.
            let Some(desc) = (unsafe { array_get_cf::<CTFontDescriptor>(&matches, i, desc_ty) })
            else {
                continue;
            };
            if let Some(url) = descriptor_url(&desc) {
                push_unique_url(out, seen, url);
            }
        }
    }

    #[cfg_attr(test, allow(unreachable_pub))]
    pub(super) fn collect_pingfang_fallback_urls(
        out: &mut Vec<CfRef<CFURL>>,
        seen: &mut Vec<String>,
    ) {
        let Some(base) = CTFont::new_ui_font_for_language(CTFontUIFontType::System, 0.0, None)
        else {
            return;
        };
        let sample = CFString::from_str("中");
        let range = CFRange::new(0, sample.utf16_len() as CFIndex);
        for locale in ["zh-Hans", "zh-Hant"] {
            let lang = CFString::from_str(locale);
            if let Some(font) = base.for_string_with_language(&sample, range, Some(&lang))
                && let Some(url) = font_url(&font)
            {
                push_unique_url(out, seen, url);
            }
        }
    }

    fn open_base_descriptor_from_url(
        url_fallbacks: &mut UrlFallbackCache<CfRef<CTFontDescriptor>>,
        blob: &FontBlob,
        index: u32,
        font_ref: &FontRef<'_>,
        want_ps: Option<&str>,
    ) -> Option<CfRef<CTFontDescriptor>> {
        let key = (blob.id(), index);
        if let Some(cached) = url_fallbacks.lookup(key) {
            return cached;
        }

        let cached_path = crate::fonts::system_fonts::blobs::path_for_blob_id(blob.id());
        let pingfang_families = want_ps
            .map(|ps| {
                let name = font_ref.name().ok();
                let typo_family = name
                    .as_ref()
                    .and_then(|n| n.get(name_id::TYPO_FAMILY))
                    .filter(|s| !s.is_empty());
                let family = name
                    .as_ref()
                    .and_then(|n| n.get(name_id::FAMILY))
                    .filter(|s| !s.is_empty());
                pingfang_public_families(Some(ps), typo_family.as_deref(), family.as_deref())
            })
            .unwrap_or_default();

        // Non-PingFang in-memory blobs not mapped via `blobs::load_blob` have no URL to search;
        // return without allocating a negative cache entry or calling CoreText URL APIs.
        if cached_path.is_none() && pingfang_families.is_empty() {
            return None;
        }

        let mut seen_paths = Vec::new();
        let mut found = None;

        // 1. Exact file path the `FontBlob` was mapped from (when loaded via `blobs::load_blob`).
        if let Some(path) = cached_path
            && let Some(url) =
                CFURL::from_file_system_representation(path.as_os_str().as_encoded_bytes(), false)
        {
            if let Some(posix) = url
                .copy_file_system_path(CFURLPathStyle::CFURLPOSIXPathStyle)
                .map(|s| s.to_string_utf8())
            {
                seen_paths.push(posix);
            }
            found = match_descriptor_from_url(&url, index, want_ps, font_ref, true);
        }

        // 2. Public PingFang CoreText family / UI fallback URL discovery (when `blob` is not in
        //    the shared path cache or its cached path did not match). Requires an exact PostScript
        //    name and metric match so CFF `PingFang.ttc` and `hvgl` `PingFangUI.ttc` never alias.
        if found.is_none()
            && !pingfang_families.is_empty()
            && let Some(want_ps) = want_ps
        {
            let mut urls = Vec::new();
            for family_name in &pingfang_families {
                collect_family_urls(family_name, &mut urls, &mut seen_paths);
            }
            for url in &urls {
                if let Some(desc) =
                    match_descriptor_from_url(url, index, Some(want_ps), font_ref, false)
                {
                    found = Some(desc);
                    break;
                }
            }
            if found.is_none() {
                let start = urls.len();
                collect_pingfang_fallback_urls(&mut urls, &mut seen_paths);
                for url in &urls[start..] {
                    if let Some(desc) =
                        match_descriptor_from_url(url, index, Some(want_ps), font_ref, false)
                    {
                        found = Some(desc);
                        break;
                    }
                }
            }
        }

        url_fallbacks.record(key, found)
    }

    fn apply_variations(
        base: CfRef<CTFontDescriptor>,
        font_ref: &FontRef<'_>,
        coords: &[i16],
    ) -> Option<CfRef<CTFontDescriptor>> {
        if !coords.iter().any(|&c| c != 0) {
            return Some(base);
        }
        let axes = user_axis_values(font_ref, coords);
        if axes.is_empty() {
            return Some(base);
        }
        let keys: Vec<_> = axes
            .iter()
            .map(|&(tag, _)| CFNumber::from_i64(i64::from(tag)))
            .collect();
        let vals: Vec<_> = axes
            .iter()
            .map(|&(_, v)| CFNumber::from_f64(f64::from(v)))
            .collect();
        let k_ptrs: Vec<_> = keys.iter().map(CfRef::as_type_ref).collect();
        let v_ptrs: Vec<_> = vals.iter().map(CfRef::as_type_ref).collect();
        // SAFETY: `k_ptrs` and `v_ptrs` have equal length and reference live `CFNumber` objects
        // owned by `keys` and `vals` for the duration of `from_pairs`.
        let variation = unsafe { CFDictionary::from_pairs(&k_ptrs, &v_ptrs) };
        // SAFETY: `kCTFontVariationAttribute` is a valid CoreText key expecting a `CFDictionary`
        // mapping axis-tag `CFNumber`s to user-space coordinate `CFNumber`s.
        unsafe {
            let attrs = CFDictionary::from_pairs(
                &[kCTFontVariationAttribute.cast()],
                &[variation.as_type_ref()],
            );
            base.copy_with_attributes(&attrs).or(Some(base))
        }
    }

    fn user_axis_values(font: &FontRef<'_>, coords: &[i16]) -> Vec<(u32, f32)> {
        let Ok(Some(fvar)) = font.fvar() else {
            return Vec::new();
        };
        let avar = font.avar().ok().flatten();
        let mut loc = vec![F2Dot14::ZERO; fvar.axis_count() as usize];
        fvar.axes()
            .enumerate()
            .filter_map(|(i, axis)| {
                let target = coords.get(i).copied().unwrap_or(0);
                if target == 0 {
                    return None;
                }
                // Monotonic per-axis search matches `avar` v1 independent axes (as in
                // `windows/direct_write.rs`); cross-axis `avar` v2 deltas are out of scope.
                let mut first_at = |above: bool| {
                    let (mut lo, mut hi) = (axis.min_value.to_f32(), axis.max_value.to_f32());
                    for _ in 0..48 {
                        let mid = (lo + hi) * 0.5;
                        let _written = fvar.normalize_coords_into_slice(
                            avar.as_ref(),
                            &[(axis.tag, mid)],
                            &mut loc,
                        );
                        let n = loc[i].to_raw();
                        if n > target || (!above && n == target) {
                            hi = mid
                        } else {
                            lo = mid
                        }
                    }
                    hi
                };
                let value = (first_at(false) + first_at(true)) * 0.5;
                value.is_finite().then_some((axis.tag.to_u32(), value))
            })
            .collect()
    }

    fn open_descriptor(
        url_fallbacks: &mut UrlFallbackCache<CfRef<CTFontDescriptor>>,
        blob: &FontBlob,
        index: u32,
        font_ref: &FontRef<'_>,
        coords: &[i16],
    ) -> Option<CfRef<CTFontDescriptor>> {
        rune_objc::autoreleasepool(|| {
            let want_ps = font_ref
                .name()
                .ok()
                .and_then(|n| n.get(name_id::POSTSCRIPT_NAME))
                .filter(|s| !s.is_empty());
            let base = apple_cf::font_data(blob)
                .and_then(|data| create_font_descriptors_from_data(&data))
                .and_then(|descriptors| {
                    match_descriptor_in_array(&descriptors, index, want_ps.as_deref(), None)
                })
                .or_else(|| {
                    open_base_descriptor_from_url(
                        url_fallbacks,
                        blob,
                        index,
                        font_ref,
                        want_ps.as_deref(),
                    )
                })?;
            apply_variations(base, font_ref, coords)
        })
    }

    /// Rasterizes `job.glyph` into a top-down grayscale alpha mask (`0..=255`) with baseline-up
    /// `Placement::top`.
    pub(crate) fn rasterize_alpha(faces: &mut Faces, job: &Job<'_>) -> HvglRaster {
        if !job.ppem.is_finite()
            || job.ppem <= 0.0
            || !job.phase_x.is_finite()
            || !job.shift_y.is_finite()
            || !is_hvgl_only(job.font)
        {
            return HvglRaster::Failed;
        }
        let Ok(glyph) = u16::try_from(job.glyph) else {
            return HvglRaster::Failed;
        };
        let Some(desc) = faces.get(job.blob.id(), job.index, job.coords, |url_fallbacks| {
            open_descriptor(url_fallbacks, job.blob, job.index, job.font, job.coords)
        }) else {
            return HvglRaster::Failed;
        };
        let matrix = (job.skew != 0).then(|| {
            CGAffineTransform::new(
                1.0,
                0.0,
                f64::from(job.skew).to_radians().tan(),
                1.0,
                0.0,
                0.0,
            )
        });
        let Some(ct_font) =
            CTFont::with_font_descriptor(desc, job.ppem as CGFloat, matrix.as_ref())
        else {
            return HvglRaster::Failed;
        };
        let bounds = ct_font.bounding_rects_for_glyphs(CTFontOrientation::Default, &[glyph], None);
        if !(bounds.origin.x.is_finite()
            && bounds.origin.y.is_finite()
            && bounds.size.width.is_finite()
            && bounds.size.height.is_finite())
        {
            return HvglRaster::Failed;
        }
        if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
            return HvglRaster::Empty;
        }
        let bold_r = if job.bold {
            (synthetic_bold::stroke(job.ppem) * 0.5).clamp(0.0, MAX_BOLD_RADIUS)
        } else {
            0.0
        };
        let margin = MARGIN + f64::from(bold_r.ceil());
        let (px, py) = (f64::from(job.phase_x), -f64::from(job.shift_y));
        let (x0, y0) = (
            (bounds.origin.x + px).floor() - margin,
            (bounds.origin.y + py).floor() - margin,
        );
        let (x1, y1) = (
            (bounds.origin.x + px + bounds.size.width).ceil() + margin,
            (bounds.origin.y + py + bounds.size.height).ceil() + margin,
        );
        let (wf, hf) = (x1 - x0, y1 - y0);
        if !(wf.is_finite()
            && hf.is_finite()
            && wf > 0.0
            && hf > 0.0
            && wf <= MAX_SIDE as f64
            && hf <= MAX_SIDE as f64)
            || x0 < f64::from(i32::MIN)
            || x0 > f64::from(i32::MAX)
            || y1 < f64::from(i32::MIN)
            || y1 > f64::from(i32::MAX)
        {
            return HvglRaster::Failed;
        }
        let (w, h) = (wf as usize, hf as usize);
        let Some(len) = w.checked_mul(h) else {
            return HvglRaster::Failed;
        };
        let mut data = vec![0u8; len];
        let Some(space) = CGColorSpace::new_device_gray() else {
            return HvglRaster::Failed;
        };
        // SAFETY: `data` has `w * h` writable bytes matching the 8-bpc grayscale layout, and
        // `context` is dropped before `data` is inspected or returned.
        let context = unsafe {
            CGContext::new_bitmap(
                data.as_mut_ptr().cast(),
                w,
                h,
                8,
                w,
                Some(&space),
                CGImageAlphaInfo::None.0,
            )
        };
        let Some(context) = context else {
            return HvglRaster::Failed;
        };
        context.set_should_antialias(true);
        context.set_allows_font_smoothing(job.smooth);
        context.set_should_smooth_fonts(job.smooth);
        context.set_gray_fill_color(1.0, 1.0);
        // CoreGraphics bitmap context is y-up from bottom-left; memory row 0 is the top row (`y1`).
        ct_font.draw_glyphs(&[glyph], &[CGPoint::new(-x0 + px, -y0 + py)], &context);
        drop(context);
        if bold_r > 0.0 {
            data = synthetic_bold::dilate_alpha(&data, w, h, bold_r);
        }
        if data.iter().any(|&v| v != 0) {
            HvglRaster::Bitmap(
                data,
                Placement {
                    left: x0 as i32,
                    top: y1 as i32,
                    width: w as u32,
                    height: h as u32,
                },
            )
        } else {
            HvglRaster::Empty
        }
    }
}

pub use platform::Faces;
pub(crate) use platform::rasterize_alpha;

#[cfg(test)]
mod tests {
    use super::*;

    fn sfnt_with_tables(tables: &[([u8; 4], &[u8])]) -> Vec<u8> {
        let mut sorted: Vec<([u8; 4], &[u8])> = tables.to_vec();
        sorted.sort_by_key(|(tag, _)| *tag);
        let mut out = vec![0x00, 0x01, 0x00, 0x00];
        out.extend_from_slice(&(sorted.len() as u16).to_be_bytes());
        out.extend_from_slice(&[0u8; 6]);
        let mut offset = 12 + sorted.len() * 16;
        for (tag, data) in &sorted {
            out.extend_from_slice(tag);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&(offset as u32).to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            offset += (data.len() + 3) & !3;
        }
        for (_, data) in &sorted {
            out.extend_from_slice(data);
            while !out.len().is_multiple_of(4) {
                out.push(0);
            }
        }
        out
    }

    fn sfnt(tags_list: &[[u8; 4]]) -> Vec<u8> {
        let tables: Vec<([u8; 4], &[u8])> = tags_list
            .iter()
            .map(|&t| (t, [0u8; 4].as_slice()))
            .collect();
        sfnt_with_tables(&tables)
    }

    fn name_table_with_ps(ps_name: &str) -> Vec<u8> {
        let mut storage = Vec::with_capacity(ps_name.len() * 2);
        for unit in ps_name.encode_utf16() {
            storage.extend_from_slice(&unit.to_be_bytes());
        }
        let mut out = Vec::with_capacity(18 + storage.len());
        // Format 0, 1 record, string storage offset = 6 + 12 = 18.
        for v in [0u16, 1, 18] {
            out.extend_from_slice(&v.to_be_bytes());
        }
        // Windows (3), Unicode BMP (1), en-US (0x0409), POSTSCRIPT_NAME (6).
        for v in [
            3u16,
            1,
            0x0409,
            rune_font::name_id::POSTSCRIPT_NAME,
            storage.len() as u16,
            0,
        ] {
            out.extend_from_slice(&v.to_be_bytes());
        }
        out.extend_from_slice(&storage);
        out
    }

    #[test]
    fn detects_hvgl_only_faces_and_fractional_bold_dilation() {
        let only = sfnt(&[*b"cmap", *b"hvgl"]);
        let hybrid = sfnt(&[*b"glyf", *b"hvgl"]);
        let empty = sfnt(&[*b"cmap"]);
        assert!(is_hvgl_only(&FontRef::from_index(&only, 0).unwrap()));
        assert!(!is_hvgl_only(&FontRef::from_index(&hybrid, 0).unwrap()));
        assert!(!is_hvgl_only(&FontRef::from_index(&empty, 0).unwrap()));

        let dilate = crate::raster::synthetic_bold::dilate_alpha;
        let mut src = vec![0u8; 9];
        src[4] = 255;
        let out = dilate(&src, 3, 3, 0.5);
        assert_eq!(out[4], 255);
        assert_eq!(out[3], 128);
        assert_eq!(out[1], 128);
        assert_eq!(out[0], 64);
        assert!(dilate(&[], 0, 3, 0.5).is_empty());
        assert!(dilate(&[], 3, 0, 0.5).is_empty());
        assert_eq!(dilate(&src, 3, 3, 0.0), src);
        assert_eq!(dilate(&src, 3, 3, -0.5), src);
        assert_eq!(dilate(&src, 3, 3, f32::NAN), src);
        assert_eq!(dilate(&src, 3, 3, f32::INFINITY), src);

        // Failed descriptor opens are reported as `Failed` and never cached in `Faces`.
        let mut faces = Faces::default();
        let only_blob = FontBlob::from_vec(only);
        let only_ref = FontRef::from_index(only_blob.as_ref(), 0).unwrap();
        let res = rasterize_alpha(
            &mut faces,
            &Job {
                blob: &only_blob,
                index: 0,
                font: &only_ref,
                coords: &[],
                glyph: 1,
                ppem: 16.0,
                phase_x: 0.0,
                shift_y: 0.0,
                skew: 0,
                bold: false,
                smooth: false,
            },
        );
        assert!(matches!(res, HvglRaster::Failed));
        assert_eq!(faces.heap_bytes(), 0);
    }

    #[test]
    fn pingfang_name_and_public_families_stay_scoped_to_pingfang() {
        assert!(is_pingfang_name(".PingFangSC-Regular"));
        assert!(is_pingfang_name("PingFang UI TC"));
        assert!(is_pingfang_name("PINGFANG"));
        assert!(!is_pingfang_name("Hiragino Sans GB"));
        assert!(!is_pingfang_name("SFNS"));

        assert_eq!(
            pingfang_public_families(
                Some(".PingFangSC-Regular"),
                Some(".PingFang UI SC"),
                Some(".PingFang UI SC"),
            ),
            vec!["PingFang SC"]
        );
        assert_eq!(
            pingfang_public_families(Some(".PingFangTC-Medium"), Some(".PingFang UI TC"), None),
            vec!["PingFang SC", "PingFang TC"]
        );
        assert_eq!(
            pingfang_public_families(
                Some("PingFangHK-Semibold"),
                Some("PingFang HK"),
                Some("PingFang HK"),
            ),
            vec!["PingFang HK", "PingFang SC"]
        );
        assert_eq!(
            pingfang_public_families(Some(".PingFangMO-Light"), Some(".PingFang UI MO"), None),
            vec!["PingFang SC", "PingFang MO"]
        );
        // Non-PingFang hvgl fonts must not trigger CoreText family discovery.
        assert!(
            pingfang_public_families(Some("CustomHvgl-Regular"), Some("Custom Hvgl"), None)
                .is_empty()
        );
        assert!(pingfang_public_families(None, Some(".HiddenFont"), None).is_empty());

        // Verify the synthetic PostScript-name SFNT helper parses cleanly via `rune-font`.
        let name = name_table_with_ps(".PingFangSC-RuneTestUnresolvable");
        let bytes = sfnt_with_tables(&[
            (*b"cmap", &[0u8; 4]),
            (*b"hvgl", &[0u8; 4]),
            (*b"name", &name),
        ]);
        let font_ref = FontRef::from_index(&bytes, 0).expect("synthetic hvgl font");
        assert!(is_hvgl_only(&font_ref));
        assert_eq!(
            font_ref
                .name()
                .ok()
                .and_then(|n| n.get(rune_font::name_id::POSTSCRIPT_NAME))
                .as_deref(),
            Some(".PingFangSC-RuneTestUnresolvable")
        );
    }

    #[test]
    fn url_fallback_cache_skips_repeat_search_on_unresolvable_face_and_bounds_lru() {
        let mut cache: UrlFallbackCache<u32> = UrlFallbackCache::default();
        assert_eq!(cache.heap_bytes(), 0);

        let mut search_calls = 0usize;
        let resolve = |cache: &mut UrlFallbackCache<u32>,
                       calls: &mut usize,
                       key: (u64, u32),
                       result: Option<u32>| {
            if let Some(hit) = cache.lookup(key) {
                return hit;
            }
            *calls += 1;
            cache.record(key, result)
        };

        // Unresolvable face: first lookup searches once and caches None; second skips search.
        assert_eq!(resolve(&mut cache, &mut search_calls, (10, 0), None), None);
        assert_eq!(search_calls, 1);
        assert_eq!(cache.searches(), 1);
        assert_eq!(resolve(&mut cache, &mut search_calls, (10, 0), None), None);
        assert_eq!(search_calls, 1);
        assert_eq!(cache.searches(), 1);

        // Positive hit: cached base descriptor is reused without repeating the search.
        assert_eq!(
            resolve(&mut cache, &mut search_calls, (11, 2), Some(77)),
            Some(77)
        );
        assert_eq!(
            resolve(&mut cache, &mut search_calls, (11, 2), Some(99)),
            Some(77)
        );
        assert_eq!(search_calls, 2);
        assert_eq!(cache.searches(), 2);

        // Bounded LRU evicts the oldest entry past `MAX_URL_FALLBACKS`.
        for i in 0..(MAX_URL_FALLBACKS as u64 + 4) {
            let _ = resolve(&mut cache, &mut search_calls, (100 + i, 0), None);
            assert!(cache.entries.len() <= MAX_URL_FALLBACKS);
        }
        assert!(cache.lookup((10, 0)).is_none());
        assert!(cache.heap_bytes() > 0);

        cache.clear();
        assert_eq!(cache.heap_bytes(), 0);
    }

    #[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
    #[test]
    fn unresolvable_pingfang_face_skips_url_search_on_second_open() {
        let name = name_table_with_ps(".PingFangSC-RuneTestUnresolvable");
        let bytes = sfnt_with_tables(&[
            (*b"cmap", &[0u8; 4]),
            (*b"hvgl", &[0u8; 4]),
            (*b"name", &name),
        ]);
        let blob = FontBlob::from_vec(bytes);
        let font_ref = FontRef::from_index(blob.as_ref(), 0).expect("synthetic hvgl font");
        let mut faces = Faces::default();
        let job = Job {
            blob: &blob,
            index: 0,
            font: &font_ref,
            coords: &[],
            glyph: 1,
            ppem: 16.0,
            phase_x: 0.0,
            shift_y: 0.0,
            skew: 0,
            bold: false,
            smooth: false,
        };
        assert!(matches!(
            rasterize_alpha(&mut faces, &job),
            HvglRaster::Failed
        ));
        assert_eq!(faces.url_search_count(), 1);
        assert!(matches!(
            rasterize_alpha(&mut faces, &job),
            HvglRaster::Failed
        ));
        assert_eq!(
            faces.url_search_count(),
            1,
            "second open of an unresolvable face must skip CoreText URL search"
        );
        faces.clear();
        assert_eq!(faces.heap_bytes(), 0);
    }

    #[cfg(all(target_os = "macos", not(target_family = "wasm")))]
    #[test]
    fn system_pingfang_hvgl_rasterizes_and_bypasses_outline_store() {
        use std::path::PathBuf;

        use rune_objc::cf::CFURLPathStyle;

        let mut candidate_paths: Vec<PathBuf> = Vec::new();
        let mut push_unique_path = |path: PathBuf| {
            if !candidate_paths.contains(&path) {
                candidate_paths.push(path);
            }
        };
        let mut ct_urls = Vec::new();
        let mut seen = Vec::new();
        platform::collect_family_urls("PingFang SC", &mut ct_urls, &mut seen);
        platform::collect_pingfang_fallback_urls(&mut ct_urls, &mut seen);
        for url in ct_urls {
            if let Some(posix) = url
                .copy_file_system_path(CFURLPathStyle::CFURLPOSIXPathStyle)
                .map(|s| s.to_string_utf8())
            {
                push_unique_path(PathBuf::from(posix));
            }
        }
        for path in crate::fonts::system_fonts::system_font_files(&["pingfang"]) {
            push_unique_path(path);
        }

        let mut faces = Faces::default();
        let mut tested = false;
        for path in candidate_paths {
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let count = rune_font::face_count(&bytes).unwrap_or(0);
            let raw_blob = FontBlob::from_vec(bytes);
            let cached_blob = crate::fonts::system_fonts::blobs::load_blob(&path);
            for index in 0..count {
                let Ok(font_ref) = FontRef::from_index(raw_blob.as_ref(), index) else {
                    continue;
                };
                if !is_hvgl_only(&font_ref) {
                    continue;
                }
                let Ok(cmap) = font_ref.cmap() else { continue };
                let mut sample_glyphs = Vec::new();
                for ch in ['中', '文', '测', '试', '繁'] {
                    if let Some(gid) = cmap.map(ch).map(|g| g.to_u16()).filter(|&g| g != 0) {
                        sample_glyphs.push((ch, gid));
                    }
                }
                if sample_glyphs.len() < 5 {
                    continue;
                }
                let face = crate::atlas::place::Face {
                    font: crate::fonts::blob::FontData::new(raw_blob.clone(), index),
                    size: 20.0,
                    coords_key: 0,
                    skew: 0,
                    bold: false,
                    baseline: 16.0,
                };
                let mut raster = crate::raster::RasterState::empty();
                raster.respect_user_smoothing = false;
                assert!(
                    raster
                        .prepare_outline_run(crate::FontSmoothing::Windfoil, &face, &[], 1.0, 0)
                        .is_none()
                );
                // Exercise both uncached `FontBlob::from_vec` (CoreText URL discovery) and
                // `blobs::load_blob` (exact cached file path URL lookup).
                for blob in std::iter::once(&raw_blob).chain(cached_blob.as_ref()) {
                    let Ok(blob_font_ref) = FontRef::from_index(blob.as_ref(), index) else {
                        continue;
                    };
                    for &(ch, gid) in &sample_glyphs {
                        let HvglRaster::Bitmap(alpha, at) = rasterize_alpha(
                            &mut faces,
                            &Job {
                                blob,
                                index,
                                font: &blob_font_ref,
                                coords: &[],
                                glyph: u32::from(gid),
                                ppem: 20.0,
                                phase_x: 0.0,
                                shift_y: 0.0,
                                skew: 0,
                                bold: false,
                                smooth: false,
                            },
                        ) else {
                            panic!(
                                "expected alpha mask for {ch} (gid {gid}) in {}",
                                path.display()
                            );
                        };
                        assert_eq!(alpha.len(), (at.width * at.height) as usize);
                        assert!((10..=40).contains(&at.width), "{ch}: width={}", at.width);
                        assert!((10..=40).contains(&at.height), "{ch}: height={}", at.height);
                        assert!((1..=36).contains(&at.top), "{ch}: top={}", at.top);
                        assert!((-10..=16).contains(&at.left), "{ch}: left={}", at.left);
                        assert!(alpha.iter().any(|&v| v > 128), "{ch}: expected ink pixels");
                    }
                    if let Some(space) = cmap.map(' ').map(|g| g.to_u16()).filter(|&g| g != 0) {
                        assert!(matches!(
                            rasterize_alpha(
                                &mut faces,
                                &Job {
                                    blob,
                                    index,
                                    font: &blob_font_ref,
                                    coords: &[],
                                    glyph: u32::from(space),
                                    ppem: 20.0,
                                    phase_x: 0.0,
                                    shift_y: 0.0,
                                    skew: 0,
                                    bold: false,
                                    smooth: false,
                                },
                            ),
                            HvglRaster::Empty
                        ));
                    }
                }
                tested = true;
                break;
            }
            if tested {
                break;
            }
        }
        if tested {
            assert!(faces.heap_bytes() > 0);
            faces.clear();
            assert_eq!(faces.heap_bytes(), 0);
        } else {
            eprintln!(
                "skipping system_pingfang_hvgl_rasterizes_and_bypasses_outline_store: \
                 no hvgl-only PingFang face found on this host"
            );
        }
    }
}
