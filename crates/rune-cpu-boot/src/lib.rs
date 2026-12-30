//! A window's first frame painted on the CPU, for the moment before any GPU device exists.
//!
//! `paint` takes the same draw data the renderer consumes for a frame (the instance list after
//! layout, the glyph atlas pages and the image atlas pages) and fills a `Bgra8` buffer with the
//! bytes the GPU would write to a `Bgra8Unorm` swap chain for it: tiles of 64 × 32 pixels run
//! across threads, each instance blended into the 8-bit target in sRGB encoding as the GPU
//! blends (`Renderer::srgb_blend`), with the uber shader's coverage for each kind (`shade.rs`
//! mirrors shader.wgsl function for function).
//!
//! Text comes from the same masks the GPU samples. With [`attach_text`] the text system queues
//! Windfoil masks as it does for a renderer that fills them, and [`fill_masks`] fills them across
//! threads with the coverage function the GPU fill's shader runs (`text::outline::coverage`).
//! Those masks then belong to the CPU copy of the atlas: the GPU's first frame uploads and
//! samples the same texels, so text doesn't change at the hand-over.
//!
//! What it doesn't draw it doesn't guess at: [`Scene::needs_gpu`] names the first thing in a
//! frame that only the GPU can draw (a blurred or isolated layer, a backdrop blur, a compositor's
//! effect slot, a native surface, a glyph drawn from its outline), and `paint` refuses that frame
//! with the same answer. The supported set is the list in `NeedsGpu`'s negation, kept small on
//! purpose: a second renderer that drifts from the first shows as a flicker at the hand-over, so
//! [`drift`] counts how many pixels the GPU's frame changed when it took over.
//!
//! Nothing here runs or allocates until it's called: no statics to initialise, no tables.

use rune_image::pixels::ImageAtlas;
use rune_paint::{BackdropFilterDraw, EffectBackdropDraw, Instance, Kind, SpatialNode};
use rune_text::{Atlas, FontSmoothing};

mod needs_gpu;
pub use needs_gpu::NeedsGpu;

mod backdrop;
#[cfg(not(feature = "test-hooks"))]
mod bin;
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub mod bin;
mod blend;
mod cache;
mod damage;
mod drift;
#[cfg(not(feature = "test-hooks"))]
mod effect;
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub mod effect;
mod fill;
mod image_stamps;
mod painter;
mod pool;
mod raster;
#[doc(hidden)]
pub mod record;
mod scroll;
mod shade;
mod software_fx;
#[doc(hidden)]
pub mod subtree;

#[cfg(test)]
mod dither_tests;
#[cfg(test)]
mod edge_coverage_tests;
#[cfg(test)]
mod image_stamps_tests;
#[cfg(test)]
mod software_fx_tests;
#[cfg(test)]
mod spatial_damage_tests;
#[cfg(test)]
mod spatial_scroll_tests;
#[cfg(test)]
mod spatial_span_tests;
#[cfg(test)]
mod subtree_tests;
#[cfg(test)]
mod tests;

pub use drift::{Drift, Pixels, drift, drift_wanted, last_drift};
pub use effect::{CpuBackdrop, CpuEffectHook, CpuEffectSite, CpuEffectTarget, CpuPixelFormat};
pub use fill::{FillReport, attach_text, fill_masks};
pub use painter::{CpuPainter, Painted};
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub use painter::LayerCacheStats;
#[doc(hidden)]
pub use pool::Pool;
#[doc(hidden)]
pub use scroll::{ScrollBlit, UploadPlan};
pub use software_fx::{
    CpuShaderEval, CpuShaderSite, InstanceBlendDraw, LayerClipMaskDraw, LayerColorFilterDraw,
    LayerPaintShaderDraw, LayerRenderEffectDraw, PathFillRule, PathVerb, apply_color_filter_bgra,
    apply_render_effect_bgra, blur_bgra_premul, rasterize_hairline_mask,
    rasterize_paint_shader_bgra, rasterize_path_mask, skia_blend_bgra_u8, skia_blend_premul_f32,
    skia_preserves_transparent_source,
};
pub(crate) use software_fx::{hash_spatial_nodes, shift_spatial_nodes_clips, spatial_node_at};
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub use shade::image as shade_image;

/// Inline storage for up to `N` atlas pages so steady-frame `Scene::new` performs zero heap
/// allocations in the common case (0..=4 pages), spilling to `Vec` only when a scene exceeds `N`.
#[derive(Clone)]
enum SmallPages<T: Clone + Default, const N: usize> {
    Inline { items: [T; N], len: usize },
    Heap(Vec<T>),
}

impl<T: Clone + Default, const N: usize> std::ops::Deref for SmallPages<T, N> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        match self {
            Self::Inline { items, len } => &items[..*len],
            Self::Heap(v) => v.as_slice(),
        }
    }
}

impl<'b, T: Clone + Default, const N: usize> IntoIterator for &'b SmallPages<T, N> {
    type Item = &'b T;
    type IntoIter = std::slice::Iter<'b, T>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<T: Clone + Default, const N: usize> FromIterator<T> for SmallPages<T, N> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut items = std::array::from_fn(|_| T::default());
        let mut len = 0usize;
        let mut iter = iter.into_iter();
        while len < N {
            let Some(item) = iter.next() else {
                return Self::Inline { items, len };
            };
            items[len] = item;
            len += 1;
        }
        let Some(extra) = iter.next() else {
            return Self::Inline { items, len };
        };
        let mut v = Vec::with_capacity(N + 1 + iter.size_hint().0);
        v.extend(items);
        v.push(extra);
        v.extend(iter);
        Self::Heap(v)
    }
}

/// One frame's draw data, borrowed from the runtime that built it.
pub struct Scene<'a> {
    instances: &'a [Instance],
    glyph_pages: SmallPages<std::borrow::Cow<'a, [u8]>, 4>,
    /// The outline store, for glyphs drawn from their outlines (text whose scale moves).
    outlines: Option<&'a rune_text::outline::OutlineStore>,
    images: SmallPages<Image<'a>, 4>,
    size: (u32, u32),
    clear: [f32; 4],
    /// The frame's text draws subpixel masks blended by channel (`Atlas::lcd`).
    lcd: bool,
    srgb_blend: bool,
    native_surfaces: bool,
    compositor: bool,
    smoothing: Option<FontSmoothing>,
    /// How many times the atlas has evicted a page (`Atlas::resets`): a glyph at the same place
    /// may be another mask after one.
    atlas_resets: u64,
    /// Packed explicit scroll-fade stops (`Runtime::fade_stops`), matching `Globals::flags[2..4]`.
    fade_stops: [f32; 2],
    /// Non-identity 5×4 sRGB colour matrices attached to `Kind::BackdropBlur` records.
    backdrop_filters: &'a [BackdropFilterDraw],
    /// Instance-index offset added before looking up `backdrop_filters` (non-zero in `Scene::part`).
    backdrop_filter_offset: u32,
    /// Sparse bounded/coalesced `El::effect_backdrop` side-table (`Runtime::effect_backdrops`).
    effect_backdrops: &'a [EffectBackdropDraw],
    /// Root window-space instance stream (unchanged in `Scene::part_at` so isolated effect hooks
    /// inspect root window-space `&Instance` and `index`).
    root_instances: &'a [Instance],
    /// Instance-index offset inside `root_instances` (non-zero in `Scene::part_at`).
    root_index_offset: u32,
    /// Window device-pixel origin of this target (`[0.0, 0.0]` on the root target).
    origin: [f32; 2],
    /// Whether this scene renders an isolated offscreen layer target.
    in_layer: bool,
    /// Caller-asserted hint that every active CPU effect slot paints the same pixels as last frame.
    effects_unchanged: bool,
    /// Internal switch enabled by `paint_with` / `CpuPainter::paint_with`.
    cpu_effects: bool,
    /// When true, degradable GPU-only features paint live without their GPU-only modifier while a
    /// mid-session GPU handover builds off the UI thread (`NeedsGpu::is_degradable`).
    degraded: bool,
    /// Apply element-local TPDF dithering to gradients and soft shadows on 8-bit targets.
    dither: bool,
    /// Per-frame flattened spatial node table (slot `0` is always [`SpatialNode::IDENTITY`]).
    spatial_nodes: &'a [SpatialNode],
    /// Opt-in software layer-effect and general-transform side-tables (`Scene::software_effects`).
    sw_fx: software_fx::SoftwareFx<'a>,
}

/// A scene's switches (`Scene::flags`).
#[derive(Clone, Copy, PartialEq, Debug)]
struct Flags {
    srgb_blend: bool,
    native_surfaces: bool,
    compositor: bool,
    lcd: bool,
    smoothing: Option<FontSmoothing>,
    fade_stops: [u32; 2],
    cpu_effects: bool,
    degraded: bool,
    dither: bool,
    spatial_hash: u64,
    sw_fx_hash: u64,
}

/// An image atlas page: RGBA8 texels, `width * 4` bytes a row.
#[derive(Clone, Default)]
pub struct Image<'a> {
    width: u32,
    data: std::borrow::Cow<'a, [u8]>,
    /// Unique monotonic identity of the originating [`ImagePage`] (`0` when synthetic/untracked).
    page_id: u64,
    /// Monotonic content epoch of the originating [`ImagePage`] (`0` when synthetic/untracked).
    content_gen: u64,
}

impl<'a> Image<'a> {
    /// Synthetic or recorded page without an [`ImageAtlas`] content epoch (always hashed on demand).
    #[inline]
    #[doc(hidden)]
    pub fn untracked(width: u32, data: std::borrow::Cow<'a, [u8]>) -> Self {
        Self { width, data, page_id: 0, content_gen: 0 }
    }

    #[inline]
    fn is_tracked(&self) -> bool {
        self.page_id != 0 && self.content_gen != 0
    }
}

impl<'a> Scene<'a> {
    /// The frame `instances` draws with `atlas`'s glyph masks and `images`' pages into a
    /// `size` (device pixels) target cleared to `clear` (`Runtime::clear_color`), blending in
    /// sRGB encoding as windows do by default.
    pub fn new(instances: &'a [Instance], atlas: &'a Atlas, images: &'a ImageAtlas, size: (u32, u32), clear: [f32; 4]) -> Self {
        let images = images.pages.iter().enumerate().map(|(index, p)| {
            if !p.data().is_empty() {
                Image {
                    width: p.width,
                    data: std::borrow::Cow::Borrowed(p.data()),
                    page_id: p.page_id(),
                    content_gen: p.content_gen(),
                }
            } else if p.is_active() {
                // Reconstructed via `read_page_rgba` from live `Pixels` / streamed sources that can
                // advance without bumping `ImagePage::content_gen`: keep untracked so CPU damage
                // and layer caches always hash the live texels directly.
                Image::untracked(p.width, std::borrow::Cow::Owned(images.read_page_rgba(index)))
            } else {
                Image {
                    width: p.width,
                    data: std::borrow::Cow::Borrowed(&[][..]),
                    page_id: p.page_id(),
                    content_gen: p.content_gen(),
                }
            }
        }).collect();
        Self::from_image_pages(instances, atlas, images, size, clear)
    }

    fn from_image_pages(instances: &'a [Instance], atlas: &'a Atlas, images: SmallPages<Image<'a>, 4>, size: (u32, u32), clear: [f32; 4]) -> Self {
        let glyph_pages = (0..atlas.page_count()).map(|p| {
            match atlas.page_data(p) {
                Some(data) if !data.is_empty() => std::borrow::Cow::Borrowed(data),
                _ if atlas.has_sparse_masks(p) => std::borrow::Cow::Owned(atlas.read_page_alpha(p)),
                _ => std::borrow::Cow::Borrowed(&[][..]),
            }
        }).collect();
        Scene { instances, glyph_pages, outlines: Some(&atlas.outlines), images, size, clear, lcd: atlas.lcd, srgb_blend: true, native_surfaces: false, compositor: false, smoothing: None, atlas_resets: atlas.resets(), fade_stops: [0.0; 2], backdrop_filters: &[], backdrop_filter_offset: 0, effect_backdrops: &[], root_instances: instances, root_index_offset: 0, origin: [0.0; 2], in_layer: false, effects_unchanged: false, cpu_effects: false, degraded: false, dither: true, spatial_nodes: &[SpatialNode::IDENTITY], sw_fx: software_fx::SoftwareFx::default() }
    }

    /// Target dimensions in device pixels (test helper).
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    #[inline]
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Overrides the recorded glyph atlas reset counter (test helper).
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    #[inline]
    pub fn set_atlas_resets(&mut self, resets: u64) {
        self.atlas_resets = resets;
    }

    /// Packed explicit scroll-fade stops (`Runtime::fade_stops`).
    pub fn fade_stops(mut self, stops: [f32; 2]) -> Self {
        self.fade_stops = stops;
        self
    }

    /// Per-frame flattened spatial node table (slot `0` and indices `>= MAX_SPATIAL_NODES` or
    /// past `nodes.len()` resolve to [`SpatialNode::IDENTITY`]).
    #[doc(hidden)]
    pub fn spatial_nodes(mut self, nodes: &'a [SpatialNode]) -> Self {
        self.spatial_nodes = nodes;
        self
    }

    #[inline]
    pub(crate) fn has_active_spatial_nodes(&self) -> bool {
        self.spatial_nodes.len() > 1
    }

    #[inline]
    pub(crate) fn spatial_node(&self, sid: u16) -> SpatialNode {
        spatial_node_at(self.spatial_nodes, sid)
    }

    /// Non-identity 5×4 sRGB colour matrices attached to `Kind::BackdropBlur` records.
    pub fn backdrop_filters(mut self, filters: &'a [BackdropFilterDraw]) -> Self {
        self.backdrop_filters = filters;
        self.backdrop_filter_offset = 0;
        self
    }

    /// Bounded and coalesced `El::effect_backdrop(true)` configurations (`Runtime::effect_backdrops`).
    pub fn effect_backdrops(mut self, draws: &'a [EffectBackdropDraw]) -> Self {
        self.effect_backdrops = draws;
        self
    }

    /// Hints that every active CPU effect slot produces the same pixels as last frame when its
    /// inputs and backdrop are unchanged, enabling 0-tile idle fast paths in `CpuPainter::paint_with`.
    pub fn effects_unchanged(mut self, unchanged: bool) -> Self {
        self.effects_unchanged = unchanged;
        self
    }

    #[inline]
    pub(crate) fn effect_backdrop_at(&self, local_idx: u32) -> Option<EffectBackdropDraw> {
        if self.effect_backdrops.is_empty() {
            return None;
        }
        let root_idx = self.root_index_offset.checked_add(local_idx)?;
        let idx = self
            .effect_backdrops
            .binary_search_by_key(&root_idx, |d| d.at)
            .ok()
            .or_else(|| self.effect_backdrops.iter().position(|d| d.at == root_idx))?;
        self.effect_backdrops.get(idx).copied()
    }

    #[inline]
    pub(crate) fn root_instance(&self, local_idx: u32) -> (u32, &'a Instance) {
        let root_idx = self.root_index_offset.saturating_add(local_idx);
        let inst = self
            .root_instances
            .get(root_idx as usize)
            .unwrap_or(&self.instances[local_idx as usize]);
        (root_idx, inst)
    }

    #[doc(hidden)]
    pub fn with_cpu_effects(&self, on: bool) -> Scene<'a> {
        Scene {
            instances: self.instances, glyph_pages: self.glyph_pages.clone(), outlines: self.outlines, images: self.images.clone(),
            size: self.size, clear: self.clear, lcd: self.lcd, srgb_blend: self.srgb_blend, native_surfaces: self.native_surfaces,
            compositor: self.compositor, smoothing: self.smoothing, atlas_resets: self.atlas_resets, fade_stops: self.fade_stops,
            backdrop_filters: self.backdrop_filters, backdrop_filter_offset: self.backdrop_filter_offset,
            effect_backdrops: self.effect_backdrops, root_instances: self.root_instances,
            root_index_offset: self.root_index_offset, origin: self.origin, in_layer: self.in_layer,
            effects_unchanged: self.effects_unchanged, cpu_effects: on, degraded: self.degraded, dither: self.dither,
            spatial_nodes: self.spatial_nodes, sw_fx: self.sw_fx,
        }
    }

    pub(crate) fn backdrop_filter_at(&self, instance: u32) -> Option<rune_core::color_matrix::ColorMatrix> {
        if self.backdrop_filters.is_empty() {
            return None;
        }
        let target = self.backdrop_filter_offset.checked_add(instance)?;
        let idx = self
            .backdrop_filters
            .binary_search_by_key(&target, |f| f.instance)
            .ok()
            .or_else(|| self.backdrop_filters.iter().position(|f| f.instance == target))?;
        let m = self.backdrop_filters[idx].matrix;
        (m.is_finite() && !m.is_identity()).then_some(m)
    }

    /// Whether the frame blends in sRGB encoding (`Runtime::srgb_blend`). Linear blending needs
    /// the GPU's sRGB target.
    pub fn srgb_blend(mut self, on: bool) -> Self {
        self.srgb_blend = on;
        self
    }

    /// Whether the frame shows native surfaces (`Runtime::surfaces`: video, an embedded browser).
    pub fn native_surfaces(mut self, any: bool) -> Self {
        self.native_surfaces = any;
        self
    }

    /// Whether the window has a compositor (`App::compositor`), which draws into effect slots.
    /// Without one an effect slot draws nothing.
    pub fn compositor(mut self, has: bool) -> Self {
        self.compositor = has;
        self
    }

    /// Whether subpixel text blends by channel, as the GPU's subpixel pipeline does; it does when
    /// the atlas says so, unless the GPU couldn't (no dual-source blending).
    pub fn lcd(mut self, on: bool) -> Self {
        self.lcd = on;
        self
    }

    /// Allows painting degradable GPU-only features live without their GPU-only modifier
    /// (`LayerBlur` unblurred, `ElementShader` unshaded, `TurnedLayer` unrotated, nested
    /// `BackdropBlur` unblurred, `Effect` and `NativeSurface` blank, `LinearBlend` in sRGB)
    /// instead of refusing the frame.
    ///
    /// Non-degradable reasons (`NeedsGpu::SlugText`, `NeedsGpu::OutlineGlyph`,
    /// `NeedsGpu::UnknownKind`, `NeedsGpu::Target`) still fail so the caller keeps the previous
    /// frame until the GPU takes over.
    ///
    /// ```
    /// use rune::render::cpu_boot::{CpuPainter, NeedsGpu, Scene, Target};
    /// use rune::{Color, Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_, _| el().size(32.0, 32.0).fill(Color::WHITE).blur(8.0), (32.0, 32.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// let mut buf = vec![0u8; 32 * 32 * 4];
    /// let mut painter = CpuPainter::new(1);
    /// let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (32, 32), rt.clear_color());
    /// assert_eq!(scene.needs_gpu(), Some(NeedsGpu::LayerBlur));
    /// assert!(painter.paint(&scene.degraded(true), &mut Target::new(&mut buf, 32, 32)).is_ok());
    /// ```
    #[doc(hidden)]
    pub fn degraded(mut self, allow: bool) -> Self {
        self.degraded = allow;
        self
    }

    /// Enables or disables element-local TPDF dithering for gradients and soft shadows (on by default).
    pub fn dither(mut self, on: bool) -> Self {
        self.dither = on;
        self
    }

    /// The same frame's `instances` (starting at `index_offset` inside `self.instances`) in a
    /// `size` target cleared to nothing, with no subpixel text (it blends by channel only over the
    /// window): a turned or cached layer's contents (`raster::turn`, `cache`).
    fn part<'b>(&self, instances: &'b [Instance], size: (u32, u32), index_offset: u32) -> Scene<'b>
    where
        'a: 'b,
    {
        self.part_at(instances, size, index_offset, self.origin)
    }

    pub(crate) fn part_at<'b>(&self, instances: &'b [Instance], size: (u32, u32), index_offset: u32, origin: [f32; 2]) -> Scene<'b>
    where
        'a: 'b,
    {
        Scene {
            instances, glyph_pages: self.glyph_pages.clone(), outlines: self.outlines, images: self.images.clone(),
            size, clear: [0.0; 4], lcd: false, srgb_blend: self.srgb_blend, native_surfaces: false,
            compositor: self.compositor, smoothing: self.smoothing, atlas_resets: self.atlas_resets,
            fade_stops: self.fade_stops, backdrop_filters: self.backdrop_filters,
            backdrop_filter_offset: self.backdrop_filter_offset.saturating_add(index_offset),
            effect_backdrops: self.effect_backdrops, root_instances: self.root_instances,
            root_index_offset: self.root_index_offset.saturating_add(index_offset),
            origin, in_layer: true, effects_unchanged: self.effects_unchanged,
            cpu_effects: self.cpu_effects, degraded: self.degraded, dither: self.dither,
            spatial_nodes: self.spatial_nodes, sw_fx: self.sw_fx.for_child_part(),
        }
    }

    /// The scene-wide switches, which a frame that only recolours keeps.
    fn flags(&self) -> Flags {
        Flags { srgb_blend: self.srgb_blend, native_surfaces: self.native_surfaces, compositor: self.compositor, lcd: self.lcd, smoothing: self.smoothing, fade_stops: [self.fade_stops[0].to_bits(), self.fade_stops[1].to_bits()], cpu_effects: self.cpu_effects, degraded: self.degraded, dither: self.dither, spatial_hash: hash_spatial_nodes(self.spatial_nodes), sw_fx_hash: self.sw_fx.state_hash() }
    }

    /// The text's font smoothing (`Runtime::font_smoothing`): Slug's coverage has no CPU form.
    pub fn font_smoothing(mut self, mode: FontSmoothing) -> Self {
        self.smoothing = Some(mode);
        self
    }

    /// The first thing in this frame only the GPU can draw, or None when `paint` draws all of it.
    pub fn needs_gpu(&self) -> Option<NeedsGpu> {
        self.needs_gpu_cause().map(|(why, _)| why)
    }

    /// Whether a `Kind::Glyph` instance cannot be rasterized on the CPU:
    /// - an outline glyph (`radii[3] > 0`) using Slug coverage or with no outline store, or
    /// - a bitmap glyph (`radii[3] <= 0`) whose atlas page is absent or empty (fewer than one
    ///   `ATLAS_SIZE`-wide row, where `raster::glyph` would otherwise omit the glyph silently).
    #[inline]
    fn glyph_needs_gpu(&self, i: &Instance) -> bool {
        if i.radii[3] > 0.0 {
            return self.outlines.is_none()
                || (!self.sw_fx.enabled
                    && i.border[3] == rune_paint::shader_consts::OUTLINE_MODE_SLUG as f32);
        }
        let page = i.params[2];
        if !page.is_finite() || page < 0.0 {
            return true;
        }
        self.glyph_pages
            .get(page as usize)
            .is_none_or(|mask| mask.len() < rune_paint::ATLAS_SIZE as usize)
    }

    /// Unrepresentable instance-level hard blockers (`ElementShader`, `LayerMask`, compositor
    /// `Effect`, `OutlineGlyph` including absent/empty bitmap glyph pages, or `UnknownKind`).
    fn hard_instance_needs_gpu_cause(&self) -> Option<(NeedsGpu, Option<usize>)> {
        self.instances.iter().enumerate().find_map(|(idx, i)| {
            let why = match i.kind() {
                Some(Kind::Layer) if i.params[3] == rune_paint::LAYER_SHADER_PARAM && !self.can_sw_layer_shader(idx) => NeedsGpu::ElementShader,
                Some(Kind::Layer) if i.params[3] == rune_paint::LAYER_RENDER_EFFECT_PARAM && !self.can_sw_layer_render_effect(idx) => NeedsGpu::ElementShader,
                Some(Kind::Layer) if i.params[3] == rune_paint::LAYER_MASK_PARAM && !self.can_sw_layer_mask(idx) => NeedsGpu::LayerMask,
                Some(Kind::Effect) if self.compositor && !self.cpu_effects => NeedsGpu::Effect,
                Some(Kind::Glyph) if self.glyph_needs_gpu(i) => NeedsGpu::OutlineGlyph,
                Some(_) => return None,
                None => NeedsGpu::UnknownKind,
            };
            Some((why, Some(idx)))
        })
    }

    /// The first thing in this frame only the GPU can draw, together with the offending index in
    /// `self.instances` when the cause is a specific instance (and `None` for scene-wide switches
    /// like [`NeedsGpu::NativeSurface`], [`NeedsGpu::SlugText`], and [`NeedsGpu::LinearBlend`]).
    ///
    /// Unrepresentable hard blockers (`NativeSurface`, `SlugText`, and instance-level hard
    /// blockers when `!self.srgb_blend`) take priority over [`NeedsGpu::LinearBlend`] so a mixed
    /// frame containing e.g. `NativeSurface` + `LinearBlend` never degrades as `LinearBlend`.
    #[doc(hidden)]
    pub fn needs_gpu_cause(&self) -> Option<(NeedsGpu, Option<usize>)> {
        if self.native_surfaces { return Some((NeedsGpu::NativeSurface, None)); }
        if self.smoothing == Some(FontSmoothing::Slug) && !self.sw_fx.enabled { return Some((NeedsGpu::SlugText, None)); }
        if !self.srgb_blend && !self.sw_fx.enabled {
            return self
                .hard_instance_needs_gpu_cause()
                .or(Some((NeedsGpu::LinearBlend, None)));
        }
        // How many layer scopes are open: a backdrop blur inside one reads that layer's target.
        let mut depth = 0u32;
        self.instances.iter().enumerate().find_map(|(idx, i)| {
            let why = match i.kind() {
                Some(Kind::Layer) if i.params[2] != 0.0 && !self.can_sw_layer_blur(i) => NeedsGpu::LayerBlur,
                Some(Kind::Layer) if i.params[3] == rune_paint::LAYER_SHADER_PARAM && !self.can_sw_layer_shader(idx) => NeedsGpu::ElementShader,
                Some(Kind::Layer) if i.params[3] == rune_paint::LAYER_RENDER_EFFECT_PARAM && !self.can_sw_layer_render_effect(idx) => NeedsGpu::ElementShader,
                Some(Kind::Layer) if i.params[3] == rune_paint::LAYER_MASK_PARAM && !self.can_sw_layer_mask(idx) => NeedsGpu::LayerMask,
                Some(Kind::Layer) if i.params[3] == rune_paint::LAYER_MOTION_BLUR_PARAM && !self.can_sw_layer_motion_blur(idx) => NeedsGpu::LayerMotionBlur,
                Some(Kind::Layer) if i.params[3] == rune_paint::LAYER_SCROLL_FADE_BLUR_PARAM && !self.can_sw_layer_scroll_fade_blur(idx) => NeedsGpu::ScrollFadeBlur,
                Some(Kind::Layer) if i.params[3] == rune_paint::LAYER_DROP_SHADOW_PARAM && !self.can_sw_layer_drop_shadow(idx) => NeedsGpu::LayerDropShadow,
                // A general affine, perspective, or non-quarter turn needs the GPU unless `software_effects` is on.
                Some(Kind::Layer) if ((i.is_affine_layer() || i.is_perspective_layer() || (i.border[1] != 0.0 && bin::quarter(i).is_none())) && !self.can_sw_layer_transform(i)) || (!self.sw_fx.enabled && ((!i.layer_filter().is_linear() || i.layer_mips()) && (i.border[1] != 0.0 || i.params[3] == 1.0) || (i.layer_blend() == rune_core::Blend::PlusLighter && i.spatial_id() != 0 && { let off = self.spatial_node(i.spatial_id()).offset; off[0] != 0.0 || off[1] != 0.0 }))) => NeedsGpu::TurnedLayer,
                Some(Kind::Layer) => { depth += 1; return None; }
                Some(Kind::LayerEnd) => { depth = depth.saturating_sub(1); return None; }
                Some(Kind::BackdropBlur) if depth > 0 && !self.sw_fx.enabled => NeedsGpu::BackdropBlur,
                Some(Kind::Effect) if self.compositor && !self.cpu_effects => NeedsGpu::Effect,
                // Slug's rays (coverage 1), missing outline store, or absent/empty bitmap glyph pages.
                Some(Kind::Glyph) if self.glyph_needs_gpu(i) => NeedsGpu::OutlineGlyph,
                Some(
                    Kind::Rect | Kind::Shadow | Kind::Glyph | Kind::Inset | Kind::Gradient
                    | Kind::Segment | Kind::Triangle | Kind::Image | Kind::Dashed | Kind::Radial
                    | Kind::Effect | Kind::BackdropBlur,
                ) => return None,
                None => NeedsGpu::UnknownKind,
            };
            Some((why, Some(idx)))
        })
    }

    /// The first reason this scene cannot paint in its current mode: identical to
    /// [`Scene::needs_gpu`] when `degraded` is false, or only non-degradable reasons
    /// (`SlugText`, `OutlineGlyph`, `UnknownKind`) when `degraded` is true.
    pub(crate) fn blocking_needs_gpu(&self) -> Option<NeedsGpu> {
        self.blocking_needs_gpu_cause().map(|(why, _)| why)
    }

    /// The first non-cosmetic (`!NeedsGpu::is_cosmetic_modifier`) reason this scene needs the GPU,
    /// together with its offending instance index when the cause is a specific instance.
    ///
    /// Checks unrepresentable hard blockers (`NativeSurface`, `SlugText`, `ElementShader`,
    /// `LayerMask`, `Effect`, `OutlineGlyph` including absent/empty bitmap glyph pages, and
    /// `UnknownKind`) before [`NeedsGpu::LinearBlend`]. Called when [`Scene::needs_gpu_cause`]
    /// reports a cosmetic modifier first so a later hard blocker in the same frame is never
    /// misclassified as cosmetic-only.
    #[doc(hidden)]
    pub fn hard_needs_gpu_cause(&self) -> Option<(NeedsGpu, Option<usize>)> {
        if self.native_surfaces { return Some((NeedsGpu::NativeSurface, None)); }
        if self.smoothing == Some(FontSmoothing::Slug) && !self.sw_fx.enabled { return Some((NeedsGpu::SlugText, None)); }
        if let Some(hard) = self.hard_instance_needs_gpu_cause() {
            return Some(hard);
        }
        if !self.srgb_blend && !self.sw_fx.enabled { return Some((NeedsGpu::LinearBlend, None)); }
        None
    }

    /// Like [`Scene::needs_gpu_cause`], returning only non-degradable reasons and their offending
    /// instance index when `self.degraded` is true.
    #[doc(hidden)]
    pub fn blocking_needs_gpu_cause(&self) -> Option<(NeedsGpu, Option<usize>)> {
        if !self.degraded {
            return self.needs_gpu_cause();
        }
        if self.smoothing == Some(FontSmoothing::Slug) && !self.sw_fx.enabled {
            return Some((NeedsGpu::SlugText, None));
        }
        self.instances.iter().enumerate().find_map(|(idx, i)| match i.kind() {
            Some(Kind::Glyph) if self.glyph_needs_gpu(i) => {
                Some((NeedsGpu::OutlineGlyph, Some(idx)))
            }
            Some(_) => None,
            None => Some((NeedsGpu::UnknownKind, Some(idx))),
        })
    }
}

/// Where `paint` writes: `width × height` pixels, four bytes each in memory order B, G, R, A,
/// `stride` bytes from one row's start to the next, row 0 at the top.
pub struct Target<'a> {
    pixels: &'a mut [u8],
    width: u32,
    height: u32,
    stride: usize,
}

impl<'a> Target<'a> {
    /// Tightly packed rows (`width * 4` bytes), as a top-down 32-bit DIB section lays them out.
    pub fn new(pixels: &'a mut [u8], width: u32, height: u32) -> Self {
        Target { pixels, width, height, stride: (width as usize).saturating_mul(4) }
    }

    /// Rows `stride` bytes apart.
    pub fn with_stride(pixels: &'a mut [u8], width: u32, height: u32, stride: usize) -> Self {
        Target { pixels, width, height, stride }
    }
}

/// How a `paint` went: each stage's time and what it drew.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub threads: usize,
    /// Binning instances into tiles, on the calling thread.
    pub bin_ns: u64,
    /// Painting every tile, all threads, wall clock.
    pub raster_ns: u64,
    pub total_ns: u64,
    pub tiles: usize,
    /// Instance-tile pairs painted, and those a later opaque instance covering the whole tile
    /// made unnecessary.
    pub binned: usize,
    pub culled: usize,
    /// Tiles cleared to the clear colour (the rest begin under an opaque instance).
    pub cleared: usize,
    /// Pixels written by each path: constant spans, per-pixel shading, glyph texels.
    pub span_px: u64,
    pub shaded_px: u64,
    pub glyph_px: u64,
    /// The longest one tile took: no thread count paints faster.
    pub slowest_tile_ns: u64,
    /// Taking backdrop blurs, on the calling thread between phases.
    pub blur_ns: u64,
    /// Isolated scratch-tile layers (`Show::Render`) planned for this frame.
    pub isolated_layers: usize,
    /// Single-leaf circular cutout scopes evaluated inline (`Show::InlineCutout`).
    pub inline_cutout_layers: usize,
}

/// Paints `scene` into `target` on `threads` threads (the calling one among them), or says why
/// only the GPU can.
pub fn paint(scene: &Scene<'_>, target: &mut Target<'_>, threads: usize) -> Result<Report, NeedsGpu> {
    paint_impl(scene, target, threads, None)
}

/// Paints `scene` into `target` on `threads` threads, invoking `hook` in painter order for each
/// visible `El::effect` slot (with a snapshot of pixels below in `site.backdrop` when
/// `El::effect_backdrop(true)` is set).
pub fn paint_with(
    scene: &Scene<'_>,
    target: &mut Target<'_>,
    threads: usize,
    hook: &mut CpuEffectHook<'_>,
) -> Result<Report, NeedsGpu> {
    let with_fx = scene.with_cpu_effects(true);
    paint_impl(&with_fx, target, threads, Some(hook))
}

fn paint_impl(
    scene: &Scene<'_>,
    target: &mut Target<'_>,
    threads: usize,
    effect_hook: Option<&mut CpuEffectHook<'_>>,
) -> Result<Report, NeedsGpu> {
    if let Some(why) = scene.blocking_needs_gpu() { return Err(why); }
    check_target(scene, target)?;
    let start = rune_core::time::now();
    let bins = bin::Bins::of(scene);
    let binned = rune_core::time::now();
    let tiles: Vec<u32> = (0..bins.tile_count() as u32).collect();
    let exec = raster::Spawn(threads.max(1));
    let mut local_effect = effect::CpuEffectScratch::default();
    let ctx = raster::RunScratch {
        cached: None,
        blur: None,
        effect_scratch: Some(&mut local_effect),
        effect_hook,
    };
    let mut report = raster::run_with_cache(scene, &bins, target, &tiles, &exec, &exec, ctx);
    let done = rune_core::time::now();
    report.bin_ns = ns(binned - start);
    report.raster_ns = ns(done - binned);
    report.total_ns = ns(done - start);
    report.tiles = bins.tile_count();
    report.binned = bins.len();
    report.culled = bins.culled;
    let (isolated_layers, inline_cutout_layers) = bin::layer_counts(&bins.layers);
    report.isolated_layers = isolated_layers;
    report.inline_cutout_layers = inline_cutout_layers;
    Ok(report)
}

/// Whether `target` is `scene`'s size with non-overflowing strides and valid pixel/tile bounds.
fn check_target(scene: &Scene<'_>, target: &Target<'_>) -> Result<(), NeedsGpu> {
    let (w, h) = scene.size;
    let tiles = u64::from(w.div_ceil(bin::TILE_W)) * u64::from(h.div_ceil(bin::TILE_H));
    let need = (w as usize).checked_mul(4).filter(|&r| target.stride >= r)
        .and_then(|r| (h.saturating_sub(1) as usize).checked_mul(target.stride)?.checked_add(r));
    let fits = target.width == w && target.height == h && w <= i32::MAX as u32 && h <= i32::MAX as u32
        && tiles < u64::from(u32::MAX) && need.is_some_and(|n| target.pixels.len() >= n);
    if fits { Ok(()) } else { Err(NeedsGpu::Target) }
}

fn ns(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

/// Clears `v` and shrinks its allocation to `peak` when capacity exceeds `2 × peak`.
#[cfg_attr(
    not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
    allow(dead_code)
)]
#[inline]
fn shrink_hysteresis<T>(v: &mut Vec<T>, peak: usize) {
    v.clear();
    if v.capacity() > peak.saturating_mul(2) {
        v.shrink_to(peak);
    }
}

/// Shrinks `v` to `v.len()` while preserving live contents when capacity exceeds `2 × len`.
#[cfg_attr(
    not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
    allow(dead_code)
)]
#[inline]
fn shrink_live<T>(v: &mut Vec<T>) {
    if v.capacity() > v.len().saturating_mul(2) {
        v.shrink_to(v.len());
    }
}

/// Clears `v` and releases its backing allocation to zero capacity.
#[inline]
fn clear_and_release<T>(v: &mut Vec<T>) {
    v.clear();
    if v.capacity() > 0 {
        v.shrink_to_fit();
    }
}
