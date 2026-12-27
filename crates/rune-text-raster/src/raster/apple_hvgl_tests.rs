use super::*;
use crate::raster::macos::{WHITE_BUCKET, hvgl_raster_colors, recover_hvgl_coverage};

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
            lum: WHITE_BUCKET,
        },
    );
    assert!(matches!(res, HvglRaster::Failed));
    assert_eq!(faces.heap_bytes(), 0);
}

#[test]
fn luminance_bucket_colors_and_coverage_recovery() {
    use crate::raster::macos::smoothing::{Smoothing, luminance_bucket, radius_for_bucket};
    use rune_core::color::{Color, hex};

    // Unsmoothed rasters always draw white on black regardless of bucket.
    for lum in 0..=6 {
        assert_eq!(hvgl_raster_colors(false, lum), (1.0, 0));
    }

    // Smoothed rasters choose one representative gray per CoreGraphics luminance bucket,
    // drawing dark buckets (0..=1) on white and lighter buckets (2..=4) on black.
    let expected = [
        (0u8, 0.0f64, 255u8),
        (1, 0.5, 255),
        (2, 0.75, 0),
        (3, 0.875, 0),
        (4, 1.0, 0),
    ];
    for (lum, want_gray, want_bg) in expected {
        let (gray, bg) = hvgl_raster_colors(true, lum);
        assert_eq!(gray, want_gray);
        assert_eq!(bg, want_bg);

        // Each gray maps back to its own CoreGraphics luminance bucket under sRGB and gamma 2.2.
        let srgb_lin = if gray <= 0.04045 {
            gray / 12.92
        } else {
            ((gray + 0.055) / 1.055).powf(2.4)
        };
        assert_eq!(luminance_bucket([srgb_lin; 3]), lum, "sRGB bucket for gray {gray}");
        let g22_lin = gray.powf(2.2);
        assert_eq!(luminance_bucket([g22_lin; 3]), lum, "gamma-2.2 bucket for gray {gray}");

        // Endpoints: untouched background recovers 0, full fill recovers 255.
        let fg_round = (gray * 255.0).round() as u8;
        let fg_floor = (gray * 255.0).floor() as u8;
        let mut endpoints = vec![bg, fg_round, fg_floor];
        recover_hvgl_coverage(&mut endpoints, gray, bg);
        assert_eq!(endpoints[0], 0, "bucket {lum} background");
        assert_eq!(endpoints[1], 255, "bucket {lum} rounded fill");
        assert_eq!(endpoints[2], 255, "bucket {lum} floored fill");

        // Simulated 8-bit DeviceGray composite recovers alpha monotonically within 2/255.
        let mut buf: Vec<u8> = (0..=255u16)
            .map(|a| {
                let t = f64::from(a) / 255.0;
                ((1.0 - t) * f64::from(bg) + t * gray * 255.0).round() as u8
            })
            .collect();
        recover_hvgl_coverage(&mut buf, gray, bg);
        assert_eq!(buf[0], 0, "bucket {lum} a=0");
        assert_eq!(buf[255], 255, "bucket {lum} a=255");
        let mut prev = 0u8;
        for (a, &got) in buf.iter().enumerate() {
            assert!(got >= prev, "bucket {lum} non-monotonic at a={a}: {got} < {prev}");
            assert!(
                got.abs_diff(a as u8) <= 2,
                "bucket {lum} a={a} recovered {got} (diff > 2)"
            );
            prev = got;
        }
    }
    // Out-of-range buckets clamp to white (bucket 4).
    assert_eq!(hvgl_raster_colors(true, 99), (1.0, 0));

    // `Smoothing::bucket` tracks element and span colours and `radius_for_bucket` separates
    // dark from white ink at typical UI sizes so atlas entries never collide.
    let mut smoothing = Smoothing::default();
    assert_eq!(smoothing.bucket(0), 0);
    let spans = [
        crate::Span::new(0, 1).color(hex("#107c10").unwrap()),
        crate::Span::new(1, 2).color(Color::WHITE),
    ];
    smoothing.set_inks(hex("#1f2328").unwrap(), &spans);
    assert_eq!(smoothing.bucket(0), 0);
    assert_eq!(smoothing.bucket(1), 1);
    assert_eq!(smoothing.bucket(2), 4);
    assert_ne!(
        (radius_for_bucket(28.0, smoothing.bucket(0)) as f32).to_bits(),
        (radius_for_bucket(28.0, smoothing.bucket(2)) as f32).to_bits(),
    );
}

#[cfg(all(target_os = "macos", not(target_family = "wasm")))]
fn discover_pingfang_paths() -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;

    use rune_objc::cf::CFURLPathStyle;

    let mut paths = Vec::new();
    rune_objc::autoreleasepool(|| {
        for url in platform::system_han_fallback_urls() {
            if let Some(s) = url.copy_file_system_path(CFURLPathStyle::CFURLPOSIXPathStyle) {
                let path = PathBuf::from(s.to_string_utf8());
                if !path.as_os_str().is_empty() && !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
    });
    for path in crate::fonts::system_fonts::system_font_files(&["pingfang"]) {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

#[cfg(all(target_os = "macos", not(target_family = "wasm")))]
fn assert_hvgl_face(
    faces: &mut Faces,
    tier: &str,
    blob: &FontBlob,
    index: u32,
    font_ref: &FontRef<'_>,
    gid_zhong: u16,
    samples: &[(char, u16)],
    space_gid: Option<u16>,
) {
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
    for &(ch, gid) in samples {
        let HvglRaster::Bitmap(alpha, at) = rasterize_alpha(
            faces,
            &Job {
                blob,
                index,
                font: font_ref,
                coords: &[],
                glyph: u32::from(gid),
                ppem: 20.0,
                phase_x: 0.0,
                shift_y: 0.0,
                skew: 0,
                bold: false,
                smooth: false,
                lum: WHITE_BUCKET,
            },
        ) else {
            panic!("{tier}: expected alpha mask for {ch} (gid {gid})");
        };
        assert_eq!(alpha.len(), (at.width * at.height) as usize);
        assert!(
            (10..=40).contains(&at.width),
            "{tier} {ch}: width={}",
            at.width
        );
        assert!(
            (10..=40).contains(&at.height),
            "{tier} {ch}: height={}",
            at.height
        );
        assert!((1..=36).contains(&at.top), "{tier} {ch}: top={}", at.top);
        assert!(
            (-10..=16).contains(&at.left),
            "{tier} {ch}: left={}",
            at.left
        );
        assert!(
            alpha.iter().any(|&v| v > 128),
            "{tier} {ch}: expected ink pixels"
        );
    }
    if let Some(space) = space_gid {
        assert!(matches!(
            rasterize_alpha(
                faces,
                &Job {
                    blob,
                    index,
                    font: font_ref,
                    coords: &[],
                    glyph: u32::from(space),
                    ppem: 20.0,
                    phase_x: 0.0,
                    shift_y: 0.0,
                    skew: 0,
                    bold: false,
                    smooth: false,
                    lum: WHITE_BUCKET,
                },
            ),
            HvglRaster::Empty
        ));
    }
    for smoothing in [crate::FontSmoothing::Off, crate::FontSmoothing::Windfoil] {
        let mut atlas = crate::atlas::Atlas::new();
        let mut out = Vec::new();
        let placed = raster.push_glyph_atlas(
            &mut atlas,
            smoothing,
            &face,
            &[],
            u32::from(gid_zhong),
            [4.0, 20.0],
            1.0,
            0,
            0,
            &mut out,
        );
        let crate::atlas::place::Placed::Atlas(glyph, _) = placed else {
            panic!("{tier}: expected Placed::Atlas for '中' under {smoothing:?}");
        };
        assert_eq!(
            out.len(),
            1,
            "{tier}: expected one quad under {smoothing:?}"
        );
        assert!(glyph.w > 0 && glyph.h > 0 && !glyph.lcd);
        assert!(
            atlas
                .map
                .values()
                .any(|r| matches!(r, crate::atlas::fill::Residency::Uploaded(_))),
            "{tier}: expected Residency::Uploaded entry under {smoothing:?}"
        );
    }
}

#[cfg(all(target_os = "macos", not(target_family = "wasm")))]
#[test]
fn system_pingfang_hvgl_rasterizes_and_bypasses_outline_store() {
    const SAMPLE: &str = "中文测试繁";
    let sample_count = SAMPLE.chars().count();
    let mut faces = Faces::default();
    let mut saw_hvgl_face = false;
    let mut tested = false;
    for path in discover_pingfang_paths() {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let count = rune_font::face_count(&bytes).unwrap_or(0);
        let vec_blob = FontBlob::from_vec(bytes);
        let mut cached_blob: Option<FontBlob> = None;
        let mut data_empty_file: Option<bool> = None;
        let mut tested_in_file = 0usize;
        for index in 0..count {
            let Ok(font_ref) = FontRef::from_index(vec_blob.as_ref(), index) else {
                continue;
            };
            if !is_hvgl_only(&font_ref) {
                continue;
            }
            let Ok(cmap) = font_ref.cmap() else { continue };
            let Some(gid_zhong) = cmap.map('中').map(|g| g.to_u16()).filter(|&g| g != 0) else {
                continue;
            };
            saw_hvgl_face = true;
            let samples: Vec<(char, u16)> = SAMPLE
                .chars()
                .filter_map(|ch| {
                    cmap.map(ch)
                        .map(|g| g.to_u16())
                        .filter(|&g| g != 0)
                        .map(|g| (ch, g))
                })
                .collect();
            if samples.len() != sample_count {
                continue;
            }
            let cached = cached_blob.get_or_insert_with(|| {
                let loaded = crate::fonts::system_fonts::blobs::load_blob(&path)
                    .expect("load_blob for readable hvgl font");
                assert_eq!(
                    crate::fonts::system_fonts::blobs::path_for_blob(loaded.id()).as_deref(),
                    Some(path.as_path()),
                    "cached blob must retain its source path for URL fallback"
                );
                loaded
            });
            let data_empty = *data_empty_file.get_or_insert_with(|| {
                rune_objc::autoreleasepool(|| {
                    crate::raster::apple_cf::font_data(&vec_blob)
                        .and_then(|d| rune_objc::core_text::create_font_descriptors_from_data(&d))
                        .is_none_or(|a| a.is_empty())
                })
            });
            let cached_ref = FontRef::from_index(cached.as_ref(), index)
                .unwrap_or_else(|e| panic!("cached-path: parse face {index}: {e:?}"));
            if data_empty {
                assert_eq!(
                    platform::resolve_descriptor_tier(cached, index, &cached_ref, &[]),
                    Some(platform::ResolutionTier::BlobPathUrl),
                    "{} face {index}: expected BlobPathUrl when CFData returns no descriptors",
                    path.display()
                );
                assert_eq!(
                    platform::resolve_descriptor_tier(&vec_blob, index, &font_ref, &[]),
                    Some(platform::ResolutionTier::DiscoveredUrl),
                    "{} face {index}: expected DiscoveredUrl when CFData returns no descriptors",
                    path.display()
                );
            } else {
                assert_eq!(
                    platform::resolve_descriptor_tier(&vec_blob, index, &font_ref, &[]),
                    Some(platform::ResolutionTier::Data),
                    "{} face {index}: expected Data when CFData returns descriptors",
                    path.display()
                );
            }
            let space_gid = cmap.map(' ').map(|g| g.to_u16()).filter(|&g| g != 0);
            for (tier, blob) in [("cached-path", &*cached), ("in-memory", &vec_blob)] {
                let tier_ref = FontRef::from_index(blob.as_ref(), index)
                    .unwrap_or_else(|e| panic!("{tier}: parse face {index}: {e:?}"));
                assert_hvgl_face(
                    &mut faces, tier, blob, index, &tier_ref, gid_zhong, &samples, space_gid,
                );
            }
            tested = true;
            tested_in_file += 1;
            if tested_in_file >= 4 {
                break;
            }
        }
    }
    assert!(
        !saw_hvgl_face || tested,
        "saw an hvgl-only Han face without exercising all assertions"
    );
    if tested {
        assert!(faces.heap_bytes() > 0);
        faces.clear();
        assert_eq!(faces.heap_bytes(), 0);
    }
}

#[cfg(all(target_os = "macos", not(target_family = "wasm")))]
#[test]
fn system_pingfang_ui_and_hidden_weights_increase_ink() {
    let path = std::path::Path::new(
        "/System/Library/PrivateFrameworks/FontServices.framework/Resources/Reserved/PingFangUI.ttc",
    );
    if !path.exists() {
        return;
    }
    let blob =
        crate::fonts::system_fonts::blobs::load_blob(path).expect("load_blob for PingFangUI.ttc");
    if rune_font::face_count(blob.as_ref()).unwrap_or(0) <= 25 {
        return;
    }
    let mut faces = Faces::default();
    let mut norm = Vec::new();
    let mut raw = Vec::new();
    let mut ink_at = |index: u32, ch: char, wght: f32| -> Option<(Vec<i16>, u64)> {
        let font = FontRef::from_index(blob.as_ref(), index).ok()?;
        if !is_hvgl_only(&font) {
            return None;
        }
        let gid = font.cmap().ok()?.map(ch)?.to_u16();
        assert_ne!(gid, 0, "face {index} missing {ch}");
        font.normalize_coords(&[(tags::WGHT, wght)], &mut norm)
            .unwrap_or_else(|e| panic!("face {index} wght {wght}: {e:?}"));
        raw.clear();
        raw.extend(norm.iter().map(|c| c.to_raw()));
        let HvglRaster::Bitmap(alpha, _) = rasterize_alpha(
            &mut faces,
            &Job {
                blob: &blob,
                index,
                font: &font,
                coords: &raw,
                glyph: u32::from(gid),
                ppem: 20.0,
                phase_x: 0.0,
                shift_y: 0.0,
                skew: 0,
                bold: false,
                smooth: false,
                lum: WHITE_BUCKET,
            },
        ) else {
            panic!("face {index} {ch} wght {wght}: expected alpha mask");
        };
        Some((raw.clone(), alpha.iter().map(|&v| u64::from(v)).sum()))
    };

    for ch in ['永', '繁'] {
        for index in [1u32, 25] {
            let Some((_, i400)) = ink_at(index, ch, 400.0) else {
                return;
            };
            let (_, i600) = ink_at(index, ch, 600.0).unwrap();
            let (_, i700) = ink_at(index, ch, 700.0).unwrap();
            let (_, i800) = ink_at(index, ch, 800.0).unwrap();
            assert!(
                i400 < i600 && i600 < i700 && i700 < i800,
                "face {index} {ch}: expected strict ink growth, got {i400}, {i600}, {i700}, {i800}"
            );
        }
        for wght in [400.0, 600.0] {
            let Some((vis_coords, vis_ink)) = ink_at(21, ch, wght) else {
                return;
            };
            let (hid_coords, hid_ink) = ink_at(25, ch, wght).unwrap();
            assert_eq!(vis_coords, hid_coords, "{ch} wght {wght}: coords mismatch");
            assert_eq!(vis_ink, hid_ink, "{ch} wght {wght}: visible vs hidden ink mismatch");
        }
    }
}

#[cfg(all(target_os = "macos", not(target_family = "wasm")))]
#[test]
fn system_pingfang_smoothed_dark_text_is_lighter_than_white_text() {
    let mut faces = Faces::default();
    for path in discover_pingfang_paths() {
        let Some(blob) = crate::fonts::system_fonts::blobs::load_blob(&path) else {
            continue;
        };
        let count = rune_font::face_count(blob.as_ref()).unwrap_or(0);
        for index in 0..count {
            let Ok(font) = FontRef::from_index(blob.as_ref(), index) else {
                continue;
            };
            if !is_hvgl_only(&font) {
                continue;
            }
            let Ok(cmap) = font.cmap() else { continue };
            let Some(gid) = cmap.map('中').map(|g| g.to_u16()).filter(|&g| g != 0) else {
                continue;
            };
            let mut raster = |smooth: bool, lum: u8| {
                let HvglRaster::Bitmap(alpha, _) = rasterize_alpha(
                    &mut faces,
                    &Job {
                        blob: &blob,
                        index,
                        font: &font,
                        coords: &[],
                        glyph: u32::from(gid),
                        ppem: 28.0,
                        phase_x: 0.0,
                        shift_y: 0.0,
                        skew: 0,
                        bold: false,
                        smooth,
                        lum,
                    },
                ) else {
                    panic!("expected alpha mask for '中' smooth={smooth} lum={lum}");
                };
                alpha
            };
            let dark_smooth = raster(true, 0);
            let white_smooth = raster(true, WHITE_BUCKET);
            let dark_ink: u64 = dark_smooth.iter().map(|&v| u64::from(v)).sum();
            let white_ink: u64 = white_smooth.iter().map(|&v| u64::from(v)).sum();
            assert!(
                dark_ink < white_ink,
                "smoothed PingFang dark ink ({dark_ink}) should be less than white ink ({white_ink})"
            );
            assert_eq!(raster(false, 0), raster(false, WHITE_BUCKET));
            return;
        }
    }
}
