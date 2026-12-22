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
    /// Bounded cache of compiled SVG documents keyed by `(IconCacheKey, Option<[u8; 4]>)` (`None`
    /// for docs whose `currentColor` resolves symbolically at render time; `Some(rgba)` for docs
    /// containing compile-time `currentColor` sinks such as `feFlood`, `feDropShadow`,
    /// `drop-shadow(...)`, `url(...)` fallbacks, or `color:`).
    #[cfg(feature = "svg")]
    docs: FxMap<DocKey, DocEntry>,
    #[cfg(feature = "svg")]
    doc_bytes: usize,
    pub bytes: usize,
    has_used: bool,
    #[cfg(feature = "svg")]
    docs_has_used: bool,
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
type DocKey = (IconCacheKey, Option<[u8; 4]>);

#[cfg(feature = "svg")]
struct DocEntry {
    doc: Arc<rune_svg::SvgDocument>,
    bytes: usize,
    used: bool,
}

#[cfg(feature = "svg")]
#[derive(Clone, Copy)]
enum ReloadSource<'a> {
    Static(&'static str),
    Dynamic(&'a OwnedIcon),
}

#[cfg(feature = "svg")]
enum ReloadBody {
    Static(&'static str),
    Dynamic(Arc<str>),
}

#[cfg(feature = "svg")]
impl ReloadBody {
    #[inline]
    fn as_str(&self) -> &str {
        match self {
            Self::Static(s) => s,
            Self::Dynamic(s) => s,
        }
    }
}

impl ColorIcons {
    #[cfg(feature = "svg")]
    #[inline]
    fn docs_bytes(&self) -> usize {
        self.doc_bytes.saturating_add(crate::atlas::cache_gauge::hashbrown_map_bytes(
            self.docs.capacity(),
            std::mem::size_of::<(DocKey, DocEntry)>(),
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

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_used(&self) -> bool {
        self.has_used
    }

    #[cfg(all(any(test, feature = "test-hooks"), feature = "svg"))]
    pub fn docs_has_used(&self) -> bool {
        self.docs_has_used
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
        self.has_used &= !self.images.is_empty() || !self.dynamic_kinds.is_empty();
        #[cfg(feature = "svg")]
        let removed_doc = {
            let mut removed = false;
            self.docs.retain(|k, e| {
                if k.0 == key {
                    self.doc_bytes = self.doc_bytes.saturating_sub(e.bytes);
                    removed = true;
                    false
                } else {
                    true
                }
            });
            self.docs_has_used &= !self.docs.is_empty();
            removed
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
        self.docs_has_used = !self.docs.is_empty();
    }

    #[cfg(feature = "svg")]
    fn get_or_compile_doc(
        &mut self,
        key: DocKey,
        body: &str,
        vb: [f32; 4],
    ) -> Option<(Arc<rune_svg::SvgDocument>, bool)> {
        if let Some(entry) = self.docs.get_mut(&key) {
            entry.used = true;
            let doc = Arc::clone(&entry.doc);
            self.docs_has_used = true;
            return Some((doc, true));
        }
        let doc = Arc::new(compile_doc(body, vb, key.1)?);
        let bytes = doc.estimated_bytes();
        let mut cached = false;
        if bytes <= MAX_DOC_BYTES {
            if self.docs.len() >= MAX_DOCS || self.doc_bytes.saturating_add(bytes) > MAX_DOC_BYTES {
                self.prune_unused_docs();
            }
            if self.docs.len() < MAX_DOCS && self.doc_bytes.saturating_add(bytes) <= MAX_DOC_BYTES {
                self.doc_bytes = self.doc_bytes.saturating_add(bytes);
                self.docs.insert(key, DocEntry { doc: Arc::clone(&doc), bytes, used: true });
                self.docs_has_used = true;
                cached = true;
            }
        }
        Some((doc, cached))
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
            self.has_used = !self.images.is_empty() || !self.dynamic_kinds.is_empty();
        }
        shrink_or_reset(&mut self.images);
        shrink_or_reset(&mut self.dynamic_kinds);
        shrink_or_reset(&mut self.kinds);
        #[cfg(feature = "svg")]
        {
            self.prune_unused_docs();
            shrink_or_reset(&mut self.docs);
        }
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
        self.has_used &= !self.dynamic_kinds.is_empty();
        #[cfg(feature = "svg")]
        {
            self.docs = FxMap::default();
            self.doc_bytes = 0;
            self.docs_has_used = false;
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
        if self.dynamic_kinds.len() > MAX_DYNAMIC_KINDS {
            self.dynamic_kinds.retain(|_, (_, used)| *used);
            dirty = true;
        }
        if std::mem::take(&mut self.has_used) {
            self.images.values_mut().for_each(|e| e.used = false);
            for (_, used) in self.dynamic_kinds.values_mut() {
                *used = false;
            }
        }
        #[cfg(feature = "svg")]
        {
            if self.doc_bytes > MAX_DOC_BYTES || self.docs.len() > MAX_DOCS {
                self.prune_unused_docs();
                dirty = true;
            }
            if std::mem::take(&mut self.docs_has_used) {
                for entry in self.docs.values_mut() {
                    entry.used = false;
                }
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
                    self.color_icons.has_used = true;
                    return (key, k);
                }
                let classified = classify(IconData::from_owned(icon), key, &mut self.animated_icons);
                *occ.get_mut() = (classified, true);
                self.color_icons.has_used = true;
                self.color_icons.sync_gauge();
                (key, classified)
            }
            std::collections::hash_map::Entry::Vacant(vac) => {
                let classified = classify(IconData::from_owned(icon), key, &mut self.animated_icons);
                if !at_cap {
                    vac.insert((classified, true));
                    self.color_icons.has_used = true;
                    self.color_icons.sync_gauge();
                } else {
                    self.color_icons.dynamic_kinds.retain(|_, (_, used)| *used);
                    if self.color_icons.dynamic_kinds.len() < MAX_DYNAMIC_KINDS {
                        self.color_icons.dynamic_kinds.insert(id, (classified, true));
                        self.color_icons.has_used = true;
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
        self.color_icon_inner(
            IconData::from_icon(icon),
            #[cfg(feature = "svg")]
            ReloadSource::Static(icon.body),
            key,
            k,
            px,
            color,
            one,
            stroke_scale,
        )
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
                self.color_icon_inner(
                    IconData::from_owned(owned),
                    #[cfg(feature = "svg")]
                    ReloadSource::Dynamic(owned),
                    key,
                    k,
                    px,
                    color,
                    one,
                    stroke_scale,
                )
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn color_icon_inner(
        &mut self,
        icon: IconData<'_>,
        #[cfg(feature = "svg")] reload_src: ReloadSource<'_>,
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
            self.color_icons.has_used = true;
        } else {
            let one_rgb = match paint {
                Paint::One(rgb) => Some(rgb),
                Paint::Own | Paint::Current(_) => None,
            };
            let pixels = rasterize(
                #[cfg(feature = "svg")]
                &mut self.color_icons,
                #[cfg(feature = "svg")]
                key,
                #[cfg(feature = "svg")]
                reload_src,
                icon,
                px,
                paint.current_rgba(),
                one_rgb,
                scale,
            );
            self.color_icons.bytes = self
                .color_icons
                .bytes
                .saturating_add(pixels.as_ref().map_or(0, bytes_of));
            self.color_icons.images.insert(cache_key, Entry { pixels, used: true });
            self.color_icons.has_used = true;
            self.color_icons.sync_gauge();
        }
        // Keep the trailing `.get(&cache_key)` because returning `entry.pixels.as_ref()` from
        // `get_mut` triggers NLL against the miss branch, and `HashMap::entry` cannot call
        // `sync_gauge()` (which reads `images.capacity()`) after `VacantEntry::insert`.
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
        return if contains_ascii_ci(b, b"currentcolor") || has_markup_escape(b) { Kind::ColorAndCurrent } else { Kind::Color };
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

fn contains_ascii_ci(haystack: &str, needle: &[u8]) -> bool {
    haystack.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

fn has_markup_escape(s: &str) -> bool {
    s.as_bytes().iter().any(|&b| b == b'&' || b == b'\\')
}

/// Returns `true` when `rune-svg` may resolve `currentColor` eagerly during compilation rather
/// than symbolically at render time (`feFlood`, `feDropShadow`, CSS `drop-shadow(...)`, `url(...)`
/// fallback paints, standalone `color=`/`color:`, or XML/CSS escapes `&`/`\`).
#[cfg(feature = "svg")]
fn is_tint_sensitive(body: &str) -> bool {
    if has_markup_escape(body) || contains_ascii_ci(body, b"drop-shadow") {
        return true;
    }
    if !contains_ascii_ci(body, b"currentcolor") {
        return false;
    }
    if contains_ascii_ci(body, b"feflood")
        || contains_ascii_ci(body, b"fedropshadow")
        || contains_ascii_ci(body, b"url(")
    {
        return true;
    }
    let bytes = body.as_bytes();
    bytes.windows(5).enumerate().any(|(i, w)| {
        w.eq_ignore_ascii_case(b"color")
            && i.checked_sub(1).is_none_or(|p| !bytes[p].is_ascii_alphanumeric() && bytes[p] != b'-')
            && bytes[i + 5..].iter().find(|b| !b.is_ascii_whitespace()).is_some_and(|&b| b == b'=' || b == b':')
    })
}

#[cfg(feature = "svg")]
fn compile_doc(body: &str, vb: [f32; 4], tint: Option<[u8; 4]>) -> Option<rune_svg::SvgDocument> {
    let base = &*SVG_ICON_COMPILE_OPTIONS;
    if let Some(cc) = tint {
        let mut opts = base.clone();
        opts.current_color = cc;
        rune_svg::SvgDocument::from_fragment(body, vb, &opts).ok()
    } else {
        rune_svg::SvgDocument::from_fragment(body, vb, base).ok()
    }
}

#[cfg(feature = "svg")]
fn rasterize(
    cache: &mut ColorIcons,
    key: IconCacheKey,
    reload_src: ReloadSource<'_>,
    icon: IconData<'_>,
    px: u32,
    current_rgba: [u8; 4],
    one_rgb: Option<[u8; 3]>,
    stroke_scale: f32,
) -> Option<Pixels> {
    if px == 0 {
        return None;
    }
    let vb = icon.view_box()?;
    let tint = is_tint_sensitive(icon.body).then_some(current_rgba);
    let (doc, cached) = cache.get_or_compile_doc((key, tint), icon.body, vb)?;
    let (w, h, rgba) = render_doc(&doc, px, current_rgba, one_rgb, stroke_scale)?;
    // Keep `on_reload` strictly weak against `SvgDocument` so pruned or rejected docs are never
    // retained outside `docs`; skip `set_gpu_only` when the doc was rejected or when a dynamic
    // icon's retained markup is at least as large as the RGBA raster itself.
    let reload_body = if cached {
        match reload_src {
            ReloadSource::Static(s) => Some(ReloadBody::Static(s)),
            ReloadSource::Dynamic(owned) if owned.body().len() < rgba.len() => {
                Some(ReloadBody::Dynamic(Arc::clone(owned.body_arc())))
            }
            ReloadSource::Dynamic(_) => None,
        }
    } else {
        None
    };
    let pixels = Pixels::new();
    if let Some(source) = reload_body {
        let weak = Arc::downgrade(&doc);
        pixels.set_gpu_only(w, h, rgba);
        let expected_gen = pixels.signature().1;
        pixels.on_reload(move |target| {
            if target.signature().1 != expected_gen {
                return;
            }
            let rendered = if let Some(d) = weak.upgrade() {
                render_doc(&d, px, current_rgba, one_rgb, stroke_scale)
            } else {
                compile_doc(source.as_str(), vb, tint)
                    .and_then(|d| render_doc(&d, px, current_rgba, one_rgb, stroke_scale))
            };
            if let Some((rw, rh, bytes)) = rendered {
                target.restore_gpu_only_if_generation(expected_gen, rw, rh, bytes);
            }
            // On failure or stale generation, `reload_episode` stays latched so reloads never loop per frame.
        });
    } else {
        pixels.set(w, h, rgba);
    }
    Some(pixels)
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-color-icons", not(feature = "svg")))]
fn rasterize(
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
    _: IconData<'_>,
    _: u32,
    _: [u8; 4],
    _: Option<[u8; 3]>,
    _: f32,
) -> Option<Pixels> {
    None
}
