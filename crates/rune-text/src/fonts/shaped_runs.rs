//! Read-only run-iteration trait decoupling `fonts/` passes from concrete shaped paragraph types.

#![forbid(unsafe_code)]

use std::ops::{ControlFlow, Range};
use std::rc::Rc;
use std::sync::Arc;

use super::blob::FontBlob;

/// Read-only view of a shaped paragraph's visible, non-empty, and uncovered runs.
///
/// Decouples font demand, optical-scale, and DirectWrite weight-matching passes in `fonts/`
/// from the concrete `BrokenParagraph` layout type.
#[doc(hidden)]
pub trait ShapedLayoutRuns {
    /// Visits each visible (non-hidden-size) deduplicated line-local run in visual line order as
    /// `(byte_range, font_size_px, blob, face_index)`, stopping early on [`ControlFlow::Break`].
    fn for_each_visible_run(
        &self,
        f: impl FnMut(Range<usize>, f32, &FontBlob, u32) -> ControlFlow<()>,
    );

    /// Visits each deduplicated line-local run with a non-empty byte range in visual line order as
    /// `(byte_range, blob, face_index)`, stopping early on [`ControlFlow::Break`].
    fn for_each_nonempty_run(&self, f: impl FnMut(Range<usize>, &FontBlob, u32) -> ControlFlow<()>);

    /// Visits byte ranges in visible glyph runs that resolved to a platform fallback blob
    /// (`is_platform_blob(blob_id)`) or contain at least one `.notdef` glyph (`id == 0`),
    /// stopping early on [`ControlFlow::Break`].
    fn for_each_uncovered_range(
        &self,
        is_platform_blob: fn(u64) -> bool,
        f: impl FnMut(Range<usize>) -> ControlFlow<()>,
    );
}

macro_rules! impl_shaped_layout_runs_deref {
    ($($ty:ty),* $(,)?) => {
        $(
            impl<T: ShapedLayoutRuns + ?Sized> ShapedLayoutRuns for $ty {
                #[inline]
                fn for_each_visible_run(
                    &self,
                    f: impl FnMut(Range<usize>, f32, &FontBlob, u32) -> ControlFlow<()>,
                ) {
                    (**self).for_each_visible_run(f);
                }

                #[inline]
                fn for_each_nonempty_run(
                    &self,
                    f: impl FnMut(Range<usize>, &FontBlob, u32) -> ControlFlow<()>,
                ) {
                    (**self).for_each_nonempty_run(f);
                }

                #[inline]
                fn for_each_uncovered_range(
                    &self,
                    is_platform_blob: fn(u64) -> bool,
                    f: impl FnMut(Range<usize>) -> ControlFlow<()>,
                ) {
                    (**self).for_each_uncovered_range(is_platform_blob, f);
                }
            }
        )*
    };
}

impl_shaped_layout_runs_deref!(&T, &mut T, Box<T>, Rc<T>, Arc<T>);
