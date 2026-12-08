//! Icons that paint their own colours (`fill="#…"`, gradients), such as file-type badges. They
//! rasterize in colour with resvg and draw as images; a monochrome icon stays an alpha mask in
//! the glyph atlas, tinted by its element's colour.
//!
//! Classification is cached once per swapped `&'static Icon` address in an FxHashMap so static
//! icons pay no extra lock or second hash lookup on the hot paint path. Multi-colour icons with
//! SMIL animation elements deliberately render static (no UI-thread `usvg` animation).

use std::collections::HashMap;
use std::hash::BuildHasherDefault;

use rune_core::color::Color;
use rune_image::pixels::Pixels;

use super::anim;
use crate::{Icon, TextSystem};

/// CPU bytes of colour icon images kept before images unused last frame are dropped.
const BUDGET: usize = 2 * 1024 * 1024;
/// Images kept, those that failed to rasterize included, before those unused last frame are dropped.
const MAX_IMAGES: usize = 512;

type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<rune_motion::Fx>>;

#[derive(Default)]
pub(crate) struct ColorIcons {
    /// What each swapped icon, by address, paints with.
    kinds: FxMap<usize, Kind>,
    /// Each colour icon's image by address, device-pixel side, paint, and quantized stroke-width
    /// scale; None when it can't rasterize.
    images: FxMap<(usize, u32, Paint, u16), Entry>,
    bytes: usize,
    gauge: crate::layout::cache::CacheLease,
}

/// What an image's colours depend on beside the icon, as 8-bit sRGB.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Paint {
    /// Its own colours only.
    Own,
    /// Its own colours, `currentColor` in this one.
    Current([u8; 3]),
    /// Its silhouette in this colour (`El::icon_one_color`).
    One([u8; 3]),
}

impl Paint {
    /// The `currentColor` substitute rasterizing gives the body: `#rrggbb`, or empty.
    fn current(self) -> String {
        match self {
            Paint::Own => String::new(),
            Paint::Current([r, g, b]) | Paint::One([r, g, b]) => format!("#{r:02x}{g:02x}{b:02x}"),
        }
    }
}

/// `color`'s red, green and blue as its `#rrggbb` form writes them.
fn srgb8(color: Color) -> [u8; 3] {
    [color.r, color.g, color.b].map(|c| (rune_core::color::srgb_encode(c) * 255.0).round() as u8)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Mono,
    AnimatedMono,
    Color,
    /// Its own colours, and `currentColor` parts that take the element's colour.
    ColorAndCurrent,
}

/// Classification of an icon on the hot paint path (single cached lookup).
#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IconKind {
    /// Static monochrome icon drawn from the glyph atlas.
    Mono,
    /// Monochrome SMIL animated icon drawn from double-buffered glyph atlas tiles.
    AnimatedMono,
    /// Static multi-colour icon drawn via `color_icon`.
    Color,
}

struct Entry {
    pixels: Option<Pixels>,
    used: bool,
}

impl ColorIcons {
    #[cfg(test)]
    pub(super) fn image_count(&self) -> usize {
        self.images.len()
    }

    pub(crate) fn trim(&mut self) {
        let cap = self.images.len().saturating_mul(2).max(16);
        if self.images.capacity() > cap {
            self.images.shrink_to(cap);
        }
    }

    #[cfg(test)]
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }

    /// Frees rasterized colour icon images while keeping icon classifications (`kinds`).
    pub(crate) fn release_images(&mut self) {
        self.images = FxMap::default();
        self.bytes = 0;
        self.gauge.set(0);
    }

    pub(crate) fn begin_frame(&mut self) {
        if self.bytes > BUDGET || self.images.len() > MAX_IMAGES {
            self.images.retain(|_, e| e.used);
            self.bytes = self.images.values().filter_map(|e| e.pixels.as_ref()).map(bytes_of).sum();
            self.gauge.set(self.bytes);
        }
        self.images.values_mut().for_each(|e| e.used = false);
    }
}

impl TextSystem {
    fn kind_cached(&mut self, icon: &'static Icon) -> (&'static Icon, usize, Kind) {
        let icon = super::swapped(icon);
        let at = icon as *const Icon as usize;
        let k = if let Some(&k) = self.color_icons.kinds.get(&at) {
            k
        } else {
            let classified = classify(icon, &mut self.animated_icons);
            self.color_icons.kinds.insert(at, classified);
            classified
        };
        (icon, at, k)
    }

    /// Classifies `icon` (after applying any active icon swap) in a single cached FxHashMap
    /// lookup. On first encounter of a monochrome animated icon, compiles and caches its bounded
    /// AST. Multi-colour icons stay static even if they contain SMIL tags (logged once in debug
    /// builds).
    #[doc(hidden)]
    pub fn icon_kind(&mut self, icon: &'static Icon) -> IconKind {
        let (_, _, k) = self.kind_cached(icon);
        match k {
            Kind::Mono => IconKind::Mono,
            Kind::AnimatedMono => IconKind::AnimatedMono,
            Kind::Color | Kind::ColorAndCurrent => IconKind::Color,
        }
    }

    /// The colour image of `icon` at `px` device pixels square when its body names its own
    /// colours, its `currentColor` parts in `color`; None for a monochrome icon, which draws
    /// from the alpha atlas ([`Self::icon_quad`]). Without Rune's `svg` feature every icon draws
    /// monochrome.
    ///
    /// With `one` (`El::icon_one_color`) the image is the icon's silhouette in `color`: its own
    /// colours drawn as their coverage only, as an SVG mask filled with `currentColor` draws it.
    pub fn color_icon(&mut self, icon: &'static Icon, px: u32, color: Color, one: bool) -> Option<&Pixels> {
        self.color_icon_scaled(icon, px, color, one, 1.0)
    }

    /// Like [`Self::color_icon`], multiplying every stroked element's `stroke-width` by
    /// `stroke_scale` (sanitized and quantized into the cache key).
    pub fn color_icon_scaled(
        &mut self,
        icon: &'static Icon,
        px: u32,
        color: Color,
        one: bool,
        stroke_scale: f32,
    ) -> Option<&Pixels> {
        let (icon, at, k) = self.kind_cached(icon);
        let ColorIcons { images, bytes, gauge, .. } = &mut self.color_icons;
        let paint = match k {
            Kind::Mono | Kind::AnimatedMono => return None,
            _ if one => Paint::One(srgb8(color)),
            Kind::Color => Paint::Own,
            Kind::ColorAndCurrent => Paint::Current(srgb8(color)),
        };
        let (scale_q, scale) = super::stroke_scale::quantize(stroke_scale);
        let entry = images.entry((at, px, paint, scale_q)).or_insert_with(|| {
            let one = matches!(paint, Paint::One(_)).then_some(color);
            let pixels = rasterize(icon, px, &paint.current(), one, scale);
            *bytes += pixels.as_ref().map_or(0, bytes_of);
            gauge.set(*bytes);
            Entry { pixels, used: false }
        });
        entry.used = true;
        entry.pixels.as_ref()
    }
}

fn classify(icon: &'static Icon, animated: &mut anim::AnimatedIcons) -> Kind {
    let b = icon.body;
    if ["fill=\"#", "stroke=\"#", "stop-color=\"#"].iter().any(|p| b.contains(p)) {
        #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
        if anim::may_be_animated(b) {
            eprintln!(
                "rune: multi-colour icon {:?} contains SVG animation elements; colour icon animation is ignored and the icon renders static",
                icon.name
            );
        }
        return if b.contains("currentColor") { Kind::ColorAndCurrent } else { Kind::Color };
    }
    if anim::may_be_animated(b)
        && let anim::CompileOutcome::Animated(plan) = anim::compile(b, icon.view)
        && animated.insert_plan(icon as *const Icon as usize, plan)
    {
        return Kind::AnimatedMono;
    }
    Kind::Mono
}

fn bytes_of(p: &Pixels) -> usize {
    let (w, h) = p.size();
    w as usize * h as usize * 4
}

#[cfg(feature = "svg")]
fn rasterize(icon: &Icon, px: u32, current: &str, one: Option<Color>, stroke_scale: f32) -> Option<Pixels> {
    if px == 0 {
        return None;
    }
    let vb = icon.view_box()?;
    let body = if current.is_empty() { icon.body.to_owned() } else { icon.body.replace("currentColor", current) };
    let doc = super::view_box::svg_document(&body, vb, px);
    let doc = if stroke_scale == 1.0 { doc } else { super::stroke_scale::scale_svg_strokes(&doc, stroke_scale) };
    let (w, h, mut rgba) = rune_image::svg_rgba(doc.as_bytes(), px).ok()?;
    // One colour: the drawing's coverage in it; its alpha comes from the instance.
    if let Some(c) = one {
        let rgb = [c.r, c.g, c.b].map(|v| (rune_core::color::srgb_encode(v) * 255.0).round() as u8);
        rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[..3].copy_from_slice(&rgb));
    }
    let pixels = Pixels::new();
    pixels.set(w, h, rgba);
    Some(pixels)
}

#[cfg(not(feature = "svg"))]
fn rasterize(_: &Icon, _: u32, _: &str, _: Option<Color>, _: f32) -> Option<Pixels> {
    None
}

#[cfg(test)]
#[path = "color_tests.rs"]
mod tests;
