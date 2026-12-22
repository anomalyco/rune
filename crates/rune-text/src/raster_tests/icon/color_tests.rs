use rune_core::color::Color;

use crate::icon::color::*;
use crate::icon::{Icon, IconCacheKey, IconSource, OwnedIcon};
#[cfg(feature = "svg")]
use rune_image::pixels::{Backing, ImageAtlas, Pixels};
use crate::TextSystem;

#[cfg(feature = "svg")]
/// Its left half `currentColor`, its right half its own red.
static CURRENT: Icon = Icon::svg(
    "current",
    r##"<svg viewBox="0 0 16 16"><rect width="8" height="16" fill="currentColor"/><rect x="8" width="8" height="16" fill="#ff0000"/></svg>"##,
);
#[cfg(feature = "svg")]
static OWN: Icon = Icon::svg("own", r##"<svg viewBox="0 0 16 16"><rect width="16" height="16" fill="#00ff00"/></svg>"##);
/// A colour icon that never rasterizes (an empty view box): each size caches a 0-byte None.
static BROKEN: Icon = Icon { name: "broken", view: 16.0, body: r##"<svg viewBox="0 0 0 16"><rect width="16" height="16" fill="#ff0000"/></svg>"## };

#[cfg(feature = "svg")]
fn srgb(r: u8, g: u8, b: u8) -> Color {
    let [r, g, b] = [r, g, b].map(|c| rune_core::color::srgb_decode(c as f32 / 255.0));
    Color { r, g, b, a: 1.0 }
}

#[cfg(feature = "svg")]
fn rgb_at(pixels: &Pixels, x: u32, y: u32) -> [u8; 4] {
    let (w, _) = pixels.size();
    let at = ((y * w + x) * 4) as usize;
    pixels.rgba()[at..at + 4].try_into().unwrap()
}

#[cfg(feature = "svg")]
#[test]
fn colour_icon_images_are_keyed_by_the_colour_they_depend_on() {
    let mut text = TextSystem::default();
    let blue = srgb(0x33, 0x66, 0xcc);
    let red = srgb(0xcc, 0x33, 0x00);

    let image = text.color_icon(&CURRENT, 16, blue, false).expect("current image");
    assert_eq!(rgb_at(image, 2, 8), [0x33, 0x66, 0xcc, 255], "currentColor takes the element's colour");
    assert_eq!(rgb_at(image, 12, 8), [0xff, 0, 0, 255], "its own colours stay");
    let first = image.signature();
    assert_eq!(text.raster.color_icons.images.len(), 1);

    // A hit, including a colour that differs only below 8-bit sRGB.
    let near = Color { r: blue.r + 1e-7, ..blue };
    for colour in [blue, near] {
        let again = text.color_icon(&CURRENT, 16, colour, false).expect("hit");
        assert_eq!(again.signature(), first, "a hit returns the cached image");
    }
    assert_eq!(text.raster.color_icons.images.len(), 1);

    let other = text.color_icon(&CURRENT, 16, red, false).expect("another colour");
    assert_eq!(rgb_at(other, 2, 8), [0xcc, 0x33, 0, 255]);
    assert_eq!(text.raster.color_icons.images.len(), 2, "another currentColor is another image");

    let one = text.color_icon(&CURRENT, 16, blue, true).expect("one colour");
    assert_eq!(rgb_at(one, 2, 8), [0x33, 0x66, 0xcc, 255]);
    assert_eq!(rgb_at(one, 12, 8), [0x33, 0x66, 0xcc, 255], "one colour paints its own colours too");
    assert_eq!(text.raster.color_icons.images.len(), 3, "a silhouette is not the currentColor image");

    for colour in [blue, red] {
        let own = text.color_icon(&OWN, 16, colour, false).expect("own colours");
        assert_eq!(rgb_at(own, 8, 8), [0, 0xff, 0, 255]);
    }
    assert_eq!(text.raster.color_icons.images.len(), 4, "an icon without currentColor ignores the colour");
    text.color_icon(&OWN, 16, red, true).expect("own colours, one colour");
    assert_eq!(text.raster.color_icons.images.len(), 5);
}

#[test]
fn failed_colour_icons_count_toward_an_entry_cap() {
    let mut text = TextSystem::default();
    let over = MAX_IMAGES as u32 + 10;
    for px in 1..=over {
        assert!(text.color_icon(&BROKEN, px, Color::WHITE, false).is_none());
    }
    assert_eq!(text.raster.color_icons.bytes, 0, "failures weigh nothing against the byte budget");
    // All drawn in the frame just ended: kept.
    text.raster.color_icons.begin_frame();
    assert_eq!(text.raster.color_icons.images.len(), over as usize);
    // Only one drawn in the next: the rest go.
    assert!(text.color_icon(&BROKEN, 1, Color::WHITE, false).is_none());
    text.raster.color_icons.begin_frame();
    assert_eq!(text.raster.color_icons.images.len(), 1);
    assert!(text.raster.color_icons.images.contains_key(&(IconCacheKey::Static(&BROKEN as *const Icon as usize), 1, Paint::Own, crate::icon::stroke_scale::DEFAULT_STROKE_SCALE_Q)));
}

#[test]
fn unused_images_under_both_caps_stay() {
    let mut text = TextSystem::default();
    for px in 1..=10 {
        assert!(text.color_icon(&BROKEN, px, Color::WHITE, false).is_none());
    }
    text.raster.color_icons.begin_frame();
    text.raster.color_icons.begin_frame();
    assert_eq!(text.raster.color_icons.images.len(), 10);
}

#[test]
fn color_icons_rest_evicts_unused_rasters_and_accounts_map_capacity() {
    use crate::layout::cache::hashbrown_map_bytes;
    let mut text = TextSystem::default();
    let check_gauge = |ts: &TextSystem| {
        let expected = ts
            .raster.color_icons
            .bytes
            .saturating_add(hashbrown_map_bytes(
                ts.raster.color_icons.images.capacity(),
                std::mem::size_of::<((IconCacheKey, u32, Paint, u16), Entry)>(),
            ))
            .saturating_add(hashbrown_map_bytes(
                ts.raster.color_icons.kinds.capacity(),
                std::mem::size_of::<(usize, Kind)>(),
            ))
            .saturating_add(hashbrown_map_bytes(
                ts.raster.color_icons.dynamic_kinds.capacity(),
                std::mem::size_of::<(u64, (Kind, bool))>(),
            ))
            .saturating_add(ts.raster.color_icons.docs_estimated_bytes());
        assert_eq!(ts.raster.color_icons.estimated_bytes(), expected);
        if procwatch::gauges_enabled() {
            assert_eq!(ts.raster.color_icons.gauge_bytes(), expected);
        }
    };
    check_gauge(&text);
    assert_eq!(text.raster.color_icons.estimated_bytes(), 0);

    // Static kind classification updates kinds capacity and syncs the gauge.
    let _ = text.icon_kind(&BROKEN);
    assert!(text.raster.color_icons.kinds.capacity() > 0);
    assert!(text.raster.color_icons.estimated_bytes() > 0);
    check_gauge(&text);

    // Populate raster entries and dynamic kind entries across capacity growth.
    #[cfg(feature = "svg")]
    for px in 1..=64u32 {
        assert!(text.color_icon(&OWN, px, Color::WHITE, false).is_some());
    }
    #[cfg(not(feature = "svg"))]
    for px in 1..=64u32 {
        let _ = text.color_icon(&BROKEN, px, Color::WHITE, false);
    }
    for i in 0..64u32 {
        let dyn_icon = OwnedIcon::from_parts(format!("rest-dyn-{i}"), 16.0, BROKEN.body);
        let _ = text.icon_kind_source(&IconSource::from(dyn_icon));
    }
    assert_eq!(text.raster.color_icons.images.len(), 64);
    assert_eq!(text.raster.color_icons.dynamic_kinds.len(), 64);
    #[cfg(feature = "svg")]
    assert!(text.raster.color_icons.bytes > 0);
    let peak_img_cap = text.raster.color_icons.images.capacity();
    let peak_dyn_cap = text.raster.color_icons.dynamic_kinds.capacity();
    check_gauge(&text);

    // ActiveSoft trim keeps entries even after begin_frame clears used bits.
    text.begin_frame();
    text.trim_unused();
    assert_eq!(text.raster.color_icons.images.len(), 64);
    assert_eq!(text.raster.color_icons.dynamic_kinds.len(), 64);
    check_gauge(&text);

    // Touch one raster and one dynamic icon; rest() drops everything else and shrinks maps.
    #[cfg(feature = "svg")]
    assert!(text.color_icon(&OWN, 16, Color::WHITE, false).is_some());
    #[cfg(not(feature = "svg"))]
    let _ = text.color_icon(&BROKEN, 16, Color::WHITE, false);
    let kept_dyn = OwnedIcon::from_parts("rest-dyn-kept", 16.0, BROKEN.body);
    let _ = text.icon_kind_source(&IconSource::from(kept_dyn));

    let _ = text.rest();
    assert_eq!(text.raster.color_icons.images.len(), 1);
    assert_eq!(text.raster.color_icons.dynamic_kinds.len(), 1);
    #[cfg(feature = "svg")]
    assert_eq!(text.raster.color_icons.bytes, 16 * 16 * 4);
    assert!(text.raster.color_icons.images.capacity() < peak_img_cap);
    assert!(text.raster.color_icons.dynamic_kinds.capacity() < peak_dyn_cap);
    check_gauge(&text);

    // Repeated rest() without begin_frame() preserves icons painted on the latest frame.
    let img_cap = text.raster.color_icons.images.capacity();
    let dyn_cap = text.raster.color_icons.dynamic_kinds.capacity();
    let _ = text.rest();
    assert_eq!(text.raster.color_icons.images.len(), 1);
    assert_eq!(text.raster.color_icons.dynamic_kinds.len(), 1);
    assert_eq!(text.raster.color_icons.images.capacity(), img_cap);
    assert_eq!(text.raster.color_icons.dynamic_kinds.capacity(), dyn_cap);
    check_gauge(&text);

    // After another begin_frame() with no redraws, rest() drops empty image/dynamic maps to
    // zero capacity while retaining static kinds and keeping the gauge exact.
    text.begin_frame();
    let _ = text.rest();
    assert_eq!(text.raster.color_icons.images.len(), 0);
    assert_eq!(text.raster.color_icons.images.capacity(), 0);
    assert_eq!(text.raster.color_icons.bytes, 0);
    assert_eq!(text.raster.color_icons.dynamic_kinds.len(), 0);
    assert_eq!(text.raster.color_icons.dynamic_kinds.capacity(), 0);
    let expected_kinds = if cfg!(feature = "svg") { 2 } else { 1 };
    assert_eq!(text.raster.color_icons.kinds.len(), expected_kinds);
    check_gauge(&text);
}

#[cfg(feature = "svg")]
#[test]
fn tint_sensitive_color_icons_do_not_share_compiled_docs_across_tints() {
    static FLOOD: Icon = Icon::svg(
        "flood-current",
        r##"<svg viewBox="0 0 16 16"><defs><filter id="f" x="0" y="0" width="16" height="16" filterUnits="userSpaceOnUse"><feFlood flood-color="currentColor"/></filter></defs><g filter="url(#f)"><rect width="16" height="16" fill="#000000"/></g></svg>"##,
    );
    static FALLBACK: Icon = Icon::svg(
        "url-fallback-current",
        r##"<svg viewBox="0 0 16 16"><rect width="8" height="16" fill="url(#missing) currentColor"/><rect x="8" width="8" height="16" fill="#00ff00"/></svg>"##,
    );
    static ESCAPED_FALLBACK: Icon = Icon::svg(
        "url-escaped-fallback-current",
        r##"<svg viewBox="0 0 16 16"><rect width="8" height="16" fill="url&#40;#missing) currentColor"/><rect x="8" width="8" height="16" fill="#00ff00"/></svg>"##,
    );
    static ESCAPED_CURRENT: Icon = Icon::svg(
        "escaped-current-color",
        r##"<svg viewBox="0 0 16 16"><rect width="8" height="16" fill="current&#67;olor"/><rect x="8" width="8" height="16" fill="#00ff00"/></svg>"##,
    );
    let mut text = TextSystem::default();
    let red = srgb(0xff, 0x00, 0x00);
    let blue = srgb(0x00, 0x00, 0xff);

    let f_red = text.color_icon(&FLOOD, 16, red, false).expect("flood red").clone();
    assert_eq!(rgb_at(&f_red, 8, 8), [0xff, 0x00, 0x00, 0xff]);
    let f_blue = text.color_icon(&FLOOD, 16, blue, false).expect("flood blue");
    assert_eq!(rgb_at(f_blue, 8, 8), [0x00, 0x00, 0xff, 0xff]);

    let u_red = text.color_icon(&FALLBACK, 16, red, false).expect("fallback red");
    assert_eq!(rgb_at(u_red, 2, 8), [0xff, 0x00, 0x00, 0xff]);
    let u_blue = text.color_icon(&FALLBACK, 16, blue, false).expect("fallback blue");
    assert_eq!(rgb_at(u_blue, 2, 8), [0x00, 0x00, 0xff, 0xff]);

    let e_red = text.color_icon(&ESCAPED_FALLBACK, 16, red, false).expect("escaped fallback red");
    assert_eq!(rgb_at(e_red, 2, 8), [0xff, 0x00, 0x00, 0xff]);
    let e_blue = text.color_icon(&ESCAPED_FALLBACK, 16, blue, false).expect("escaped fallback blue");
    assert_eq!(rgb_at(e_blue, 2, 8), [0x00, 0x00, 0xff, 0xff]);

    let c_red = text.color_icon(&ESCAPED_CURRENT, 16, red, false).expect("escaped current red");
    assert_eq!(rgb_at(c_red, 2, 8), [0xff, 0x00, 0x00, 0xff]);
    assert_eq!(rgb_at(c_red, 12, 8), [0x00, 0xff, 0x00, 0xff]);
    let c_blue = text.color_icon(&ESCAPED_CURRENT, 16, blue, false).expect("escaped current blue");
    assert_eq!(rgb_at(c_blue, 2, 8), [0x00, 0x00, 0xff, 0xff]);
    assert_eq!(rgb_at(c_blue, 12, 8), [0x00, 0xff, 0x00, 0xff]);

    // Reloading `f_red` after GPU release and doc eviction must recompile with red, not black/blue.
    let mut a1 = ImageAtlas::default();
    a1.set_backing(Backing::Gpu);
    let p1 = a1.place(&f_red, [16.0, 16.0]).expect("place flood red");
    a1.drain_page_uploads(p1.page, false, |_, _, _, _, _| {});
    text.begin_frame();
    let _ = text.rest();
    let mut a2 = ImageAtlas::default();
    a2.set_backing(Backing::Gpu);
    let p2 = a2.place(&f_red, [16.0, 16.0]).expect("reload flood red");
    let mut got = None;
    a2.drain_page_uploads(p2.page, false, |_, _, _, _, b| got = Some([b[0], b[1], b[2], b[3]]));
    assert_eq!(got, Some([0xff, 0x00, 0x00, 0xff]));
}

#[cfg(feature = "svg")]
#[test]
fn gpu_only_color_icon_reloads_synchronously_on_second_atlas_and_after_doc_eviction() {
    let mut text = TextSystem::default();
    let px = text.color_icon(&OWN, 16, Color::WHITE, false).expect("own icon").clone();

    let mut atlas1 = ImageAtlas::default();
    atlas1.set_backing(Backing::Gpu);
    let p1 = atlas1.place(&px, [16.0, 16.0]).expect("place on first atlas");
    atlas1.drain_page_uploads(p1.page, false, |_, _, _, _, _| {});
    assert!(px.rgba().is_empty(), "GPU upload releases static color-icon CPU bytes");

    let mut atlas2 = ImageAtlas::default();
    atlas2.set_backing(Backing::Gpu);
    let p2 = atlas2.place(&px, [16.0, 16.0]).expect("second atlas places synchronously via on_reload");
    let mut got2 = None;
    atlas2.drain_page_uploads(p2.page, false, |_, _, _, _, b| got2 = Some([b[0], b[1], b[2], b[3]]));
    assert_eq!(got2, Some([0, 0xff, 0, 255]));
    assert!(px.rgba().is_empty());

    // Evict cached compiled docs so `Weak<SvgDocument>::upgrade()` fails and `on_reload` recompiles.
    text.begin_frame();
    let _ = text.rest();
    assert_eq!(text.raster.color_icons.docs_estimated_bytes(), 0);
    let mut atlas3 = ImageAtlas::default();
    atlas3.set_backing(Backing::Gpu);
    let p3 = atlas3.place(&px, [16.0, 16.0]).expect("third atlas reloads after doc eviction");
    let mut got3 = None;
    atlas3.drain_page_uploads(p3.page, false, |_, _, _, _, b| got3 = Some([b[0], b[1], b[2], b[3]]));
    assert_eq!(got3, Some([0, 0xff, 0, 255]));

    // Dynamic SVG larger than its 16x16 RGBA raster (1024 B) stays on `Pixels::set` without `on_reload`.
    let padded = format!(
        r##"<svg viewBox="0 0 16 16"><rect width="16" height="16" fill="#00ff00"/>{}</svg>"##,
        " ".repeat(1100)
    );
    let large_owned = OwnedIcon::svg("large-dyn", padded);
    let large_src = IconSource::from(&large_owned);
    let large_px = text.color_icon_source(&large_src, 16, Color::WHITE, false).expect("large dyn").clone();
    let pl = atlas1.place(&large_px, [16.0, 16.0]).expect("place large dyn");
    atlas1.drain_page_uploads(pl.page, false, |_, _, _, _, _| {});
    assert!(!large_px.rgba().is_empty(), "oversized dynamic SVG keeps CPU bytes via Pixels::set");
}

#[cfg(feature = "svg")]
#[test]
fn gpu_only_color_icon_restore_preserves_generation_and_existing_atlas_slot() {
    let mut text = TextSystem::default();
    let px = text.color_icon(&OWN, 16, Color::WHITE, false).expect("own icon").clone();
    let orig_sig = px.signature();

    let mut atlas1 = ImageAtlas::default();
    atlas1.set_backing(Backing::Gpu);
    let p1 = atlas1.place(&px, [16.0, 16.0]).expect("place on first atlas");
    atlas1.drain_page_uploads(p1.page, false, |_, _, _, _, _| {});
    assert!(px.rgba().is_empty(), "GPU upload releases color-icon CPU bytes");
    atlas1.end_frame();
    assert!(atlas1.all_shown_current());

    let mut atlas2 = ImageAtlas::default();
    atlas2.set_backing(Backing::Gpu);
    let p2 = atlas2.place(&px, [16.0, 16.0]).expect("second atlas places synchronously");
    assert_eq!(px.signature(), orig_sig, "color-icon restore preserves generation");
    assert!(atlas1.all_shown_current(), "first atlas slot stays valid across second-atlas reload");
    let mut got2 = None;
    atlas2.drain_page_uploads(p2.page, false, |_, _, _, _, b| got2 = Some([b[0], b[1], b[2], b[3]]));
    assert_eq!(got2, Some([0, 0xff, 0, 255]));
    assert!(px.rgba().is_empty());
    atlas2.end_frame();

    assert_eq!(atlas1.place(&px, [16.0, 16.0]), Some(p1));
    assert!(!atlas1.page_needs_upload(p1.page));

    text.begin_frame();
    let _ = text.rest();
    assert_eq!(text.raster.color_icons.docs_estimated_bytes(), 0);
    let mut atlas3 = ImageAtlas::default();
    atlas3.set_backing(Backing::Gpu);
    let p3 = atlas3.place(&px, [16.0, 16.0]).expect("third atlas places after doc eviction");
    assert_eq!(px.signature(), orig_sig, "recompiled restore preserves generation");
    assert!(atlas2.all_shown_current(), "second atlas slot stays valid across doc-eviction reload");
    let mut got3 = None;
    atlas3.drain_page_uploads(p3.page, false, |_, _, _, _, b| got3 = Some([b[0], b[1], b[2], b[3]]));
    assert_eq!(got3, Some([0, 0xff, 0, 255]));
    assert!(px.rgba().is_empty());

    atlas1.invalidate();
    assert_eq!(px.signature(), orig_sig, "invalidation restore preserves generation");
    assert!(!px.rgba().is_empty(), "invalidate triggers synchronous restore_gpu_only");
    let mut got1 = None;
    atlas1.drain_page_uploads(p1.page, true, |_, _, _, _, b| got1 = Some([b[0], b[1], b[2], b[3]]));
    assert_eq!(got1, Some([0, 0xff, 0, 255]));
    assert!(px.rgba().is_empty());
}

#[cfg(feature = "svg")]
#[test]
fn replaced_color_icon_pixels_does_not_restore_stale_svg_on_second_atlas() {
    let mut text = TextSystem::default();
    let px = text.color_icon(&OWN, 16, Color::WHITE, false).expect("own icon").clone();
    let orig_sig = px.signature();

    let replaced = [0x11, 0x22, 0xee, 0xff];
    px.set_gpu_only(16, 16, replaced.repeat(16 * 16));
    let replaced_sig = px.signature();
    assert_ne!(replaced_sig, orig_sig);

    let mut atlas1 = ImageAtlas::default();
    atlas1.set_backing(Backing::Gpu);
    let p1 = atlas1.place(&px, [16.0, 16.0]).expect("place replaced pixels");
    let mut got1 = None;
    atlas1.drain_page_uploads(p1.page, false, |_, _, _, _, b| got1 = Some([b[0], b[1], b[2], b[3]]));
    assert_eq!(got1, Some(replaced));
    assert!(px.rgba().is_empty(), "GPU upload releases replaced CPU bytes");
    atlas1.end_frame();

    let mut atlas2 = ImageAtlas::default();
    atlas2.set_backing(Backing::Gpu);
    assert!(
        atlas2.place(&px, [16.0, 16.0]).is_none(),
        "stale SVG on_reload must not restore original icon bytes over replaced pixels"
    );
    assert_eq!(px.signature(), replaced_sig);
    assert!(px.rgba().is_empty());
    assert!(atlas1.all_shown_current());

    assert!(!px.restore_gpu_only_if_generation(orig_sig.1, 16, 16, [0, 0xff, 0, 255].repeat(16 * 16)));
    assert_eq!(px.signature(), replaced_sig);
    assert!(px.rgba().is_empty());
}

#[cfg(feature = "svg")]
#[test]
fn active_soft_trim_prunes_unused_svg_docs_across_image_hits() {
    let mut text = TextSystem::default();
    let blue = srgb(0x33, 0x66, 0xcc);
    let own_sig = text.color_icon(&OWN, 16, Color::WHITE, false).expect("own 16").signature();
    let docs_after_16 = text.raster.color_icons.docs_estimated_bytes();
    assert!(docs_after_16 > 0);
    assert!(text.raster.color_icons.docs_has_used());

    // A second size in the same frame reuses the warm compiled SVG doc without growing `docs`.
    assert!(text.color_icon(&OWN, 32, Color::WHITE, false).is_some());
    assert_eq!(text.raster.color_icons.docs_estimated_bytes(), docs_after_16);
    assert!(text.color_icon(&CURRENT, 16, blue, false).is_some());
    let docs_both = text.raster.color_icons.docs_estimated_bytes();
    assert!(docs_both > docs_after_16);

    // Same-frame ActiveSoft trim keeps docs touched during the current frame.
    text.trim_unused();
    assert_eq!(text.raster.color_icons.docs_estimated_bytes(), docs_both);
    if procwatch::gauges_enabled() {
        assert_eq!(text.raster.color_icons.gauge_bytes(), text.raster.color_icons.estimated_bytes());
    }

    // Next frame: an `images` hit on `CURRENT` does not pin its SVG doc, while a new-size miss
    // on `OWN` hits `docs` and keeps `OWN`'s doc alive across ActiveSoft trim.
    text.begin_frame();
    assert!(!text.raster.color_icons.has_used());
    assert!(!text.raster.color_icons.docs_has_used());
    assert!(text.color_icon(&CURRENT, 16, blue, false).is_some());
    assert!(text.raster.color_icons.has_used());
    assert!(!text.raster.color_icons.docs_has_used(), "images hit must not re-mark SVG doc used");
    assert!(text.color_icon(&OWN, 24, Color::WHITE, false).is_some());
    assert!(text.raster.color_icons.docs_has_used());
    text.trim_unused();
    let docs_after_partial = text.raster.color_icons.docs_estimated_bytes();
    assert!(docs_after_partial > 0 && docs_after_partial < docs_both);
    assert_eq!(text.raster.color_icons.images.len(), 4);
    if procwatch::gauges_enabled() {
        assert_eq!(text.raster.color_icons.gauge_bytes(), text.raster.color_icons.estimated_bytes());
    }

    // Next frame: hitting only the cached raster lets ActiveSoft reclaim `docs` to 0 bytes
    // while keeping rasters resident and keeping the cache gauge exact.
    text.begin_frame();
    let hit = text.color_icon(&OWN, 16, Color::WHITE, false).expect("own 16 hit");
    assert_eq!(hit.signature(), own_sig);
    assert!(!text.raster.color_icons.docs_has_used());
    let est_before = text.raster.color_icons.estimated_bytes();
    text.trim_unused();
    assert_eq!(text.raster.color_icons.docs_estimated_bytes(), 0);
    assert!(!text.raster.color_icons.docs_has_used());
    assert_eq!(text.raster.color_icons.images.len(), 4);
    assert_eq!(text.raster.color_icons.bytes, (16 * 16 + 32 * 32 + 16 * 16 + 24 * 24) * 4);
    assert_eq!(text.raster.color_icons.estimated_bytes(), est_before - docs_after_partial);
    if procwatch::gauges_enabled() {
        assert_eq!(text.raster.color_icons.gauge_bytes(), text.raster.color_icons.estimated_bytes());
    }
}

#[test]
fn idle_begin_frame_keeps_used_flags_clean_and_preserves_eviction() {
    let mut text = TextSystem::default();
    assert!(!text.raster.color_icons.has_used());
    #[cfg(feature = "svg")]
    assert!(!text.raster.color_icons.docs_has_used());

    assert!(text.color_icon(&BROKEN, 1, Color::WHITE, false).is_none());
    assert!(text.color_icon(&BROKEN, 2, Color::WHITE, false).is_none());
    let d1 = OwnedIcon::from_parts("idle-dyn-1", 16.0, BROKEN.body);
    let d2 = OwnedIcon::from_parts("idle-dyn-2", 16.0, BROKEN.body);
    let _ = text.icon_kind_source(&IconSource::from(&d1));
    let _ = text.icon_kind_source(&IconSource::from(&d2));
    #[cfg(feature = "svg")]
    assert!(text.color_icon(&OWN, 16, Color::WHITE, false).is_some());
    assert!(text.raster.color_icons.has_used());
    #[cfg(feature = "svg")]
    assert!(text.raster.color_icons.docs_has_used());

    // Repeated idle frames clear both dirty flags and leave under-cap entries intact.
    for _ in 0..3 {
        text.begin_frame();
        assert!(!text.raster.color_icons.has_used());
        #[cfg(feature = "svg")]
        assert!(!text.raster.color_icons.docs_has_used());
    }
    let expected_imgs = if cfg!(feature = "svg") { 3 } else { 2 };
    assert_eq!(text.raster.color_icons.images.len(), expected_imgs);
    assert_eq!(text.raster.color_icons.dynamic_kinds.len(), 2);

    // Touching one image and one dynamic kind lets only those survive `rest()`.
    assert!(text.color_icon(&BROKEN, 1, Color::WHITE, false).is_none());
    let _ = text.icon_kind_source(&IconSource::from(&d1));
    assert!(text.raster.color_icons.has_used());
    let _ = text.rest();
    assert_eq!(text.raster.color_icons.images.len(), 1);
    assert_eq!(text.raster.color_icons.dynamic_kinds.len(), 1);
    assert!(text.raster.color_icons.has_dynamic_kind(d1.id()));
    assert!(!text.raster.color_icons.has_dynamic_kind(d2.id()));
    assert!(text.raster.color_icons.has_used());
    #[cfg(feature = "svg")]
    {
        assert_eq!(text.raster.color_icons.docs_estimated_bytes(), 0);
        assert!(!text.raster.color_icons.docs_has_used());
    }

    // Clearing on `begin_frame()` plus an extra idle frame lets `rest()` reclaim surviving entries.
    text.begin_frame();
    text.begin_frame();
    assert!(!text.raster.color_icons.has_used());
    let _ = text.rest();
    assert_eq!(text.raster.color_icons.images.len(), 0);
    assert_eq!(text.raster.color_icons.dynamic_kinds.len(), 0);
    assert!(!text.raster.color_icons.has_used());

    // `release_images()` clears `has_used` only when `dynamic_kinds` is empty so surviving
    // dynamic-kind use bits are still cleared on the next `begin_frame()`.
    assert!(text.color_icon(&BROKEN, 1, Color::WHITE, false).is_none());
    text.raster.color_icons.release_images();
    assert!(!text.raster.color_icons.has_used());
    let d3 = OwnedIcon::from_parts("idle-dyn-3", 16.0, BROKEN.body);
    let _ = text.icon_kind_source(&IconSource::from(&d3));
    assert!(text.color_icon(&BROKEN, 1, Color::WHITE, false).is_none());
    text.raster.color_icons.release_images();
    assert_eq!(text.raster.color_icons.images.len(), 0);
    assert!(text.raster.color_icons.has_used());
    text.begin_frame();
    assert!(!text.raster.color_icons.has_used());
    let _ = text.rest();
    assert_eq!(text.raster.color_icons.dynamic_kinds.len(), 0);

    // Emptying `dynamic_kinds` via `evict_dynamic` also resets `has_used`.
    let _ = text.icon_kind_source(&IconSource::from(&d3));
    assert!(text.raster.color_icons.has_used());
    text.raster.color_icons.evict_dynamic(d3.id());
    assert!(!text.raster.color_icons.has_used());

    // Over `MAX_IMAGES`, entries survive one frame when used and all evict after one idle frame.
    let over = MAX_IMAGES as u32 + 2;
    for px in 1..=over {
        assert!(text.color_icon(&BROKEN, px, Color::WHITE, false).is_none());
    }
    text.begin_frame();
    assert_eq!(text.raster.color_icons.images.len(), over as usize);
    assert!(!text.raster.color_icons.has_used());
    text.begin_frame();
    assert_eq!(text.raster.color_icons.images.len(), 0);
    assert!(!text.raster.color_icons.has_used());
    if procwatch::gauges_enabled() {
        assert_eq!(text.raster.color_icons.gauge_bytes(), text.raster.color_icons.estimated_bytes());
    }
}
