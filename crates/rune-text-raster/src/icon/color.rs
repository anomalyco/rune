//! Icons that paint their own colours (`fill="#…"`, gradients), such as file-type badges. They
//! rasterize in colour directly via `rune-svg` and draw as images; a monochrome icon stays an
//! alpha mask in the glyph atlas, tinted by its element's colour.
//!
//! Static icon classification stays keyed by swapped `&'static Icon` address in an FxHashMap so
//! static icons pay no extra lock or second hash lookup on the hot paint path. Dynamic icon
//! classifications live in a bounded `dynamic_kinds` map keyed by strictly monotonic `OwnedIcon`
//! generation so freed/reallocated dynamic icons never alias and churn cannot grow unboundedly.
//! Multi-colour icons with SMIL animation elements deliberately render static.

use std::collections::HashMap;
use std::hash::BuildHasherDefault;
#[cfg(feature = "svg")]
use std::sync::{Arc, LazyLock};

use rune_core::color::Color;
use rune_image::pixels::Pixels;

use super::anim;
use super::dynamic::{IconCacheKey, IconData, IconSource, OwnedIcon};
use crate::raster::RasterState;
use crate::Icon;

/// CPU bytes of colour icon images kept before images unused last frame are dropped.
const BUDGET: usize = 2 * 1024 * 1024;
/// Images kept, those that failed to rasterize included, before those unused last frame are dropped.
pub const MAX_IMAGES: usize = 512;
/// Maximum dynamic icon classifications retained before unused entries are pruned.
const MAX_DYNAMIC_KINDS: usize = 1024;
/// Maximum compiled colour SVG documents retained before unused entries are pruned.
#[cfg(feature = "svg")]
const MAX_DOCS: usize = 256;
/// Maximum estimated Rust-heap bytes of compiled colour SVG documents before pruning.
#[cfg(feature = "svg")]
const MAX_DOC_BYTES: usize = 2 * 1024 * 1024;
/// Shared sandboxed SVG compile options reused across colour icon compilations so header-check
/// and embedded-raster-decode closures are boxed once per process instead of per cache miss.
#[cfg(feature = "svg")]
static SVG_ICON_COMPILE_OPTIONS: LazyLock<rune_svg::CompileOptions> =
    LazyLock::new(|| rune_image::svg_icon_compile_options([0, 0, 0, 255]));

pub type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<rune_motion::Fx>>;

#[derive(Default)]
pub struct ColorIcons {
    /// What each swapped static icon, by address, paints with.
    pub kinds: FxMap<usize, Kind>,
    /// What each dynamic icon, by strictly monotonic `OwnedIcon::id`, paints with plus last-frame use.
    pub dynamic_kinds: FxMap<u64, (Kind, bool)>,
    /// Each colour icon's image by cache key, device-pixel side, paint, and quantized stroke-width
    /// scale; None when it can't rasterize.
    pub images: FxMap<(IconCacheKey, u32, Paint, u16), Entry>,
    /// Bounded cache of compiled SVG documents keyed by internal `IconCacheKey` for reuse across
    /// sizes, `currentColor` tints, stroke scales, and GPU-only `Pixels::on_reload` recovery.
    #[cfg(feature = "svg")]
    docs: FxMap<IconCacheKey, DocEntry>,
    #[cfg(feature = "svg")]
    doc_bytes: usize,
    pub bytes: usize,
    gauge: crate::atlas::cache_gauge::CacheLease,
}

/// What an image's colours depend on beside the icon, as 8-bit sRGB.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Paint {
    /// Its own colours only.
    Own,
    /// Its own colours, `currentColor` in this one.
    Current([u8; 3]),
    /// Its silhouette in this colour (`El::icon_one_color`).
    One([u8; 3]),
}

impl Paint {
    /// The `currentColor` RGBA8 value passed directly to `rune-svg` at render time.
    #[inline]
    fn current_rgba(self) -> [u8; 4] {
        match self {
            Paint::Own => [0, 0, 0, 255],
            Paint::Current([r, g, b]) | Paint::One([r, g, b]) => [r, g, b, 255],
        }
    }
}

/// `color`'s red, green and blue as its `#rrggbb` form writes them.
fn srgb8(color: Color) -> [u8; 3] {
    [color.r, color.g, color.b].map(|c| (rune_core::color::srgb_encode(c) * 255.0).round() as u8)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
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

pub use rune_text_types::icon::IconKind;

pub struct Entry {
    pub pixels: Option<Pixels>,
    used: bool,
}

#[cfg(feature = "svg")]
struct DocEntry {
    doc: Arc<rune_svg::SvgDocument>,
    bytes: usize,
    used: bool,
}

impl ColorIcons {
    #[cfg(feature = "svg")]
    #[inline]
    fn docs_bytes(&self) -> usize {
        self.doc_bytes.saturating_add(crate::atlas::cache_gauge::hashbrown_map_bytes(
            self.docs.capacity(),
            std::mem::size_of::<(IconCacheKey, DocEntry)>(),
        ))
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn docs_estimated_bytes(&self) -> usize {
        #[cfg(feature = "svg")]
        {
            self.docs_bytes()
        }
        #[cfg(not(feature = "svg"))]
        {
            0
        }
    }

    #[inline]
    pub fn estimated_bytes(&self) -> usize {
        use crate::atlas::cache_gauge::hashbrown_map_bytes;
        let total = self
            .bytes
            .saturating_add(hashbrown_map_bytes(
                self.images.capacity(),
                std::mem::size_of::<((IconCacheKey, u32, Paint, u16), Entry)>(),
            ))
            .saturating_add(hashbrown_map_bytes(
                self.kinds.capacity(),
                std::mem::size_of::<(usize, Kind)>(),
            ))
            .saturating_add(hashbrown_map_bytes(
                self.dynamic_kinds.capacity(),
                std::mem::size_of::<(u64, (Kind, bool))>(),
            ));
        #[cfg(feature = "svg")]
        let total = total.saturating_add(self.docs_bytes());
        total
    }

    #[inline]
    fn sync_gauge(&mut self) {
        self.gauge.set(self.estimated_bytes());
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn image_count(&self) -> usize {
        self.images.len()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_dynamic_kind(&self, id: u64) -> bool {
        self.dynamic_kinds.contains_key(&id)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn dynamic_kind_count(&self) -> usize {
        self.dynamic_kinds.len()
    }

    pub fn evict_dynamic(&mut self, id: u64) {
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
        #[cfg(feature = "svg")]
        let removed_doc = if let Some(entry) = self.docs.remove(&key) {
            self.doc_bytes = self.doc_bytes.saturating_sub(entry.bytes);
            true
        } else {
            false
        };
        #[cfg(not(feature = "svg"))]
        let removed_doc = false;
        if removed_kind || removed_img || removed_doc {
            self.sync_gauge();
        }
    }

    #[cfg(feature = "svg")]
    fn prune_unused_docs(&mut self) {
        self.docs.retain(|_, e| e.used);
        self.doc_bytes = self.docs.values().map(|e| e.bytes).fold(0usize, usize::saturating_add);
    }

    #[cfg(feature = "svg")]
    fn get_or_compile_doc(&mut self, key: IconCacheKey, icon: IconData<'_>) -> Option<Arc<rune_svg::SvgDocument>> {
        if let Some(entry) = self.docs.get_mut(&key) {
            entry.used = true;
            return Some(Arc::clone(&entry.doc));
        }
        let vb = icon.view_box()?;
        let doc = Arc::new(rune_svg::SvgDocument::from_fragment(icon.body, vb, &SVG_ICON_COMPILE_OPTIONS).ok()?);
        let bytes = doc.estimated_bytes();
        if bytes <= MAX_DOC_BYTES {
            if self.docs.len() >= MAX_DOCS || self.doc_bytes.saturating_add(bytes) > MAX_DOC_BYTES {
                self.prune_unused_docs();
            }
            if self.docs.len() < MAX_DOCS && self.doc_bytes.saturating_add(bytes) <= MAX_DOC_BYTES {
                self.doc_bytes = self.doc_bytes.saturating_add(bytes);
                self.docs.insert(key, DocEntry { doc: Arc::clone(&doc), bytes, used: true });
            }
        }
        Some(doc)
    }

    pub fn trim(&mut self) {
        self.trim_with_mode(false);
    }

    pub fn trim_with_mode(&mut self, keep_held: bool) {
        fn shrink_or_reset<K: Eq + std::hash::Hash, V>(m: &mut FxMap<K, V>) {
            if m.is_empty() {
                if m.capacity() > 0 {
                    *m = FxMap::default();
                }
                return;
            }
            let cap = m.len().saturating_mul(2).max(16);
            if m.capacity() > crate::hash_usable_cap(cap) {
                m.shrink_to(cap);
            }
        }
        if !keep_held {
            self.images.retain(|_, e| e.used);
            self.bytes = self
                .images
                .values()
                .filter_map(|e| e.pixels.as_ref())
                .map(bytes_of)
                .fold(0usize, usize::saturating_add);
            self.dynamic_kinds.retain(|_, (_, used)| *used);
            #[cfg(feature = "svg")]
            self.prune_unused_docs();
        }
        shrink_or_reset(&mut self.images);
        shrink_or_reset(&mut self.dynamic_kinds);
        shrink_or_reset(&mut self.kinds);
        #[cfg(feature = "svg")]
        shrink_or_reset(&mut self.docs);
        self.sync_gauge();
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }

    #[inline]
    pub fn has_images(&self) -> bool {
        !self.images.is_empty()
    }

    /// Frees rasterized colour icon images and cached SVG documents while keeping icon
    /// classifications (`kinds`).
    pub fn release_images(&mut self) {
        self.images = FxMap::default();
        self.bytes = 0;
        #[cfg(feature = "svg")]
        {
            self.docs = FxMap::default();
            self.doc_bytes = 0;
        }
        self.sync_gauge();
    }

    pub fn begin_frame(&mut self) {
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
        #[cfg(feature = "svg")]
        {
            if self.doc_bytes > MAX_DOC_BYTES || self.docs.len() > MAX_DOCS {
                self.prune_unused_docs();
                dirty = true;
            }
            for entry in self.docs.values_mut() {
                entry.used = false;
            }
        }
        if dirty {
            self.sync_gauge();
        }
    }
}

impl RasterState {
    fn kind_cached(&mut self, icon: &'static Icon) -> (&'static Icon, IconCacheKey, Kind) {
        let icon = super::swapped(icon);
        let at = std::ptr::from_ref(icon).addr();
        let key = IconCacheKey::Static(at);
        let cap_before = self.color_icons.kinds.capacity();
        let k = *self
            .color_icons
            .kinds
            .entry(at)
            .or_insert_with(|| classify(IconData::from_icon(icon), key, &mut self.animated_icons));
        if self.color_icons.kinds.capacity() != cap_before {
            self.color_icons.sync_gauge();
        }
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
    /// from the alpha atlas ([`Self::icon_quad`]). Without `svg`, native and lean browser builds
    /// draw every icon monochrome; browser `wasm32` rasterizes restricted colour icons
    /// synchronously via Canvas 2D only when `web-color-icons` is enabled.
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
        if let Some(entry) = self.color_icons.images.get_mut(&cache_key) {
            entry.used = true;
            #[cfg(feature = "svg")]
            if let Some(doc) = self.color_icons.docs.get_mut(&key) {
                doc.used = true;
            }
        } else {
            let one_rgb = match paint {
                Paint::One(rgb) => Some(rgb),
                Paint::Own | Paint::Current(_) => None,
            };
            let pixels = rasterize(&mut self.color_icons, key, icon, px, paint.current_rgba(), one_rgb, scale);
            self.color_icons.bytes = self
                .color_icons
                .bytes
                .saturating_add(pixels.as_ref().map_or(0, bytes_of));
            self.color_icons.images.insert(cache_key, Entry { pixels, used: true });
            self.color_icons.sync_gauge();
        }
        self.color_icons.images.get(&cache_key)?.pixels.as_ref()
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

fn bytes_of(p: &Pixels) -> usize {
    let (w, h) = p.size();
    w as usize * h as usize * 4
}

#[cfg(feature = "svg")]
fn render_doc(
    doc: &rune_svg::SvgDocument,
    px: u32,
    current_rgba: [u8; 4],
    one_rgb: Option<[u8; 3]>,
    stroke_scale: f32,
) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h, mut rgba) = doc
        .render_rgba(&rune_svg::RenderOptions {
            target_px: [px, px],
            view_box_override: None,
            current_color: Some(current_rgba),
            stroke_scale,
        })
        .ok()?;
    // One colour: the drawing's coverage in it; its alpha comes from the instance.
    if let Some(rgb) = one_rgb {
        rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[..3].copy_from_slice(&rgb));
    }
    Some((w, h, rgba))
}

#[cfg(feature = "svg")]
fn rasterize(
    cache: &mut ColorIcons,
    key: IconCacheKey,
    icon: IconData<'_>,
    px: u32,
    current_rgba: [u8; 4],
    one_rgb: Option<[u8; 3]>,
    stroke_scale: f32,
) -> Option<Pixels> {
    if px == 0 {
        return None;
    }
    let doc = cache.get_or_compile_doc(key, icon)?;
    let (w, h, rgba) = render_doc(&doc, px, current_rgba, one_rgb, stroke_scale)?;
    let pixels = Pixels::new();
    pixels.set_gpu_only(w, h, rgba);
    pixels.on_reload(move |target| {
        if let Some((rw, rh, bytes)) = render_doc(&doc, px, current_rgba, one_rgb, stroke_scale) {
            target.set_gpu_only(rw, rh, bytes);
        }
    });
    Some(pixels)
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-color-icons", not(feature = "svg")))]
fn rasterize(
    _: &mut ColorIcons,
    _: IconCacheKey,
    icon: IconData<'_>,
    px: u32,
    current_rgba: [u8; 4],
    one_rgb: Option<[u8; 3]>,
    stroke_scale: f32,
) -> Option<Pixels> {
    let mut rgba = super::color_canvas::rasterize_web(icon, px, current_rgba, stroke_scale)?;
    // One colour: the drawing's coverage in it; its alpha comes from the instance.
    if let Some(rgb) = one_rgb {
        rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[..3].copy_from_slice(&rgb));
    }
    let pixels = Pixels::new();
    pixels.set(px, px, rgba);
    Some(pixels)
}

#[cfg(all(not(feature = "svg"), not(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-color-icons"))))]
fn rasterize(
    _: &mut ColorIcons,
    _: IconCacheKey,
    _: IconData<'_>,
    _: u32,
    _: [u8; 4],
    _: Option<[u8; 3]>,
    _: f32,
) -> Option<Pixels> {
    None
}
