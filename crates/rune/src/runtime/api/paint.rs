//! Disjoint render-buffer and state/paint projections on [`Runtime`].
//!
//! Phase 1 of retiring the five `unsafe` `RuntimeCore` prefix casts in `runtime.rs`
//! (`boxed_from_parts`, `core`, `core_mut`, `split`, and `split_mut`):
//!
//! - **Phase 1 (additive):** expose zero-cost, safe disjoint projections
//!   ([`Runtime::paint_buffers_mut`] and [`Runtime::split_state_and_paint_mut`]) plus matching
//!   [`Frame`](crate::compose::Frame) preparation helpers so compositors and embedders stop
//!   splitting fields directly across `Runtime<S>`'s duplicated `#[repr(C)]` prefix
//!   (`&mut rt.text.atlas`, `&rt.instances`, `&mut rt.state`). Existing public fields remain
//!   unchanged.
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
    pub surfaces: &'a [crate::native_surface::SurfaceDraw],
    /// Glyph atlas for uploading newly shaped or rasterized glyphs (`Runtime::text.atlas`).
    pub atlas: &'a mut crate::text::Atlas,
    /// Image atlas for uploading `El::pixels` images (`Runtime::images`).
    pub images: &'a mut crate::pixels::ImageAtlas,
}

impl RuntimeCore {
    /// Returns disjoint borrows of this core's render buffers and atlases in one call.
    #[inline(always)]
    pub(crate) fn paint_buffers_mut(&mut self) -> PaintBuffers<'_> {
        PaintBuffers {
            instances: &self.instances,
            marks: &self.marks,
            surfaces: &self.surfaces,
            atlas: &mut self.text.atlas,
            images: &mut self.images,
        }
    }
}

impl<S: 'static> Runtime<S> {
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
        PaintBuffers {
            instances: &self.instances,
            marks: &self.marks,
            surfaces: &self.surfaces,
            atlas: &mut self.text.atlas,
            images: &mut self.images,
        }
    }

    /// Returns a mutable borrow of `self.state` simultaneously with disjoint borrows of the
    /// runtime's render buffers and atlases ([`PaintBuffers`]).
    ///
    /// Stateful compositors and embedders can update app state while reading `instances`, `marks`,
    /// and `surfaces` and uploading `atlas` and `images` in one borrow, without splitting fields
    /// directly across `Runtime<S>`.
    #[inline(always)]
    pub fn split_state_and_paint_mut(&mut self) -> (&mut S, PaintBuffers<'_>) {
        (
            &mut self.state,
            PaintBuffers {
                instances: &self.instances,
                marks: &self.marks,
                surfaces: &self.surfaces,
                atlas: &mut self.text.atlas,
                images: &mut self.images,
            },
        )
    }
}

#[cfg(test)]
#[path = "paint_tests.rs"]
mod tests;
