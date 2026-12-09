use rune_core::color::Color;

use super::*;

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
    assert_eq!(text.color_icons.images.len(), 1);

    // A hit, including a colour that differs only below 8-bit sRGB.
    let near = Color { r: blue.r + 1e-7, ..blue };
    for colour in [blue, near] {
        let again = text.color_icon(&CURRENT, 16, colour, false).expect("hit");
        assert_eq!(again.signature(), first, "a hit returns the cached image");
    }
    assert_eq!(text.color_icons.images.len(), 1);

    let other = text.color_icon(&CURRENT, 16, red, false).expect("another colour");
    assert_eq!(rgb_at(other, 2, 8), [0xcc, 0x33, 0, 255]);
    assert_eq!(text.color_icons.images.len(), 2, "another currentColor is another image");

    let one = text.color_icon(&CURRENT, 16, blue, true).expect("one colour");
    assert_eq!(rgb_at(one, 2, 8), [0x33, 0x66, 0xcc, 255]);
    assert_eq!(rgb_at(one, 12, 8), [0x33, 0x66, 0xcc, 255], "one colour paints its own colours too");
    assert_eq!(text.color_icons.images.len(), 3, "a silhouette is not the currentColor image");

    for colour in [blue, red] {
        let own = text.color_icon(&OWN, 16, colour, false).expect("own colours");
        assert_eq!(rgb_at(own, 8, 8), [0, 0xff, 0, 255]);
    }
    assert_eq!(text.color_icons.images.len(), 4, "an icon without currentColor ignores the colour");
    text.color_icon(&OWN, 16, red, true).expect("own colours, one colour");
    assert_eq!(text.color_icons.images.len(), 5);
}

#[test]
fn failed_colour_icons_count_toward_an_entry_cap() {
    let mut text = TextSystem::default();
    let over = MAX_IMAGES as u32 + 10;
    for px in 1..=over {
        assert!(text.color_icon(&BROKEN, px, Color::WHITE, false).is_none());
    }
    assert_eq!(text.color_icons.bytes, 0, "failures weigh nothing against the byte budget");
    // All drawn in the frame just ended: kept.
    text.color_icons.begin_frame();
    assert_eq!(text.color_icons.images.len(), over as usize);
    // Only one drawn in the next: the rest go.
    assert!(text.color_icon(&BROKEN, 1, Color::WHITE, false).is_none());
    text.color_icons.begin_frame();
    assert_eq!(text.color_icons.images.len(), 1);
    assert!(text.color_icons.images.contains_key(&(IconCacheKey::Static(&BROKEN as *const Icon as usize), 1, Paint::Own, super::super::stroke_scale::DEFAULT_STROKE_SCALE_Q)));
}

#[test]
fn unused_images_under_both_caps_stay() {
    let mut text = TextSystem::default();
    for px in 1..=10 {
        assert!(text.color_icon(&BROKEN, px, Color::WHITE, false).is_none());
    }
    text.color_icons.begin_frame();
    text.color_icons.begin_frame();
    assert_eq!(text.color_icons.images.len(), 10);
}
