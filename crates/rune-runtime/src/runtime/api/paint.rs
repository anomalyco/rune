//! Disjoint render-buffer, read-only paint, and state/text projections on [`Runtime`].
//!
//! Phase 1 of retiring the five `unsafe` `RuntimeCore` prefix casts in `runtime.rs`
//! (`boxed_from_parts`, `core`, `core_mut`, `split`, and `split_mut`):
//!
//! - **Phase 1 (additive):** expose zero-cost, safe read-only paint getters
//!   ([`Runtime::instances`], [`Runtime::marks`], and [`Runtime::surfaces`]), disjoint mutable
//!   projections ([`Runtime::paint_buffers_mut`], [`Runtime::split_state_and_paint_mut`], and
//!   [`Runtime::split_state_and_text_mut`]), and matching [`Frame`](crate::compose::Frame)
//!   preparation helpers so compositors and embedders stop splitting fields directly across
//!   `Runtime<S>`'s duplicated `#[repr(C)]` prefix (`&mut rt.text.atlas`, `&mut rt.text`,
//!   `&rt.instances`, `&mut rt.state`). Existing public fields remain unchanged.
//! - **Phase 2 (explicit API transition):** nest a single `core: RuntimeCore` field inside
//!   `Runtime<S>`, replace `core`, `core_mut`, `split`, and `split_mut` with ordinary safe field
//!   borrows, initialize `(*p).core` directly in `boxed_from_parts` (preserving large-state stack
//!   safety without a type-punned prefix cast), simplify `from_parts`, `into_parts`, and
//!   `swap_parts` to operate on `self.core`, and delete `CoreEnd`, `runtime_core_fields!`, and
//!   `assert_prefix_layout`.

use super::*;

/// Disjoint borrows of a [`Runtime`]'s render buffers and atlases for one paint pass.
///
/// Returned by [`Runtime::paint_buffers_mut`] and [`Runtime::split_state_and_paint_mut`].
/// Because every borrow is produced in a single call, callers can upload glyphs and images while
/// reading laid-out instances, marks, and native surfaces (and mutating `Runtime::state` via
/// [`Runtime::split_state_and_paint_mut`]) without splitting fields directly across `Runtime<S>`.
#[non_exhaustive]
pub struct PaintBuffers<'a> {
    /// Laid-out primitive instances for the current frame (`Runtime::instances`).
    pub instances: &'a [Instance],
    /// Per-instance `El::mark` values aligned with `instances` when `Runtime::track_marks` is set.
    pub marks: &'a [u32],
    /// Native surface placements emitted for the current frame (`Runtime::surfaces`).
    #[cfg(feature = "media")]
    pub surfaces: &'a [crate::native_surface::SurfaceDraw],
    /// Glyph atlas for uploading newly shaped or rasterized glyphs (`Runtime::text.atlas`).
    pub atlas: &'a mut crate::text::Atlas,
    /// Image atlas for uploading `El::pixels` images (`Runtime::images`).
    pub images: &'a mut crate::pixels::ImageAtlas,
}

impl RuntimeCore {
    /// Laid-out primitive instances emitted for the current frame.
    #[inline(always)]
    #[doc(hidden)] pub fn instances(&self) -> &[Instance] {
        &self.instances
    }

    /// Flattened per-frame spatial node table (`&[]` when inactive or disabled).
    #[inline(always)]
    #[doc(hidden)] pub fn spatial_nodes(&self) -> &[crate::render::SpatialNode] {
        self.paint.spatial.nodes()
    }

    /// Enables or disables content-local [`crate::render::SpatialNode`] emission on this runtime.
    #[inline]
    #[doc(hidden)] pub fn set_spatial_nodes_enabled(&mut self, enabled: bool) {
        let disabled = !enabled;
        if self.paint.spatial.disabled != disabled {
            self.paint.spatial.disabled = disabled;
            self.paint.spatial.pure_scroll_stamp = None;
            self.paint.repaint_pending = true;
            self.commit.dirty = true;
        }
    }

    /// Returns whether content-local [`crate::render::SpatialNode`] emission is enabled on this runtime.
    #[inline]
    #[doc(hidden)] pub fn spatial_nodes_enabled(&self) -> bool {
        !self.paint.spatial.disabled && crate::runtime::paint::spatial::spatial_nodes_enabled()
    }

    /// Whether any active spatial node (`1..`) differs from [`crate::render::SpatialNode::IDENTITY`].
    #[inline(always)]
    #[doc(hidden)] pub fn has_non_identity_spatial_nodes(&self) -> bool {
        self.paint.spatial.has_non_identity_nodes()
    }

    /// Ordered contiguous content-local draw chunks (`&[]` when disabled, inactive, ineligible, or
    /// invalidated by an in-place mutation after the last full `build()`).
    #[inline]
    #[doc(hidden)] pub fn draw_chunks(&self) -> &[crate::runtime::paint::spatial::DrawChunk] {
        if !self.paint.spatial.is_chunks_valid_for(self.instances_digest_key()) {
            return &[];
        }
        self.paint.spatial.draw_chunks()
    }

    /// Whether the latest spatial frame contained `Kind::Layer`, `Kind::LayerEnd`,
    /// `Kind::BackdropBlur`, or `Kind::Effect`.
    #[inline(always)]
    #[doc(hidden)] pub fn has_layer_effects_in_chunks(&self) -> bool {
        self.paint.spatial.has_layer_effects_in_chunks
    }

    /// Single-frame spatial damage hints when active, clean, and stamped for the current instance
    /// stream, spatial table, and drawn generation (`None` fails closed to whole-frame damage).
    #[inline]
    #[doc(hidden)] pub fn damage_hints(
        &self,
    ) -> Option<&crate::runtime::paint::damage_emit::FrameDamageHints> {
        let hints = self.paint.spatial.damage_hints.as_ref()?;
        let stamp = crate::runtime::paint::damage_emit::DamageHintsStamp {
            instances: self.instances_digest_key(),
            spatial_hash: self.paint.spatial.content_hash(),
            drawn_gen: self.paint.drawn_gen(),
        };
        (self.paint.spatial.is_active()
            && !self.paint.spatial.has_layer_effects_in_chunks
            && self.surfaces.is_empty()
            && hints.stamp == stamp)
            .then_some(hints)
    }

    /// Per-instance `El::mark` values aligned with [`Self::instances`] when `track_marks` is set.
    #[inline(always)]
    #[doc(hidden)] pub fn marks(&self) -> &[u32] {
        &self.marks
    }

    /// Native surface placements emitted for the current frame.
    #[cfg(feature = "media")]
    #[inline(always)]
    #[doc(hidden)] pub fn surfaces(&self) -> &[crate::native_surface::SurfaceDraw] {
        crate::runtime::hooks::register_video();
        &self.surfaces
    }

    /// Mutable access to native surface placements for the current frame.
    #[cfg(feature = "media")]
    #[inline(always)]
    #[doc(hidden)] pub fn surfaces_mut(&mut self) -> &mut Vec<crate::native_surface::SurfaceDraw> {
        crate::runtime::hooks::register_video();
        &mut self.surfaces
    }

    /// Returns disjoint borrows of this core's render buffers and atlases in one call.
    #[inline(always)]
    #[doc(hidden)] pub fn paint_buffers_mut(&mut self) -> PaintBuffers<'_> {
        PaintBuffers {
            instances: &self.instances,
            marks: &self.marks,
            #[cfg(feature = "media")]
            surfaces: &self.surfaces,
            atlas: &mut self.text.atlas,
            images: &mut self.images,
        }
    }
}

impl<S: 'static> Runtime<S> {
    /// Laid-out primitive instances emitted for the current frame (`Runtime::instances`).
    ///
    /// Use this for read-only inspection (for example, scanning `El::effect` slots through
    /// `&Frame` or `&Runtime`) without borrowing mutable atlases or reaching into `Runtime<S>`'s
    /// fields directly. When a pass also needs `&mut Atlas` or `&mut ImageAtlas`, use
    /// [`Self::paint_buffers_mut`] or [`Self::split_state_and_paint_mut`] so every buffer is
    /// borrowed in one call.
    #[inline(always)]
    pub fn instances(&self) -> &[Instance] {
        self.core().instances()
    }

    /// Flattened per-frame [`SpatialNode`](crate::render::SpatialNode) table for the current frame
    /// (`&[]` when no spatial scopes are active or when disabled via
    /// [`Self::set_spatial_nodes_enabled`]).
    ///
    /// Embedders forwarding [`Self::instances`] to a separate `Renderer` should pass this slice to
    /// `Renderer::set_spatial_nodes` before `prepare_lists` so tagged scroll, sticky, and
    /// translated subtrees keep their offsets, clips, and opacities.
    #[inline(always)]
    pub fn spatial_nodes(&self) -> &[crate::render::SpatialNode] {
        self.core().spatial_nodes()
    }

    /// Enables (`true`, the default) or disables (`false`) content-local
    /// [`SpatialNode`](crate::render::SpatialNode) emission for this runtime.
    ///
    /// Disabling spatial nodes causes subsequent paints to emit self-contained, pre-flattened
    /// window-space [`Instance`] records without spatial-node tags, which is useful for
    /// out-of-process or headless consumers that do not forward [`Self::spatial_nodes`].
    #[inline]
    pub fn set_spatial_nodes_enabled(&mut self, enabled: bool) {
        self.core_mut().set_spatial_nodes_enabled(enabled);
    }

    /// Returns whether content-local [`SpatialNode`](crate::render::SpatialNode) emission is
    /// currently enabled for this runtime.
    #[inline]
    #[must_use]
    pub fn spatial_nodes_enabled(&self) -> bool {
        self.core().spatial_nodes_enabled()
    }

    /// Whether any active spatial node (`1..`) differs from [`crate::render::SpatialNode::IDENTITY`].
    #[inline(always)]
    #[doc(hidden)] pub fn has_non_identity_spatial_nodes(&self) -> bool {
        self.core().has_non_identity_spatial_nodes()
    }

    /// Ordered contiguous content-local draw chunks (`&[]` when disabled, inactive, ineligible, or
    /// invalidated by an in-place mutation after the last full `build()`).
    #[inline]
    #[doc(hidden)] pub fn draw_chunks(&self) -> &[crate::runtime::paint::spatial::DrawChunk] {
        self.core().draw_chunks()
    }

    /// Whether the latest spatial frame contained `Kind::Layer`, `Kind::LayerEnd`,
    /// `Kind::BackdropBlur`, or `Kind::Effect`.
    #[inline(always)]
    #[doc(hidden)] pub fn has_layer_effects_in_chunks(&self) -> bool {
        self.core().has_layer_effects_in_chunks()
    }

    /// Single-frame spatial damage hints when active and stamped for the current frame (`None`
    /// fails closed to whole-frame damage).
    #[inline]
    #[doc(hidden)] pub fn damage_hints(
        &self,
    ) -> Option<&crate::runtime::paint::damage_emit::FrameDamageHints> {
        self.core().damage_hints()
    }

    /// Per-instance `El::mark` values aligned with [`Self::instances`] (`Runtime::marks`).
    ///
    /// Populated only while `Runtime::track_marks` is set (empty when untracked).
    #[inline(always)]
    pub fn marks(&self) -> &[u32] {
        self.core().marks()
    }

    /// Native surface placements emitted for the current frame (`Runtime::surfaces`).
    #[cfg(feature = "media")]
    #[inline(always)]
    pub fn surfaces(&self) -> &[crate::native_surface::SurfaceDraw] {
        self.core().surfaces()
    }

    /// Mutable access to native surface placements for the current frame, registering the video
    /// dispatch hook so directly inserted [`SurfaceDraw`](crate::native_surface::SurfaceDraw)
    /// entries prepare and render identically to `El::native_surface` / `El::video`.
    #[cfg(feature = "media")]
    #[inline(always)]
    pub fn surfaces_mut(&mut self) -> &mut Vec<crate::native_surface::SurfaceDraw> {
        self.core_mut().surfaces_mut()
    }

    /// Certified same-offset unchanged instance-prefix proof for the latest completed paint pass.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn upload_prefix_proof(&self) -> Option<crate::render::UploadPrefixProof> {
        hooks::paint::upload_prefix_proof(self.core(), false)
    }

    /// Returns disjoint borrows of the runtime's render buffers and atlases (`instances`, `marks`,
    /// `surfaces`, `text.atlas`, and `images`) in one call.
    ///
    /// Use this when calling [`Renderer::prepare`](crate::render::Renderer::prepare),
    /// [`Renderer::prepare_lists`](crate::render::Renderer::prepare_lists),
    /// [`Renderer::upload_images`](crate::render::Renderer::upload_images), or
    /// [`Renderer::prepare_surfaces`](crate::render::Renderer::prepare_surfaces) so uploads and
    /// reads stay compatible with nested core composition.
    ///
    /// Inside [`Compositor::render`](crate::Compositor::render), calling
    /// `f.rt.paint_buffers_mut()` borrows only `f.rt`, leaving `f.ui`, `f.device`, `f.queue`,
    /// `f.encoder`, and `f.target` available at the same time. For the common default UI upload
    /// before `Renderer::draw_with`, see [`Frame::prepare_ui`](crate::compose::Frame::prepare_ui).
    #[inline(always)]
    pub fn paint_buffers_mut(&mut self) -> PaintBuffers<'_> {
        self.core_mut().paint_buffers_mut()
    }

    /// Returns a mutable borrow of `self.state` simultaneously with disjoint borrows of the
    /// runtime's render buffers and atlases ([`PaintBuffers`]).
    ///
    /// Stateful compositors and embedders can update app state while reading `instances`, `marks`,
    /// and `surfaces` and uploading `atlas` and `images` in one borrow, without splitting fields
    /// directly across `Runtime<S>`.
    #[inline(always)]
    pub fn split_state_and_paint_mut(&mut self) -> (&mut S, PaintBuffers<'_>) {
        let (core, app) = self.split_mut();
        (app.state, core.paint_buffers_mut())
    }

    /// Returns a mutable borrow of `self.state` simultaneously with a mutable borrow of the
    /// runtime's [`TextSystem`] (`Runtime::text`).
    ///
    /// Embedders running setup hooks that lend `TextSystem` (for example with `rune::text::lend`)
    /// while mutating `S` can borrow both in one call without splitting fields directly across
    /// `Runtime<S>`.
    #[inline(always)]
    pub fn split_state_and_text_mut(&mut self) -> (&mut S, &mut TextSystem) {
        let (core, app) = self.split_mut();
        (app.state, &mut core.text)
    }
}
