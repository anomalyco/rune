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
    use rune_objc::cf::{CFDictionary, CFNumber, CFString, CFStringGetTypeID};
    use rune_objc::core_graphics::{CGColorSpace, CGContext, CGImageAlphaInfo};
    use rune_objc::core_text::{
        CTFont, CTFontDescriptor, CTFontOrientation, create_font_descriptors_from_data,
        kCTFontNameAttribute, kCTFontVariationAttribute,
    };
    use rune_objc::{CGAffineTransform, CGFloat, CGPoint, CfRef};
    use rune_svg::Placement;

    use super::{HvglRaster, Job, is_hvgl_only};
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

    fn descriptor_ps_name(desc: &CTFontDescriptor) -> Option<String> {
        // SAFETY: `kCTFontNameAttribute` is a valid CoreText attribute key global.
        let value = unsafe { desc.copy_attribute(kCTFontNameAttribute) }?;
        // SAFETY: `CFStringGetTypeID` has no preconditions.
        let string_ty = unsafe { CFStringGetTypeID() };
        if value.type_id() != string_ty {
            return None;
        }
        // SAFETY: `value.type_id()` matched `CFStringGetTypeID()`.
        let cf_str = unsafe { value.cast::<CFString>() };
        Some(cf_str.to_string_utf8())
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
        blob: &FontBlob,
        index: u32,
        font_ref: &FontRef<'_>,
        coords: &[i16],
    ) -> Option<CfRef<CTFontDescriptor>> {
        let data = apple_cf::font_data(blob)?;
        let descriptors = create_font_descriptors_from_data(&data)?;
        let at = |i: usize| -> Option<CfRef<CTFontDescriptor>> {
            let raw = descriptors.get_raw(i)?;
            // SAFETY: `create_font_descriptors_from_data` returns `CTFontDescriptor` elements;
            // `CFArray::get_raw` follows the Get Rule.
            unsafe { CfRef::from_get_rule(raw.cast::<CTFontDescriptor>()) }
        };
        let want_ps = font_ref
            .name()
            .ok()
            .and_then(|n| n.get(name_id::POSTSCRIPT_NAME))
            .filter(|s| !s.is_empty());
        let at_idx = at(index as usize);
        let base = match want_ps.as_deref() {
            Some(want) => {
                if let Some(desc) = at_idx
                    && descriptor_ps_name(&desc).as_deref() == Some(want)
                {
                    Some(desc)
                } else {
                    (0..descriptors.len())
                        .filter(|&i| i != index as usize)
                        .find_map(|i| {
                            at(i).filter(|d| descriptor_ps_name(d).as_deref() == Some(want))
                        })
                }
            }
            None => at_idx,
        }?;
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

    fn sfnt(tags_list: &[[u8; 4]]) -> Vec<u8> {
        let mut sorted = tags_list.to_vec();
        sorted.sort();
        let mut out = vec![0x00, 0x01, 0x00, 0x00];
        out.extend_from_slice(&(sorted.len() as u16).to_be_bytes());
        out.extend_from_slice(&[0u8; 6]);
        let mut offset = (12 + sorted.len() * 16) as u32;
        for tag in &sorted {
            out.extend_from_slice(tag);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&offset.to_be_bytes());
            out.extend_from_slice(&4u32.to_be_bytes());
            offset += 4;
        }
        out.resize(offset as usize, 0);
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

    #[cfg(all(target_os = "macos", not(target_family = "wasm")))]
    #[test]
    fn system_pingfang_hvgl_rasterizes_and_bypasses_outline_store() {
        let mut faces = Faces::default();
        let mut tested = false;
        for path in crate::fonts::system_fonts::system_font_files(&["pingfang"]) {
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let count = rune_font::face_count(&bytes).unwrap_or(0);
            let blob = FontBlob::from_vec(bytes);
            for index in 0..count {
                let Ok(font_ref) = FontRef::from_index(blob.as_ref(), index) else {
                    continue;
                };
                if !is_hvgl_only(&font_ref) {
                    continue;
                }
                let Ok(cmap) = font_ref.cmap() else { continue };
                let Some(gid_sc) = cmap.map('中').map(|g| g.to_u16()).filter(|&g| g != 0) else {
                    continue;
                };
                let Some(gid_tc) = cmap.map('繁').map(|g| g.to_u16()).filter(|&g| g != 0) else {
                    continue;
                };
                let face = crate::atlas::place::Face {
                    font: crate::fonts::blob::FontData::new(blob.clone(), index),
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
                for (ch, gid) in [('中', gid_sc), ('繁', gid_tc)] {
                    let HvglRaster::Bitmap(alpha, at) = rasterize_alpha(
                        &mut faces,
                        &Job {
                            blob: &blob,
                            index,
                            font: &font_ref,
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
                        panic!("expected alpha mask for {ch} (gid {gid})");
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
                                blob: &blob,
                                index,
                                font: &font_ref,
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
        }
    }
}
