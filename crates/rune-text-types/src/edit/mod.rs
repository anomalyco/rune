//! Object-safe read-only layout query traits for decoupled editors and element trees,
//! plus thread-local incremental edit hints.

use std::rc::Rc;
use std::sync::Arc;

use rune_core::Affinity;

use crate::direction::Flow;
use crate::engine_types::BoundingBox;

#[doc(hidden)]
pub mod hints;

/// Byte length of U+2068 FIRST STRONG ISOLATE and U+2069 POP DIRECTIONAL ISOLATE.
#[doc(hidden)]
pub const ISOLATE: usize = 3;

/// Its shaped text's byte at byte `local` of a paragraph with these isolated pills.
#[doc(hidden)]
pub fn shaped_offset(isolates: &[(u32, u32)], local: usize) -> usize {
    local
        + isolates
            .iter()
            .map(|&(a, b)| {
                ISOLATE * (usize::from((a as usize) < local) + usize::from(b as usize <= local))
            })
            .sum::<usize>()
}

/// The paragraph byte at its shaped text's byte `at`: inside an FSI it's the pill's start, inside
/// a PDI its end.
#[doc(hidden)]
pub fn content_offset(isolates: &[(u32, u32)], at: usize) -> usize {
    let mut shift = 0;
    for &(a, b) in isolates {
        let (a, b) = (a as usize, b as usize);
        let fsi = a + shift;
        if at <= fsi {
            return at - shift;
        }
        if at <= fsi + ISOLATE {
            return a;
        }
        let pdi = b + shift + ISOLATE;
        if at < pdi {
            return at - shift - ISOLATE;
        }
        if at <= pdi + ISOLATE {
            return b;
        }
        shift += 2 * ISOLATE;
    }
    at - shift
}

/// Object-safe read-only paragraph query interface for caret motion and [`Flow::of_layout`].
#[doc(hidden)]
pub trait EditParagraph {
    fn is_rtl(&self) -> bool;
    fn has_rtl_runs(&self) -> bool;
    fn caret(&self, at: usize, side: Affinity, size: f32) -> BoundingBox;
    fn move_line(&self, byte: usize, down: bool, goal: Option<f32>) -> Option<(usize, f32)>;
    fn line_edge_with_affinity(&self, byte: usize, side: Affinity, end: bool) -> (usize, Affinity);
    fn visual_step(
        &self,
        at: usize,
        side: Affinity,
        right: bool,
        word: bool,
    ) -> Option<(usize, Affinity)>;
    fn space_ahead(&self, at: usize, side: Affinity, right: bool) -> bool;
}

macro_rules! impl_edit_paragraph_deref {
    ($($ty:ty),* $(,)?) => {
        $(
            impl<T: EditParagraph + ?Sized> EditParagraph for $ty {
                #[inline]
                fn is_rtl(&self) -> bool {
                    (**self).is_rtl()
                }
                #[inline]
                fn has_rtl_runs(&self) -> bool {
                    (**self).has_rtl_runs()
                }
                #[inline]
                fn caret(&self, at: usize, side: Affinity, size: f32) -> BoundingBox {
                    (**self).caret(at, side, size)
                }
                #[inline]
                fn move_line(&self, byte: usize, down: bool, goal: Option<f32>) -> Option<(usize, f32)> {
                    (**self).move_line(byte, down, goal)
                }
                #[inline]
                fn line_edge_with_affinity(&self, byte: usize, side: Affinity, end: bool) -> (usize, Affinity) {
                    (**self).line_edge_with_affinity(byte, side, end)
                }
                #[inline]
                fn visual_step(&self, at: usize, side: Affinity, right: bool, word: bool) -> Option<(usize, Affinity)> {
                    (**self).visual_step(at, side, right, word)
                }
                #[inline]
                fn space_ahead(&self, at: usize, side: Affinity, right: bool) -> bool {
                    (**self).space_ahead(at, side, right)
                }
            }
        )*
    };
}

impl_edit_paragraph_deref!(&T, Box<T>, Rc<T>, Arc<T>);

/// Borrowed paragraph slice returned by [`EditFlow::piece_at`].
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct EditPiece<'a> {
    pub layout: &'a dyn EditParagraph,
    pub start: usize,
    pub end: usize,
    pub flow: Flow,
    isolates: &'a [(u32, u32)],
    whole: bool,
}

impl<'a> EditPiece<'a> {
    #[inline]
    pub const fn new(
        layout: &'a dyn EditParagraph,
        start: usize,
        end: usize,
        flow: Flow,
        isolates: &'a [(u32, u32)],
        whole: bool,
    ) -> Self {
        Self {
            layout,
            start,
            end,
            flow,
            isolates,
            whole,
        }
    }

    #[inline]
    pub const fn whole(layout: &'a dyn EditParagraph, flow: Flow) -> Self {
        Self {
            layout,
            start: 0,
            end: usize::MAX,
            flow,
            isolates: &[],
            whole: true,
        }
    }

    #[inline]
    pub fn shaped(&self, at: usize) -> usize {
        if self.whole {
            return at;
        }
        shaped_offset(self.isolates, at.clamp(self.start, self.end) - self.start)
    }

    #[inline]
    pub fn content(&self, at: usize) -> usize {
        if self.whole {
            return at;
        }
        self.start + content_offset(self.isolates, at)
    }
}

/// Object-safe read-only text-flow interface for caret motion across single, multi-column,
/// paragraph-stacked, and custom layouts.
#[doc(hidden)]
pub trait EditFlow {
    fn is_custom(&self) -> bool;
    fn piece_at(&self, at: usize) -> Option<EditPiece<'_>>;
    fn caret(&self, at: usize, side: Affinity, size: f32) -> BoundingBox;
    fn line_edge(&self, at: usize, end: bool) -> usize;
    fn line_edge_with_affinity(&self, at: usize, side: Affinity, end: bool) -> (usize, Affinity);
    fn move_line(&self, at: usize, down: bool, goal: Option<f32>) -> Option<(usize, f32)>;
}

/// Copyable borrowed handle around `&dyn EditFlow`.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct EditFlowRef<'a>(pub &'a dyn EditFlow);

impl<'a> EditFlowRef<'a> {
    #[inline]
    pub fn is_custom(self) -> bool {
        self.0.is_custom()
    }
    #[inline]
    pub fn piece_at(self, at: usize) -> Option<EditPiece<'a>> {
        self.0.piece_at(at)
    }
    #[inline]
    pub fn caret(self, at: usize, side: Affinity, size: f32) -> BoundingBox {
        self.0.caret(at, side, size)
    }
    #[inline]
    pub fn line_edge(self, at: usize, end: bool) -> usize {
        self.0.line_edge(at, end)
    }
    #[inline]
    pub fn line_edge_with_affinity(
        self,
        at: usize,
        side: Affinity,
        end: bool,
    ) -> (usize, Affinity) {
        self.0.line_edge_with_affinity(at, side, end)
    }
    #[inline]
    pub fn move_line(self, at: usize, down: bool, goal: Option<f32>) -> Option<(usize, f32)> {
        self.0.move_line(at, down, goal)
    }
}

/// Object-safe visual-line boundary query interface for editable input key routing.
#[doc(hidden)]
pub trait VisualLineLayout {
    fn visual_line(&self, caret: usize, affinity: Affinity) -> (usize, usize);
    fn at_visual_edge(&self, caret: usize, affinity: Affinity, top: bool) -> bool;
}
