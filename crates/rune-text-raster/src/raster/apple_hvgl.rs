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
    pub lum: u8,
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
        CFArray, CFDictionary, CFGetTypeID, CFNumber, CFRange, CFString, CFStringGetTypeID, CFType,
        CFTypeID, CFURL,
    };
    use rune_objc::core_graphics::{CGColorSpace, CGContext, CGImageAlphaInfo};
    use rune_objc::core_text::{
        CTFont, CTFontDescriptor, CTFontOrientation, CTFontTableOptions, CTFontUIFontType,
        create_font_descriptors_from_data, create_font_descriptors_from_url,
        kCTFontFamilyNameAttribute, kCTFontNameAttribute, kCTFontTableCFF, kCTFontTableCFF2,
        kCTFontTableGlyf, kCTFontTableHvgl, kCTFontURLAttribute, kCTFontVariationAttribute,
    };
    use rune_objc::{CGAffineTransform, CGFloat, CGPoint, CfRef};
    use rune_svg::Placement;

    use super::{HvglRaster, Job, is_hvgl_only};
    use crate::fonts::blob::FontBlob;
    use crate::fonts::system_fonts::blobs;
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
    /// `(blob_id, face_index, coords)`. Failed opens are never cached so transient failures remain
    /// retryable. Each `FontBlob::id()` is unique and monotonic, and the underlying zero-copy
    /// `CFData` keeps its `FontBlob` clone alive while cached.
    #[derive(Default)]
    pub struct Faces {
        entries: VecDeque<FaceEntry>,
    }

    impl Faces {
        fn get(
            &mut self,
            blob_id: u64,
            index: u32,
            coords: &[i16],
            open: impl FnOnce() -> Option<CfRef<CTFontDescriptor>>,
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
            let descriptor = open()?;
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
        }

        pub fn heap_bytes(&self) -> usize {
            let slots = self.entries.capacity() * std::mem::size_of::<FaceEntry>();
            let coords: usize = self
                .entries
                .iter()
                .map(|e| e.coords.len() * std::mem::size_of::<i16>())
                .sum();
            slots.saturating_add(coords)
        }
    }

    const HAN_FALLBACK_LANGS: [&str; 4] = ["zh-Hans", "zh-Hant", "zh-HK", "zh-MO"];
    const PINGFANG_FAMILIES: [&str; 4] =
        ["PingFang SC", "PingFang TC", "PingFang HK", "PingFang MO"];

    /// # Safety
    ///
    /// `type_id` must be the exact CoreFoundation `CFTypeID` for `T`.
    unsafe fn cf_downcast<T>(value: CfRef<CFType>, type_id: CFTypeID) -> Option<CfRef<T>> {
        if value.type_id() != type_id {
            return None;
        }
        // SAFETY: `value.type_id()` matched `type_id`, which the caller guarantees matches `T`.
        Some(unsafe { value.cast::<T>() })
    }

    /// # Safety
    ///
    /// `descriptors` must hold valid CoreFoundation objects and `desc_ty` must equal
    /// `CTFontDescriptor::cf_type_id()`.
    unsafe fn descriptor_at(
        descriptors: &CFArray,
        index: usize,
        desc_ty: CFTypeID,
    ) -> Option<CfRef<CTFontDescriptor>> {
        let raw = descriptors.get_raw(index)?;
        if raw.is_null() {
            return None;
        }
        // SAFETY: Caller guarantees `descriptors` holds valid CF objects and `raw` is non-null.
        if unsafe { CFGetTypeID(raw) } != desc_ty {
            return None;
        }
        // SAFETY: `raw` matched `CTFontDescriptor::cf_type_id()`; `get_raw` follows the Get Rule.
        unsafe { CfRef::from_get_rule(raw.cast::<CTFontDescriptor>()) }
    }

    fn url_from_attr(value: Option<CfRef<CFType>>) -> Option<CfRef<CFURL>> {
        let value = value?;
        // SAFETY: `CFURL::cf_type_id()` is the exact `CFTypeID` for `CFURL`.
        unsafe { cf_downcast::<CFURL>(value, CFURL::cf_type_id()) }
    }

    fn descriptor_ps_name(desc: &CTFontDescriptor) -> Option<String> {
        // SAFETY: `kCTFontNameAttribute` is a valid CoreText attribute key global.
        let value = unsafe { desc.copy_attribute(kCTFontNameAttribute) }?;
        // SAFETY: `CFStringGetTypeID` has no preconditions.
        let string_ty = unsafe { CFStringGetTypeID() };
        // SAFETY: `string_ty` is the exact `CFTypeID` for `CFString`.
        let cf_str = unsafe { cf_downcast::<CFString>(value, string_ty) }?;
        Some(cf_str.to_string_utf8())
    }

    struct FaceExpect {
        num_glyphs: u16,
        upem: u16,
        want_ps: Option<String>,
        instance_ps: Vec<String>,
        cmap_probes: Vec<(u16, u16)>,
    }

    impl FaceExpect {
        fn from_font(font: &FontRef<'_>) -> Option<Self> {
            let num_glyphs = font.maxp().ok()?.num_glyphs;
            let upem = font.head().ok()?.units_per_em;
            let name = font.name().ok();
            let want_ps = name
                .and_then(|n| n.get(name_id::POSTSCRIPT_NAME))
                .filter(|s| !s.is_empty());
            let mut instance_ps = Vec::new();
            if let (Some(name), Ok(Some(fvar))) = (name, font.fvar()) {
                for inst in fvar.instances() {
                    let Some(ps) = inst
                        .postscript_name_id
                        .and_then(|id| name.get(id))
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    if want_ps.as_deref() != Some(ps.as_str())
                        && !instance_ps.iter().any(|seen| seen == &ps)
                    {
                        instance_ps.push(ps);
                    }
                }
            }
            let mut cmap_probes = Vec::new();
            if let Ok(cmap) = font.cmap() {
                for ch in ['中', '繁', '文', '一', 'A', '0'] {
                    if let Some(gid) = cmap.map(ch).map(|g| g.to_u16()).filter(|&g| g != 0) {
                        cmap_probes.push((ch as u16, gid));
                        if cmap_probes.len() == 4 {
                            break;
                        }
                    }
                }
            }
            Some(Self {
                num_glyphs,
                upem,
                want_ps,
                instance_ps,
                cmap_probes,
            })
        }
    }

    fn ct_font_is_hvgl_only(font: &CTFont) -> bool {
        let Some(tables) = font.copy_available_tables(CTFontTableOptions::NoOptions) else {
            return false;
        };
        let mut has_hvgl = false;
        for i in 0..tables.len() {
            // `CTFontCopyAvailableTables` packs `u32` table tags zero-extended into pointer slots.
            let Some(tag) = tables
                .get_raw(i)
                .and_then(|raw| u32::try_from(raw.addr()).ok())
            else {
                continue;
            };
            match tag {
                kCTFontTableHvgl => has_hvgl = true,
                kCTFontTableGlyf | kCTFontTableCFF | kCTFontTableCFF2 => return false,
                _ => {}
            }
        }
        has_hvgl
    }

    fn font_matches_face(probe: &CTFont, exp: &FaceExpect) -> bool {
        if !ct_font_is_hvgl_only(probe)
            || usize::try_from(probe.glyph_count()).ok() != Some(usize::from(exp.num_glyphs))
            || probe.units_per_em() != u32::from(exp.upem)
        {
            return false;
        }
        exp.cmap_probes.iter().all(|&(unit, expected_gid)| {
            let mut g = [0u16];
            probe.glyphs_for_characters(&[unit], &mut g) && g[0] == expected_gid
        })
    }

    fn descriptor_matches_face(desc: &CTFontDescriptor, exp: &FaceExpect) -> bool {
        CTFont::with_font_descriptor(desc, 0.0, None).is_some_and(|p| font_matches_face(&p, exp))
    }

    /// Selects a descriptor matching `exp` and reports whether it came from an `fvar` named
    /// instance fallback (so the caller resets all variable axes explicitly).
    ///
    /// # Safety
    ///
    /// `descriptors` must hold valid CoreFoundation objects.
    unsafe fn select_from_array(
        descriptors: &CFArray,
        index: u32,
        exp: &FaceExpect,
        allow_index_fallback: bool,
    ) -> Option<(CfRef<CTFontDescriptor>, bool)> {
        let len = descriptors.len();
        if len == 0 {
            return None;
        }
        let desc_ty = CTFontDescriptor::cf_type_id();
        let at = |i: usize| {
            // SAFETY: Forwarded from caller; `desc_ty` is `CTFontDescriptor::cf_type_id()`.
            unsafe { descriptor_at(descriptors, i, desc_ty) }
        };
        let idx = index as usize;
        if let Some(want) = exp.want_ps.as_deref() {
            if let Some(desc) = at(idx)
                && descriptor_ps_name(&desc).as_deref() == Some(want)
                && descriptor_matches_face(&desc, exp)
            {
                return Some((desc, false));
            }
            if let Some(desc) = (0..len).filter(|&i| i != idx).find_map(|i| {
                let desc = at(i)?;
                (descriptor_ps_name(&desc).as_deref() == Some(want)
                    && descriptor_matches_face(&desc, exp))
                .then_some(desc)
            }) {
                return Some((desc, false));
            }
        } else if allow_index_fallback
            && let Some(desc) = at(idx).filter(|desc| descriptor_matches_face(desc, exp))
        {
            return Some((desc, false));
        }
        if exp.instance_ps.is_empty() {
            return None;
        }
        (0..len).find_map(|i| {
            let desc = at(i)?;
            let ps = descriptor_ps_name(&desc)?;
            (exp.instance_ps.iter().any(|cand| cand == &ps) && descriptor_matches_face(&desc, exp))
                .then_some((desc, true))
        })
    }

    fn select_direct_from_url(url: &CfRef<CFURL>, want: &str, exp: &FaceExpect) -> Option<CfRef<CTFontDescriptor>> {
        let cf_name = CFString::from_str(want);
        let vals = [url.as_type_ref(), cf_name.as_type_ref()];
        // SAFETY: `kCTFontURLAttribute` and `kCTFontNameAttribute` are static CoreText attribute
        // keys expecting `CFURL` and `CFString`; both values stay live for `from_pairs`.
        let desc = unsafe {
            let keys = [kCTFontURLAttribute.cast(), kCTFontNameAttribute.cast()];
            CTFontDescriptor::with_attributes(&CFDictionary::from_pairs(&keys, &vals))
        }?;
        let probe = CTFont::with_font_descriptor(&desc, 0.0, None)?;
        if probe.copy_post_script_name()?.to_string_utf8() != want { return None; }
        // SAFETY: `probe` is live and `kCTFontURLAttribute` is a read-only attribute key.
        let probe_url = url_from_attr(unsafe { probe.copy_attribute(kCTFontURLAttribute) })?;
        (probe_url.cf_equal(url) && font_matches_face(&probe, exp)).then_some(desc)
    }

    fn select_from_url(
        url: &CfRef<CFURL>,
        index: u32,
        exp: &FaceExpect,
        allow_index_fallback: bool,
    ) -> Option<(CfRef<CTFontDescriptor>, bool)> {
        if let Some(desc) = exp.want_ps.as_deref().and_then(|w| select_direct_from_url(url, w, exp)) {
            return Some((desc, false));
        }
        let descriptors = create_font_descriptors_from_url(url)?;
        // SAFETY: `create_font_descriptors_from_url` returns `CTFontDescriptor` elements.
        unsafe { select_from_array(&descriptors, index, exp, allow_index_fallback) }
    }

    fn push_url(
        urls: &mut Vec<CfRef<CFURL>>,
        tried: Option<&CfRef<CFURL>>,
        url: Option<CfRef<CFURL>>,
    ) {
        let Some(url) = url else {
            return;
        };
        if tried.is_some_and(|t| t.cf_equal(&url)) || urls.iter().any(|u| u.cf_equal(&url)) {
            return;
        }
        urls.push(url);
    }

    fn push_matching_urls(
        desc: &CTFontDescriptor,
        urls: &mut Vec<CfRef<CFURL>>,
        tried: Option<&CfRef<CFURL>>,
    ) {
        // SAFETY: `desc` is valid and `None` omits mandatory attributes.
        let matches = unsafe { desc.matching_font_descriptors(None) };
        let Some(matches) = matches else {
            return;
        };
        let desc_ty = CTFontDescriptor::cf_type_id();
        for i in 0..matches.len() {
            // SAFETY: `matching_font_descriptors` returns `CTFontDescriptor` elements;
            // `desc_ty` is `CTFontDescriptor::cf_type_id()`.
            let matched = unsafe { descriptor_at(&matches, i, desc_ty) };
            let Some(matched) = matched else {
                continue;
            };
            // SAFETY: `kCTFontURLAttribute` is a valid CoreText attribute key global.
            let attr = unsafe { matched.copy_attribute(kCTFontURLAttribute) };
            push_url(urls, tried, url_from_attr(attr));
        }
    }

    pub(super) fn system_han_fallback_urls() -> Vec<CfRef<CFURL>> {
        let mut urls = Vec::new();
        let Some(ui_font) = CTFont::new_ui_font_for_language(CTFontUIFontType::System, 0.0, None)
        else {
            return urls;
        };
        let sample = CFString::from_str("中");
        // `"中"` (U+4E2D) is a single BMP UTF-16 code unit.
        let range = CFRange::new(0, 1);
        for code in HAN_FALLBACK_LANGS {
            let lang = CFString::from_str(code);
            let Some(fallback) = ui_font.for_string_with_language(&sample, range, Some(&lang))
            else {
                continue;
            };
            // SAFETY: `kCTFontURLAttribute` is a valid CoreText attribute key global.
            let attr = unsafe { fallback.copy_attribute(kCTFontURLAttribute) };
            push_url(&mut urls, None, url_from_attr(attr));
        }
        urls
    }

    fn discover_candidate_urls(
        font_ref: &FontRef<'_>,
        want_ps: Option<&str>,
        tried: Option<&CfRef<CFURL>>,
    ) -> Vec<CfRef<CFURL>> {
        let mut urls = Vec::new();
        for url in system_han_fallback_urls() {
            push_url(&mut urls, tried, Some(url));
        }
        if let Some(ps) = want_ps {
            let cf_ps = CFString::from_str(ps);
            if let Some(query) = CTFontDescriptor::with_name_and_size(&cf_ps, 0.0) {
                push_matching_urls(&query, &mut urls, tried);
            }
        }
        let mut families: Vec<String> = Vec::new();
        let mut push_family = |fam: &str| {
            if !fam.is_empty() && !families.iter().any(|seen| seen == fam) {
                families.push(fam.to_owned());
            }
        };
        if let Ok(name) = font_ref.name() {
            for id in [name_id::TYPO_FAMILY, name_id::FAMILY] {
                if let Some(fam) = name.get(id) {
                    push_family(&fam);
                    let trimmed = fam.trim_start_matches('.');
                    push_family(trimmed);
                    if fam.contains("PingFang UI") {
                        push_family("PingFang");
                        push_family(&trimmed.replace("PingFang UI", "PingFang"));
                    }
                }
            }
        }
        for fam in PINGFANG_FAMILIES {
            push_family(fam);
        }
        for fam in &families {
            let cf_fam = CFString::from_str(fam);
            // SAFETY: `kCTFontFamilyNameAttribute` is a valid static `CFStringRef` expecting a
            // `CFString` value, and `cf_fam` stays alive for `from_pairs`.
            let attrs = unsafe {
                CFDictionary::from_pairs(
                    &[kCTFontFamilyNameAttribute.cast()],
                    &[cf_fam.as_type_ref()],
                )
            };
            // SAFETY: `attrs` maps `kCTFontFamilyNameAttribute` to a valid `CFString`.
            let query = unsafe { CTFontDescriptor::with_attributes(&attrs) };
            if let Some(query) = query {
                push_matching_urls(&query, &mut urls, tried);
            }
        }
        urls
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[cfg_attr(not(all(test, target_os = "macos")), allow(dead_code))]
    pub(super) enum ResolutionTier {
        Data,
        BlobPathUrl,
        DiscoveredUrl,
    }

    fn resolve_base_descriptor(
        blob: &FontBlob,
        index: u32,
        font_ref: &FontRef<'_>,
        exp: &FaceExpect,
    ) -> Option<(CfRef<CTFontDescriptor>, bool, ResolutionTier)> {
        if let Some(data) = apple_cf::font_data(blob)
            && let Some(descriptors) = create_font_descriptors_from_data(&data)
        {
            // SAFETY: `create_font_descriptors_from_data` returns `CTFontDescriptor` elements.
            let found = unsafe { select_from_array(&descriptors, index, exp, true) };
            if let Some((desc, inst)) = found {
                return Some((desc, inst, ResolutionTier::Data));
            }
        }
        // System-reserved collections such as `PingFangUI.ttc` return 0 descriptors from in-memory
        // `CFData`, so fall back to enumerating the backing file URL when cached.
        let tried_url = blobs::path_for_blob(blob.id()).and_then(|path| {
            let bytes = path.as_os_str().as_encoded_bytes();
            (!bytes.is_empty() && !bytes.contains(&0))
                .then(|| CFURL::from_file_system_representation(bytes, false))
                .flatten()
        });
        if let Some(url) = tried_url.as_ref()
            && let Some((desc, inst)) = select_from_url(url, index, exp, true)
        {
            return Some((desc, inst, ResolutionTier::BlobPathUrl));
        }
        if exp.want_ps.is_none() && exp.instance_ps.is_empty() {
            return None;
        }
        discover_candidate_urls(font_ref, exp.want_ps.as_deref(), tried_url.as_ref())
            .into_iter()
            .find_map(|url| select_from_url(&url, index, exp, false))
            .map(|(desc, inst)| (desc, inst, ResolutionTier::DiscoveredUrl))
    }

    fn user_axis_values(
        font: &FontRef<'_>,
        coords: &[i16],
        include_defaults: bool,
    ) -> Vec<(u32, f32)> {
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
                    if include_defaults {
                        let value = axis.default_value.to_f32();
                        return value.is_finite().then_some((axis.tag.to_u32(), value));
                    }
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

    fn open_descriptor_inner(
        blob: &FontBlob,
        index: u32,
        font_ref: &FontRef<'_>,
        coords: &[i16],
    ) -> Option<(CfRef<CTFontDescriptor>, ResolutionTier)> {
        rune_objc::autoreleasepool(|| {
            let exp = FaceExpect::from_font(font_ref)?;
            let (base, matched_fvar_instance_fallback, tier) =
                resolve_base_descriptor(blob, index, font_ref, &exp)?;
            if !matched_fvar_instance_fallback && !coords.iter().any(|&c| c != 0) {
                return Some((base, tier));
            }
            let axes = user_axis_values(font_ref, coords, matched_fvar_instance_fallback);
            if axes.is_empty() {
                return Some((base, tier));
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
            let attrs = unsafe {
                CFDictionary::from_pairs(
                    &[kCTFontVariationAttribute.cast()],
                    &[variation.as_type_ref()],
                )
            };
            // SAFETY: `base` is valid and `attrs` maps `kCTFontVariationAttribute` to a valid
            // variation dictionary.
            let varied = unsafe { base.copy_with_attributes(&attrs) };
            let desc = if matched_fvar_instance_fallback {
                // Fail closed if resetting a named `fvar` instance's axes fails.
                varied?
            } else {
                varied.unwrap_or(base)
            };
            Some((desc, tier))
        })
    }

    pub(super) fn open_descriptor(
        blob: &FontBlob,
        index: u32,
        font_ref: &FontRef<'_>,
        coords: &[i16],
    ) -> Option<CfRef<CTFontDescriptor>> {
        open_descriptor_inner(blob, index, font_ref, coords).map(|(desc, _)| desc)
    }

    #[cfg(test)]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(super) fn resolve_descriptor_tier(
        blob: &FontBlob,
        index: u32,
        font_ref: &FontRef<'_>,
        coords: &[i16],
    ) -> Option<ResolutionTier> {
        open_descriptor_inner(blob, index, font_ref, coords).map(|(_, tier)| tier)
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
        let Some(desc) = faces.get(job.blob.id(), job.index, job.coords, || {
            open_descriptor(job.blob, job.index, job.font, job.coords)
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
        let (gray, bg) = crate::raster::macos::hvgl_raster_colors(job.smooth, job.lum);
        let mut data = vec![bg; len];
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
        context.set_gray_fill_color(gray as CGFloat, 1.0);
        // CoreGraphics bitmap context is y-up from bottom-left; memory row 0 is the top row (`y1`).
        ct_font.draw_glyphs(&[glyph], &[CGPoint::new(-x0 + px, -y0 + py)], &context);
        drop(context);
        crate::raster::macos::recover_hvgl_coverage(&mut data, gray, bg);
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

mod bounds;
pub use bounds::average_glyph_y_midpoint_em;
pub use platform::Faces;
pub(crate) use platform::rasterize_alpha;

#[cfg(test)]
#[path = "apple_hvgl_tests.rs"]
mod tests;
