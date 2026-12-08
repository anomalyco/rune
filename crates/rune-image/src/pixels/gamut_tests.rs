use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::atlas::{Backing, ImageAtlas};
use crate::mips;
use crate::pixels::Pixels;
use crate::{ColorGamut, CopyPixels};

#[test]
fn default_methods_report_srgb_gamut() {
    let mut atlas = ImageAtlas::default();

    let empty = Pixels::new();
    assert_eq!(empty.gamut(), ColorGamut::Srgb);

    let from_vec = Pixels::from_rgba(1, 1, vec![255, 0, 0, 255]);
    assert_eq!(from_vec.gamut(), ColorGamut::Srgb);
    let placed_vec = atlas.place(&from_vec, [1.0, 1.0]).unwrap();
    assert_eq!(placed_vec.gamut, ColorGamut::Srgb);
    assert!(!placed_vec.premultiplied);

    let from_shared = Pixels::from_shared(1, 1, Arc::from([255u8, 0, 0, 255]));
    assert_eq!(from_shared.gamut(), ColorGamut::Srgb);
    assert_eq!(atlas.place(&from_shared, [1.0, 1.0]).unwrap().gamut, ColorGamut::Srgb);

    let px = Pixels::new();
    px.set(1, 1, vec![255, 0, 0, 255]);
    assert_eq!(px.gamut(), ColorGamut::Srgb);
    assert_eq!(atlas.place(&px, [1.0, 1.0]).unwrap().gamut, ColorGamut::Srgb);

    px.set_shared(1, 1, Arc::from([0u8, 255, 0, 255]));
    assert_eq!(px.gamut(), ColorGamut::Srgb);
    assert_eq!(atlas.place(&px, [1.0, 1.0]).unwrap().gamut, ColorGamut::Srgb);

    let old = px.replace(1, 1, vec![0, 0, 255, 255]);
    assert!(old.is_empty(), "replacing shared buffer returns empty Vec");
    assert_eq!(px.gamut(), ColorGamut::Srgb);
    assert_eq!(atlas.place(&px, [1.0, 1.0]).unwrap().gamut, ColorGamut::Srgb);
}

#[test]
fn set_gamut_and_set_shared_gamut_tag_pixels_and_atlas_placement() {
    let mut cpu_atlas = ImageAtlas::default();
    let mut gpu_atlas = ImageAtlas::default();
    gpu_atlas.set_backing(Backing::Gpu);

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_clone = Arc::clone(&wakes);
    let wake = rune_core::live::Wake::new(Arc::new(move || {
        wakes_clone.fetch_add(1, Ordering::SeqCst);
    }));

    let px = Pixels::new();
    let _sub = px.source.subscribe(&wake);
    px.set_gamut(2, 1, vec![255, 0, 0, 255, 200, 120, 60, 255], ColorGamut::DisplayP3);
    assert_eq!(px.gamut(), ColorGamut::DisplayP3);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert!(wake.take_visible());

    let cpu_placed = cpu_atlas.place(&px, [2.0, 1.0]).unwrap();
    let gpu_placed = gpu_atlas.place(&px, [2.0, 1.0]).unwrap();
    assert_eq!(cpu_placed.gamut, ColorGamut::DisplayP3);
    assert_eq!(gpu_placed.gamut, ColorGamut::DisplayP3);
    assert!(!cpu_placed.premultiplied);
    assert!(!gpu_placed.premultiplied);

    // Malformed lengths do not displace the existing frame or gamut.
    let sig_before = px.signature();
    px.set_gamut(2, 1, vec![0; 4], ColorGamut::Srgb);
    assert_eq!(px.gamut(), ColorGamut::DisplayP3);
    assert_eq!(px.signature(), sig_before);
    assert!(!wake.visible_pending());

    // set_shared_gamut borrows caller Arc<[u8]> zero-copy and propagates DisplayP3.
    let shared: Arc<[u8]> = Arc::from([255u8, 0, 0, 255, 0, 255, 0, 255]);
    let shared_ptr = shared.as_ptr();
    px.set_shared_gamut(2, 1, Arc::clone(&shared), ColorGamut::DisplayP3);
    assert_eq!(px.gamut(), ColorGamut::DisplayP3);
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
    assert_eq!(px.with_rgba(|w, h, b| (w, h, b.as_ptr())), Some((2, 1, shared_ptr)));
    assert_eq!(cpu_atlas.place(&px, [2.0, 1.0]).unwrap().gamut, ColorGamut::DisplayP3);
    assert_eq!(gpu_atlas.place(&px, [2.0, 1.0]).unwrap().gamut, ColorGamut::DisplayP3);

    // Malformed set_shared_gamut leaves the existing shared buffer and gamut intact.
    let sig_shared = px.signature();
    px.set_shared_gamut(2, 2, Arc::from([1u8, 2, 3, 4]), ColorGamut::Srgb);
    assert_eq!(px.gamut(), ColorGamut::DisplayP3);
    assert_eq!(px.signature(), sig_shared);

    // Clearing to empty resets gamut to Srgb.
    px.set_shared_gamut(0, 0, Arc::from([0u8; 0]), ColorGamut::DisplayP3);
    assert_eq!(px.size(), (0, 0));
    assert_eq!(px.gamut(), ColorGamut::Srgb);
    assert_eq!(cpu_atlas.place(&px, [2.0, 1.0]), None);
}

#[test]
fn replace_gamut_updates_fast_and_slow_paths_and_invalidates_held() {
    let mut atlas = ImageAtlas::default();
    let px = Pixels::new();

    // Initial sRGB frame.
    let first = px.replace_gamut(2, 1, vec![255, 0, 0, 255, 0, 0, 0, 255], ColorGamut::Srgb);
    assert!(first.is_empty());
    assert_eq!(px.gamut(), ColorGamut::Srgb);
    let arc_ptr = px.rgba_arc_ptr().expect("Rgba frame holds Arc<Vec<u8>>");

    let (placed_srgb, _, held_srgb) = atlas
        .place_at_filtered_held(&px, [2.0, 1.0], None, crate::ImageFilter::Nearest)
        .unwrap();
    let held_srgb = held_srgb.expect("still image yields Held");
    assert_eq!(placed_srgb.gamut, ColorGamut::Srgb);
    assert!(atlas.can_hold(&held_srgb));

    // Fast path (no external Arc reader): same Arc pointer, previous Vec recycled, gamut flips to P3.
    let recycled = px.replace_gamut(2, 1, vec![255, 0, 0, 255, 200, 120, 60, 255], ColorGamut::DisplayP3);
    assert_eq!(recycled, vec![255, 0, 0, 255, 0, 0, 0, 255]);
    assert_eq!(px.rgba_arc_ptr(), Some(arc_ptr), "in-place fast path must reuse the Arc");
    assert_eq!(px.gamut(), ColorGamut::DisplayP3);
    assert!(!atlas.can_hold(&held_srgb), "gamut change must bump generation and invalidate Held");

    let (placed_p3, _, held_p3) = atlas
        .place_at_filtered_held(&px, [2.0, 1.0], None, crate::ImageFilter::Nearest)
        .unwrap();
    let held_p3 = held_p3.expect("still image yields Held");
    assert_eq!(placed_p3.gamut, ColorGamut::DisplayP3);
    assert!(atlas.can_hold(&held_p3));

    // Switching back via default Pixels::replace resets gamut to Srgb on the fast path.
    let recycled_p3 = px.replace(2, 1, recycled);
    assert_eq!(recycled_p3, vec![255, 0, 0, 255, 200, 120, 60, 255]);
    assert_eq!(px.rgba_arc_ptr(), Some(arc_ptr), "default replace reuses Arc");
    assert_eq!(px.gamut(), ColorGamut::Srgb);
    assert!(!atlas.can_hold(&held_p3));
    assert_eq!(atlas.place(&px, [2.0, 1.0]).unwrap().gamut, ColorGamut::Srgb);

    // Slow path: reader holds an Arc snapshot via with_rgba while replace_gamut runs.
    let slow_recycled = px.with_rgba(|w, h, snap| {
        assert_eq!((w, h), (2, 1));
        assert_eq!(snap[4..8], [0, 0, 0, 255]);
        let r = px.replace_gamut(2, 1, vec![200, 120, 60, 255, 0, 200, 0, 255], ColorGamut::DisplayP3);
        // Snapshot remains untouched while borrowed.
        assert_eq!(snap[4..8], [0, 0, 0, 255]);
        r
    }).unwrap();
    assert!(slow_recycled.is_empty(), "in-flight reader prevents reclaiming old Vec");
    assert_ne!(px.rgba_arc_ptr(), Some(arc_ptr), "slow path allocates a new Arc");
    assert_eq!(px.gamut(), ColorGamut::DisplayP3);

    // Malformed replace_gamut preserves frame and gamut.
    let bad = px.replace_gamut(2, 1, vec![9; 3], ColorGamut::Srgb);
    assert!(bad.is_empty());
    assert_eq!(px.gamut(), ColorGamut::DisplayP3);

    // Clearing via replace_gamut returns the previous Vec and resets gamut to Srgb.
    let cleared = px.replace_gamut(0, 0, Vec::new(), ColorGamut::DisplayP3);
    assert_eq!(cleared, vec![200, 120, 60, 255, 0, 200, 0, 255]);
    assert_eq!(px.gamut(), ColorGamut::Srgb);
}

#[test]
fn display_p3_to_rgba_and_copy_pixels_convert_straight_alpha_to_clamped_srgb() {
    let raw_p3: Vec<u8> = vec![
        255, 0, 0, 255,     // pure P3 red -> clamped sRGB red
        200, 120, 60, 255,  // warm P3 orange -> [213, 115, 42, 255]
        0, 200, 0, 255,     // P3 green -> [0, 204, 0, 255]
        30, 200, 220, 255,  // P3 cyan -> [0, 204, 223, 255]
        200, 120, 60, 128,  // translucent P3 orange (straight alpha; must NOT double-unpremultiply)
        128, 128, 128, 128, // translucent D65 neutral gray (must stay [128, 128, 128, 128])
        0, 0, 0, 0,         // transparent black
    ];
    let expected_srgb: Vec<u8> = vec![
        255, 0, 0, 255,
        213, 115, 42, 255,
        0, 204, 0, 255,
        0, 204, 223, 255,
        213, 115, 42, 128,
        128, 128, 128, 128,
        0, 0, 0, 0,
    ];
    // Opaque Display P3 pixels match straight_rgba_for_gamut identically.
    assert_eq!(
        mips::straight_rgba_for_gamut(&raw_p3[..16], ColorGamut::DisplayP3).as_slice(),
        &expected_srgb[..16],
    );

    let px_owned = Pixels::new();
    px_owned.set_gamut(7, 1, raw_p3.clone(), ColorGamut::DisplayP3);

    let shared: Arc<[u8]> = Arc::from(raw_p3.as_slice());
    let shared_ptr = shared.as_ptr();
    let px_shared = Pixels::new();
    px_shared.set_shared_gamut(7, 1, Arc::clone(&shared), ColorGamut::DisplayP3);

    for (label, px) in [("owned", &px_owned), ("shared", &px_shared)] {
        assert_eq!(px.gamut(), ColorGamut::DisplayP3, "{label}");
        // with_rgba and rgba() keep exposing raw unmodified Display P3 bytes paired with gamut().
        assert_eq!(px.with_rgba(|w, h, b| (w, h, b.to_vec())), Some((7, 1, raw_p3.clone())), "{label}");
        assert_eq!(px.rgba(), raw_p3, "{label}");
        // to_rgba() returns clamped straight-alpha sRGB RGBA8.
        assert_eq!(px.to_rgba(), Some((7, 1, expected_srgb.clone())), "{label}");
        // with_copy_pixels() yields owned clamped sRGB Straight bytes for DisplayP3.
        px.with_copy_pixels(|cp| match cp {
            CopyPixels::Straight { width, height, bytes } => {
                assert_eq!((width, height), (7, 1), "{label}");
                assert!(matches!(bytes, Cow::Owned(_)), "{label}: DisplayP3 copy must convert");
                assert_eq!(bytes.as_ref(), expected_srgb.as_slice(), "{label}");
            }
            CopyPixels::PremulMip0 { .. } => panic!("{label}: raw Pixels must yield Straight"),
        }).unwrap();
    }
    assert_eq!(px_shared.with_rgba(|_, _, b| b.as_ptr()), Some(shared_ptr));

    // sRGB shared buffer remains zero-copy Cow::Borrowed in with_copy_pixels().
    let px_srgb = Pixels::new();
    px_srgb.set_shared_gamut(7, 1, Arc::clone(&shared), ColorGamut::Srgb);
    assert_eq!(px_srgb.to_rgba(), Some((7, 1, raw_p3)));
    px_srgb.with_copy_pixels(|cp| match cp {
        CopyPixels::Straight { width, height, bytes } => {
            assert_eq!((width, height), (7, 1));
            assert!(matches!(bytes, Cow::Borrowed(_)), "sRGB copy must borrow zero-copy");
            assert_eq!(bytes.as_ptr(), shared_ptr);
        }
        CopyPixels::PremulMip0 { .. } => panic!("raw Pixels must yield Straight"),
    }).unwrap();
}

#[test]
fn update_rects_preserves_display_p3_gamut_on_fast_and_cow_paths() {
    let mut atlas = ImageAtlas::default();
    let px = Pixels::new();
    let initial = [200u8, 120, 60, 255].repeat(4);
    px.set_gamut(2, 2, initial.clone(), ColorGamut::DisplayP3);
    assert_eq!(atlas.place(&px, [2.0, 2.0]).unwrap().gamut, ColorGamut::DisplayP3);

    // Fast path (in-place patch on owned Rgba): keeps DisplayP3.
    let mut patched = initial.clone();
    patched[0..4].copy_from_slice(&[0, 200, 0, 255]);
    px.update_rects(2, 2, &patched, &[[0, 0, 1, 1]]);
    assert_eq!(px.gamut(), ColorGamut::DisplayP3);
    assert_eq!(atlas.place(&px, [2.0, 2.0]).unwrap().gamut, ColorGamut::DisplayP3);
    let (_, _, srgb) = px.to_rgba().unwrap();
    assert_eq!(&srgb[0..4], &[0, 204, 0, 255]);
    assert_eq!(&srgb[4..8], &[213, 115, 42, 255]);

    // COW path while a reader holds an Arc snapshot: keeps DisplayP3.
    let mut patched2 = patched.clone();
    patched2[4..8].copy_from_slice(&[255, 0, 0, 255]);
    px.with_rgba(|_, _, _| {
        px.update_rects(2, 2, &patched2, &[[1, 0, 1, 1]]);
    }).unwrap();
    assert_eq!(px.gamut(), ColorGamut::DisplayP3);
    assert_eq!(atlas.place(&px, [2.0, 2.0]).unwrap().gamut, ColorGamut::DisplayP3);

    // COW path from SharedRgba tagged DisplayP3: keeps DisplayP3.
    px.set_shared_gamut(2, 2, Arc::from(initial.as_slice()), ColorGamut::DisplayP3);
    px.update_rects(2, 2, &patched, &[[0, 0, 1, 1]]);
    assert_eq!(px.gamut(), ColorGamut::DisplayP3);
    assert_eq!(atlas.place(&px, [2.0, 2.0]).unwrap().gamut, ColorGamut::DisplayP3);
}

#[test]
fn bt2020_pixels_preserve_gamut_and_convert_to_clamped_srgb() {
    let px = Pixels::new();
    // Neutral white + BT.2020 warm orange (200, 120, 60) -> sRGB widens R and lowers G/B.
    px.set_gamut(2, 1, vec![255, 255, 255, 255, 200, 120, 60, 255], ColorGamut::Bt2020);
    assert_eq!(px.gamut(), ColorGamut::Bt2020);
    let (w, h, srgb) = px.to_rgba().unwrap();
    assert_eq!((w, h), (2, 1));
    assert_eq!(&srgb[0..4], &[255, 255, 255, 255]);
    assert!(srgb[4] > 200 && srgb[5] < 120 && srgb[6] < 60 && srgb[7] == 255, "{srgb:?}");
}
