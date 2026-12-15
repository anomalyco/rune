//! Icons that paint their own colours (`fill="#…"`, gradients), such as file-type badges. They
//! rasterize in colour with resvg and draw as images; a monochrome icon stays an alpha mask in
//! the glyph atlas, tinted by its element's colour.
//!
//! Static icon classification stays keyed by swapped `&'static Icon` address in an FxHashMap so
//! static icons pay no extra lock or second hash lookup on the hot paint path. Dynamic icon
//! classifications live in a bounded `dynamic_kinds` map keyed by strictly monotonic `OwnedIcon`
//! generation so freed/reallocated dynamic icons never alias and churn cannot grow unboundedly.
//! Multi-colour icons with SMIL animation elements deliberately render static (no UI-thread
//! `usvg` animation).

use std::collections::HashMap;
use std::hash::BuildHasherDefault;

use rune_core::color::Color;
use rune_image::pixels::Pixels;

use super::anim;
use super::dynamic::{IconCacheKey, IconData, IconSource, OwnedIcon};
use crate::{Icon, TextSystem};

/// CPU bytes of colour icon images kept before images unused last frame are dropped.
const BUDGET: usize = 2 * 1024 * 1024;
/// Images kept, those that failed to rasterize included, before those unused last frame are dropped.
const MAX_IMAGES: usize = 512;
/// Maximum dynamic icon classifications retained before unused entries are pruned.
const MAX_DYNAMIC_KINDS: usize = 1024;

type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<rune_motion::Fx>>;

#[derive(Default)]
pub(crate) struct ColorIcons {
    /// What each swapped static icon, by address, paints with.
    kinds: FxMap<usize, Kind>,
    /// What each dynamic icon, by strictly monotonic `OwnedIcon::id`, paints with plus last-frame use.
    dynamic_kinds: FxMap<u64, (Kind, bool)>,
    /// Each colour icon's image by cache key, device-pixel side, paint, and quantized stroke-width
    /// scale; None when it can't rasterize.
    images: FxMap<(IconCacheKey, u32, Paint, u16), Entry>,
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
    fn current_str(self, buf: &mut [u8; 7]) -> &str {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        match self {
            Paint::Own => "",
            Paint::Current([r, g, b]) | Paint::One([r, g, b]) => {
                buf[0] = b'#';
                buf[1] = HEX[(r >> 4) as usize];
                buf[2] = HEX[(r & 0x0f) as usize];
                buf[3] = HEX[(g >> 4) as usize];
                buf[4] = HEX[(g & 0x0f) as usize];
                buf[5] = HEX[(b >> 4) as usize];
                buf[6] = HEX[(b & 0x0f) as usize];
                // All 7 bytes are pure ASCII (`#` and lowercase hex digits).
                std::str::from_utf8(buf).unwrap_or("")
            }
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

impl Kind {
    #[inline]
    fn to_public(self) -> IconKind {
        match self {
            Kind::Mono => IconKind::Mono,
            Kind::AnimatedMono => IconKind::AnimatedMono,
            Kind::Color | Kind::ColorAndCurrent => IconKind::Color,
        }
    }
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
    #[inline]
    pub(crate) fn estimated_bytes(&self) -> usize {
        let dyn_bytes = if self.dynamic_kinds.is_empty() {
            0
        } else {
            self.dynamic_kinds
                .capacity()
                .saturating_mul(std::mem::size_of::<(u64, (Kind, bool))>())
        };
        self.bytes.saturating_add(dyn_bytes)
    }

    #[inline]
    fn sync_gauge(&mut self) {
        sync_gauge_parts(&mut self.gauge, self.bytes, &self.dynamic_kinds);
    }

    #[cfg(test)]
    pub(super) fn image_count(&self) -> usize {
        self.images.len()
    }

    #[cfg(test)]
    pub(crate) fn has_dynamic_kind(&self, id: u64) -> bool {
        self.dynamic_kinds.contains_key(&id)
    }

    #[cfg(test)]
    pub(crate) fn dynamic_kind_count(&self) -> usize {
        self.dynamic_kinds.len()
    }

    pub(crate) fn evict_dynamic(&mut self, id: u64) {
        let removed_kind = self.dynamic_kinds.remove(&id).is_some();
        let key = IconCacheKey::Dynamic(id);
        let mut removed_img = false;
        self.images.retain(|k, e| {
            if k.0 == key {
                if let Some(p) = e.pixels.as_ref() {
                    self.bytes = self.bytes.saturating_sub(bytes_of(p));
                }
                removed_img = true;
                false
            } else {
                true
            }
        });
        if removed_kind || removed_img {
            self.sync_gauge();
        }
    }

    pub(crate) fn trim(&mut self) {
        let cap = self.images.len().saturating_mul(2).max(16);
        if self.images.capacity() > crate::hash_usable_cap(cap) {
            self.images.shrink_to(cap);
        }
        let dcap = self.dynamic_kinds.len().saturating_mul(2).max(16);
        if self.dynamic_kinds.capacity() > crate::hash_usable_cap(dcap) {
            self.dynamic_kinds.shrink_to(dcap);
        }
        self.sync_gauge();
    }

    #[cfg(test)]
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }

    #[inline]
    pub(crate) fn has_images(&self) -> bool {
        !self.images.is_empty()
    }

    /// Frees rasterized colour icon images while keeping icon classifications (`kinds`).
    pub(crate) fn release_images(&mut self) {
        self.images = FxMap::default();
        self.bytes = 0;
        self.sync_gauge();
    }

    pub(crate) fn begin_frame(&mut self) {
        let mut dirty = false;
        if self.bytes > BUDGET || self.images.len() > MAX_IMAGES {
            self.images.retain(|_, e| e.used);
            self.bytes = self.images.values().filter_map(|e| e.pixels.as_ref()).map(bytes_of).sum();
            dirty = true;
        }
        self.images.values_mut().for_each(|e| e.used = false);
        if self.dynamic_kinds.len() > MAX_DYNAMIC_KINDS {
            self.dynamic_kinds.retain(|_, (_, used)| *used);
            dirty = true;
        }
        for (_, used) in self.dynamic_kinds.values_mut() {
            *used = false;
        }
        if dirty {
            self.sync_gauge();
        }
    }
}

impl TextSystem {
    fn kind_cached(&mut self, icon: &'static Icon) -> (&'static Icon, IconCacheKey, Kind) {
        let icon = super::swapped(icon);
        let at = std::ptr::from_ref(icon).addr();
        let key = IconCacheKey::Static(at);
        let k = *self
            .color_icons
            .kinds
            .entry(at)
            .or_insert_with(|| classify(IconData::from_icon(icon), key, &mut self.animated_icons));
        (icon, key, k)
    }

    fn kind_cached_dynamic(&mut self, icon: &OwnedIcon) -> (IconCacheKey, Kind) {
        let id = icon.id();
        let key = IconCacheKey::Dynamic(id);
        let at_cap = self.color_icons.dynamic_kinds.len() >= MAX_DYNAMIC_KINDS;
        match self.color_icons.dynamic_kinds.entry(id) {
            std::collections::hash_map::Entry::Occupied(mut occ) => {
                let (kind, used) = occ.get_mut();
                let k = *kind;
                if k != Kind::AnimatedMono || self.animated_icons.has_plan(key) {
                    *used = true;
                    return (key, k);
                }
                let classified = classify(IconData::from_owned(icon), key, &mut self.animated_icons);
                *occ.get_mut() = (classified, true);
                self.color_icons.sync_gauge();
                (key, classified)
            }
            std::collections::hash_map::Entry::Vacant(vac) => {
                let classified = classify(IconData::from_owned(icon), key, &mut self.animated_icons);
                if !at_cap {
                    vac.insert((classified, true));
                    self.color_icons.sync_gauge();
                } else {
                    self.color_icons.dynamic_kinds.retain(|_, (_, used)| *used);
                    if self.color_icons.dynamic_kinds.len() < MAX_DYNAMIC_KINDS {
                        self.color_icons.dynamic_kinds.insert(id, (classified, true));
                        self.color_icons.sync_gauge();
                    }
                }
                (key, classified)
            }
        }
    }

    /// Classifies `icon` (after applying any active icon swap) in a single cached FxHashMap
    /// lookup. On first encounter of a monochrome animated icon, compiles and caches its bounded
    /// AST. Multi-colour icons stay static even if they contain SMIL tags (logged once in debug
    /// builds).
    #[doc(hidden)]
    pub fn icon_kind(&mut self, icon: &'static Icon) -> IconKind {
        self.kind_cached(icon).2.to_public()
    }

    /// Classifies either a static or dynamic [`IconSource`]. Static icons stay on the fast
    /// zero-alloc static map; dynamic icons use the bounded generation-keyed map.
    #[doc(hidden)]
    pub fn icon_kind_source(&mut self, icon: &IconSource) -> IconKind {
        match icon {
            IconSource::Static(ic) => self.icon_kind(ic),
            IconSource::Dynamic(owned) => self.kind_cached_dynamic(owned).1.to_public(),
        }
    }

    /// The colour image of `icon` at `px` device pixels square when its body names its own
    /// colours, its `currentColor` parts in `color`; None for a monochrome icon, which draws
    /// from the alpha atlas ([`Self::icon_quad`]). Without Rune's `svg` feature native builds
    /// draw every icon monochrome, while browser `wasm32` rasterizes restricted colour icons
    /// synchronously via Canvas 2D.
    ///
    /// With `one` (`El::icon_one_color`) the image is the icon's silhouette in `color`: its own
    /// colours drawn as their coverage only, as an SVG mask filled with `currentColor` draws it.
    pub fn color_icon(&mut self, icon: &'static Icon, px: u32, color: Color, one: bool) -> Option<&Pixels> {
        self.color_icon_scaled(icon, px, color, one, 1.0)
    }

    /// Like [`Self::color_icon`], accepting either a static or dynamic [`IconSource`].
    pub fn color_icon_source(&mut self, icon: &IconSource, px: u32, color: Color, one: bool) -> Option<&Pixels> {
        self.color_icon_scaled_source(icon, px, color, one, 1.0)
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
        let (icon, key, k) = self.kind_cached(icon);
        self.color_icon_inner(IconData::from_icon(icon), key, k, px, color, one, stroke_scale)
    }

    /// Like [`Self::color_icon_scaled`], accepting either a static or dynamic [`IconSource`].
    pub fn color_icon_scaled_source(
        &mut self,
        icon: &IconSource,
        px: u32,
        color: Color,
        one: bool,
        stroke_scale: f32,
    ) -> Option<&Pixels> {
        match icon {
            IconSource::Static(ic) => self.color_icon_scaled(ic, px, color, one, stroke_scale),
            IconSource::Dynamic(owned) => {
                let (key, k) = self.kind_cached_dynamic(owned);
                self.color_icon_inner(IconData::from_owned(owned), key, k, px, color, one, stroke_scale)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn color_icon_inner(
        &mut self,
        icon: IconData<'_>,
        key: IconCacheKey,
        k: Kind,
        px: u32,
        color: Color,
        one: bool,
        stroke_scale: f32,
    ) -> Option<&Pixels> {
        let paint = match k {
            Kind::Mono | Kind::AnimatedMono => return None,
            _ if one => Paint::One(srgb8(color)),
            Kind::Color => Paint::Own,
            Kind::ColorAndCurrent => Paint::Current(srgb8(color)),
        };
        let (scale_q, scale) = super::stroke_scale::quantize(stroke_scale);
        let cache_key = (key, px, paint, scale_q);
        let entry = match self.color_icons.images.entry(cache_key) {
            std::collections::hash_map::Entry::Occupied(occ) => {
                let entry = occ.into_mut();
                entry.used = true;
                entry
            }
            std::collections::hash_map::Entry::Vacant(vac) => {
                let one_c = matches!(paint, Paint::One(_)).then_some(color);
                let mut current_buf = [0u8; 7];
                let pixels = rasterize(icon, px, paint.current_str(&mut current_buf), one_c, scale);
                self.color_icons.bytes += pixels.as_ref().map_or(0, bytes_of);
                sync_gauge_parts(
                    &mut self.color_icons.gauge,
                    self.color_icons.bytes,
                    &self.color_icons.dynamic_kinds,
                );
                vac.insert(Entry { pixels, used: true })
            }
        };
        entry.pixels.as_ref()
    }
}

fn classify(icon: IconData<'_>, key: IconCacheKey, animated: &mut anim::AnimatedIcons) -> Kind {
    let b = icon.body;
    if ["fill=\"#", "stroke=\"#", "stop-color=\"#"].iter().any(|p| b.contains(p)) {
        #[cfg(all(debug_assertions, not(all(target_arch = "wasm32", target_os = "unknown"))))]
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
        && animated.insert_plan(key, plan)
    {
        return Kind::AnimatedMono;
    }
    Kind::Mono
}

#[inline]
fn sync_gauge_parts(
    gauge: &mut crate::layout::cache::CacheLease,
    bytes: usize,
    dynamic_kinds: &FxMap<u64, (Kind, bool)>,
) {
    let dyn_bytes = if dynamic_kinds.is_empty() {
        0
    } else {
        dynamic_kinds.capacity().saturating_mul(std::mem::size_of::<(u64, (Kind, bool))>())
    };
    gauge.set(bytes.saturating_add(dyn_bytes));
}

fn bytes_of(p: &Pixels) -> usize {
    let (w, h) = p.size();
    w as usize * h as usize * 4
}

#[cfg(feature = "svg")]
fn rasterize(icon: IconData<'_>, px: u32, current: &str, one: Option<Color>, stroke_scale: f32) -> Option<Pixels> {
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

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser", not(feature = "svg")))]
fn rasterize(icon: IconData<'_>, px: u32, current: &str, one: Option<Color>, stroke_scale: f32) -> Option<Pixels> {
    let mut rgba = super::color_canvas::rasterize_web(icon, px, current, stroke_scale)?;
    // One colour: the drawing's coverage in it; its alpha comes from the instance.
    if let Some(c) = one {
        let rgb = [c.r, c.g, c.b].map(|v| (rune_core::color::srgb_encode(v) * 255.0).round() as u8);
        rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[..3].copy_from_slice(&rgb));
    }
    let pixels = Pixels::new();
    pixels.set(px, px, rgba);
    Some(pixels)
}

#[cfg(all(not(feature = "svg"), not(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))))]
fn rasterize(_: IconData<'_>, _: u32, _: &str, _: Option<Color>, _: f32) -> Option<Pixels> {
    None
}

#[cfg(test)]
#[path = "color_tests.rs"]
mod tests;
