//! Opt-in capture-time breakdown of [`ResourceOwner::LayerSurfaces`] by actual allocation class.
//!
//! The breakdown comes from the same walk that fills `owners.layer_surfaces`: every
//! `LayerSurfaces` add goes through one [`LayerTally`], which also records the add in its
//! [`LayerSurfaceClass`] when a capture asks for a breakdown. The class sums therefore equal the
//! owner's `allocated`, `used`, `pinned`, `evictable`, and `in_flight` bytes and allocation count.
//! [`WindowResidency`] does not change: the per-frame publish path asks for no breakdown.

use std::fmt::Write as _;

use rune_image::pixels::ImageAtlas;
use rune_paint::atlas::GlyphAtlas;

use super::{OwnerResidency, ResourceOwner, WindowResidency, texture_logical_bytes};
use crate::{Renderer, pass};

/// One actual `LayerSurfaces` allocation class. Each allocation belongs to exactly one class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LayerSurfaceClass {
    /// Base textures of live monolithic layer targets (`layers.targets`).
    ActiveMonolithic = 0,
    /// Base textures of retained monolithic `El::cache` targets (`layers.retained`).
    RetainedMonolithic = 1,
    /// Base textures of live tiles of tiled `El::cache` layers (`layers.tiled.active`).
    ActiveTiled = 2,
    /// Base textures of retained tiles of tiled `El::cache` layers (`layers.tiled.retained`).
    RetainedTiled = 3,
    /// Layer shader scratch textures on live, retained, tiled, and spare targets.
    ShaderScratch = 4,
    /// Base textures of parked spare targets (`layers.spare`).
    Spare = 5,
    /// Scroll-fade-blur strip source textures. The strip blur scratch stays in `BlurSurfaces`.
    ScrollFadeBlur = 6,
    /// Shared layer projection and quad slab buffers.
    SharedSlabs = 7,
    /// The retained partial-damage texture.
    RetainedDamage = 8,
}

impl LayerSurfaceClass {
    /// Number of allocation classes.
    pub const COUNT: usize = 9;

    /// Every allocation class in canonical slot order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::ActiveMonolithic,
        Self::RetainedMonolithic,
        Self::ActiveTiled,
        Self::RetainedTiled,
        Self::ShaderScratch,
        Self::Spare,
        Self::ScrollFadeBlur,
        Self::SharedSlabs,
        Self::RetainedDamage,
    ];

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Stable snake_case class identifier for exports and diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ActiveMonolithic => "active_monolithic",
            Self::RetainedMonolithic => "retained_monolithic",
            Self::ActiveTiled => "active_tiled",
            Self::RetainedTiled => "retained_tiled",
            Self::ShaderScratch => "shader_scratch",
            Self::Spare => "spare",
            Self::ScrollFadeBlur => "scroll_fade_blur",
            Self::SharedSlabs => "shared_slabs",
            Self::RetainedDamage => "retained_damage",
        }
    }
}

/// Per-class `LayerSurfaces` residency. Only capture-time queries return it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayerSurfacePools {
    classes: [OwnerResidency; LayerSurfaceClass::COUNT],
}

impl LayerSurfacePools {
    pub const ZERO: Self = Self {
        classes: [OwnerResidency::ZERO; LayerSurfaceClass::COUNT],
    };

    /// Residency counters for `class`.
    #[inline]
    pub const fn class(&self, class: LayerSurfaceClass) -> OwnerResidency {
        self.classes[class.index()]
    }

    /// Every class with its counters, in canonical slot order.
    pub fn iter(&self) -> impl Iterator<Item = (LayerSurfaceClass, OwnerResidency)> + '_ {
        LayerSurfaceClass::ALL
            .into_iter()
            .map(|c| (c, self.classes[c.index()]))
    }

    /// Sum across every class. Equals `owners.layer_surfaces` from the same walk.
    pub fn total(&self) -> OwnerResidency {
        let mut total = OwnerResidency::ZERO;
        for class in &self.classes {
            total.add_assign(*class);
        }
        total
    }

    /// Whether the class sums equal `owner` in every byte counter and the allocation count.
    #[inline]
    pub fn reconciles_with(&self, owner: OwnerResidency) -> bool {
        self.total() == owner
    }

    /// Whether every class is zero.
    pub fn is_empty(&self) -> bool {
        // One derived whole-array compare against `ZERO` instead of a per-class iterator walk.
        *self == Self::ZERO
    }

    /// Whether every class satisfies [`OwnerResidency::check_invariants`].
    pub fn check_invariants(&self) -> bool {
        self.classes.iter().all(OwnerResidency::check_invariants)
    }

    /// Appends one line for each non-zero class; zero classes are left out.
    pub fn write_report(&self, out: &mut String, prefix: &str) {
        for (c, r) in self.iter() {
            if r == OwnerResidency::ZERO {
                continue;
            }
            writeln!(
                out,
                "{prefix}{} alloc={} used={} pinned={} evictable={} in_flight={} count={}",
                c.as_str(),
                r.allocated_bytes,
                r.used_bytes,
                r.pinned_bytes,
                r.evictable_bytes,
                r.in_flight_bytes,
                r.allocations,
            )
            .ok();
        }
    }
}

/// How much detail a window's residency publications carry. Each window chooses its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ResidencyDetail {
    /// Owner totals only: the walk that fills [`WindowResidency`] and nothing more.
    #[default]
    Owners = 0,
    /// Owner totals plus the [`LayerSurfacePools`] breakdown, from the same walk.
    LayerPools = 1,
}

impl ResidencyDetail {
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// The detail stored as `v` by [`Self::as_u8`]; any other value reads as [`Self::Owners`].
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        if v == Self::LayerPools as u8 {
            Self::LayerPools
        } else {
            Self::Owners
        }
    }
}

/// One residency publication: owner totals and, when the capture asked for it, the
/// `LayerSurfaces` breakdown from the same walk.
///
/// An owner-only publication has no breakdown (`None`). A breakdown is never carried over from
/// another publication, so `layer_pools()` always describes the same sample as `residency()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidencySample {
    residency: WindowResidency,
    layer_pools: Option<LayerSurfacePools>,
}

impl ResidencySample {
    /// An owner-only publication.
    #[inline]
    pub const fn owners(residency: WindowResidency) -> Self {
        Self {
            residency,
            layer_pools: None,
        }
    }

    /// Pairs `residency` with `layer_pools` from the same walk.
    #[inline]
    pub fn new(residency: WindowResidency, layer_pools: Option<LayerSurfacePools>) -> Self {
        let sample = Self {
            residency,
            layer_pools,
        };
        debug_assert!(sample.reconciles(), "layer pools from another walk");
        sample
    }

    #[inline]
    pub const fn residency(&self) -> WindowResidency {
        self.residency
    }

    /// The `LayerSurfaces` breakdown, or `None` when this publication carried no detail.
    #[inline]
    pub const fn layer_pools(&self) -> Option<LayerSurfacePools> {
        self.layer_pools
    }

    /// Whether the breakdown, when present, sums to `owners.layer_surfaces` in every counter.
    pub fn reconciles(&self) -> bool {
        let owner = self.residency.owner(ResourceOwner::LayerSurfaces);
        self.layer_pools.is_none_or(|p| p.reconciles_with(owner))
    }
}

/// Routes each `LayerSurfaces` add into the owner total and, when a capture asks for a breakdown,
/// into the add's [`LayerSurfaceClass`]. Without a breakdown it changes only the owner total.
pub struct LayerTally<'a> {
    total: &'a mut OwnerResidency,
    pools: Option<&'a mut LayerSurfacePools>,
}

impl<'a> LayerTally<'a> {
    #[inline]
    pub fn new(total: &'a mut OwnerResidency, pools: Option<&'a mut LayerSurfacePools>) -> Self {
        Self { total, pools }
    }

    /// [`OwnerResidency::add_pinned`] on the owner total and on `class`.
    #[inline]
    pub fn add_pinned(&mut self, class: LayerSurfaceClass, allocated: u64, used: u64, n: u32) {
        self.total.add_pinned(allocated, used, n);
        if let Some(pools) = self.pools.as_deref_mut() {
            pools.classes[class.index()].add_pinned(allocated, used, n);
        }
    }

    /// [`OwnerResidency::add_evictable`] on the owner total and on `class`.
    #[inline]
    pub fn add_evictable(&mut self, class: LayerSurfaceClass, allocated: u64, used: u64, n: u32) {
        self.total.add_evictable(allocated, used, n);
        if let Some(pools) = self.pools.as_deref_mut() {
            pools.classes[class.index()].add_evictable(allocated, used, n);
        }
    }

    /// Runs `f` on the owner total and records in `class` exactly what `f` added to it.
    pub fn attribute<R>(
        &mut self,
        class: LayerSurfaceClass,
        f: impl FnOnce(&mut OwnerResidency) -> R,
    ) -> R {
        let before = *self.total;
        let out = f(&mut *self.total);
        if let Some(pools) = self.pools.as_deref_mut() {
            pools.classes[class.index()].add_assign(added_since(before, *self.total));
        }
        out
    }
}

fn added_since(before: OwnerResidency, after: OwnerResidency) -> OwnerResidency {
    OwnerResidency {
        allocated_bytes: after.allocated_bytes.saturating_sub(before.allocated_bytes),
        used_bytes: after.used_bytes.saturating_sub(before.used_bytes),
        pinned_bytes: after.pinned_bytes.saturating_sub(before.pinned_bytes),
        evictable_bytes: after.evictable_bytes.saturating_sub(before.evictable_bytes),
        in_flight_bytes: after.in_flight_bytes.saturating_sub(before.in_flight_bytes),
        allocations: after.allocations.saturating_sub(before.allocations),
    }
}

impl Renderer {
    /// Opt-in capture-time breakdown of `owners.layer_surfaces` by actual allocation class.
    ///
    /// Walks the same pools as [`Renderer::residency`]; `total()` equals its `LayerSurfaces`
    /// owner. Costs nothing on frames that do not call it.
    pub fn layer_surface_pools(&self) -> LayerSurfacePools {
        let (mut layers, mut blur) = (OwnerResidency::ZERO, OwnerResidency::ZERO);
        let mut pools = LayerSurfacePools::ZERO;
        self.collect_layer_surface_residency(
            &mut LayerTally::new(&mut layers, Some(&mut pools)),
            &mut blur,
        );
        debug_assert!(pools.reconciles_with(layers));
        pools
    }

    /// [`Renderer::residency_snapshot`] plus its `LayerSurfaces` breakdown from the same walk.
    pub fn residency_snapshot_with_layer_pools(
        &self,
        window_id: u64,
        atlas: Option<&dyn GlyphAtlas>,
        images: Option<&ImageAtlas>,
    ) -> (WindowResidency, LayerSurfacePools) {
        let mut pools = LayerSurfacePools::ZERO;
        let snap = self.residency_snapshot_into(window_id, atlas, images, Some(&mut pools));
        debug_assert!(pools.reconciles_with(snap.owner(ResourceOwner::LayerSurfaces)));
        (snap, pools)
    }

    /// One residency publication at `detail`: a single walk either way, adding the
    /// `LayerSurfaces` breakdown only for [`ResidencyDetail::LayerPools`].
    pub fn residency_sample(
        &self,
        window_id: u64,
        atlas: Option<&dyn GlyphAtlas>,
        images: Option<&ImageAtlas>,
        detail: ResidencyDetail,
    ) -> ResidencySample {
        match detail {
            ResidencyDetail::Owners => {
                ResidencySample::owners(self.residency_snapshot(window_id, atlas, images))
            }
            ResidencyDetail::LayerPools => {
                let (snap, pools) =
                    self.residency_snapshot_with_layer_pools(window_id, atlas, images);
                ResidencySample::new(snap, Some(pools))
            }
        }
    }

    pub(super) fn residency_snapshot_into(
        &self,
        window_id: u64,
        atlas: Option<&dyn GlyphAtlas>,
        images: Option<&ImageAtlas>,
        pools: Option<&mut LayerSurfacePools>,
    ) -> WindowResidency {
        let mut snap = WindowResidency::new(self.device_key().as_u64(), window_id);
        self.fill_glyph_residency(&mut snap, atlas);
        self.fill_image_residency(&mut snap, images);
        self.fill_surface_and_blur_residency(&mut snap, pools);
        self.fill_io_and_buffer_residency(&mut snap);
        snap
    }

    /// Fills `LayerSurfaces` through one [`LayerTally`] and `BlurSurfaces` beside it, keeping
    /// layer and backdrop blur scratch out of `LayerSurfaces` and out of every class.
    fn fill_surface_and_blur_residency(
        &self,
        snap: &mut WindowResidency,
        pools: Option<&mut LayerSurfacePools>,
    ) {
        let (mut layers, mut blur) = (OwnerResidency::default(), OwnerResidency::default());
        let mut tally = LayerTally::new(&mut layers, pools);
        self.collect_layer_surface_residency(&mut tally, &mut blur);
        for bd in &self.backdrops {
            let alloc = texture_logical_bytes(&bd.texture);
            if self.backdrop_used && bd.retention == pass::BackdropRetention::Active {
                blur.add_pinned(alloc, alloc, 1);
            } else {
                blur.add_evictable(alloc, 0, 1);
            }
        }
        if let Some(bb) = &self.backdrop_blur {
            let (pyr_bytes, pyr_allocs, persist, persist_used, persist_allocs) =
                bb.residency_bytes();
            if pyr_bytes > 0 {
                if self.has_backdrop_blur() {
                    blur.add_pinned(pyr_bytes, pyr_bytes, pyr_allocs);
                } else {
                    blur.add_evictable(pyr_bytes, 0, pyr_allocs);
                }
            }
            if persist > 0 {
                if bb.is_idle() {
                    blur.add_evictable(persist, persist_used, persist_allocs);
                } else {
                    blur.add_pinned(persist, persist_used, persist_allocs);
                }
            }
        }
        if let Some(sp) = self.layers.scaled_pad.as_deref() {
            let (tex_bytes, uni_bytes, vb_bytes) = sp.residency_bytes();
            let total = tex_bytes.saturating_add(uni_bytes).saturating_add(vb_bytes);
            let used = if sp.is_used_since_trim() { total } else { 0 };
            blur.add_evictable(total, used, 3);
        }
        *snap.owner_mut(ResourceOwner::LayerSurfaces) = layers;
        *snap.owner_mut(ResourceOwner::BlurSurfaces) = blur;
    }
}
