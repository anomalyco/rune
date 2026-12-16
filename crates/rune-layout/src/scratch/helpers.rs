//! Shared CSS Flexbox and Grid axis, alignment, and scrollable overflow helpers.

use core::ops::Add;

#[cfg(any(feature = "css-grid", test))]
use crate::geom::AbstractAxis;
use crate::geom::{AbsoluteAxis, AvailableSpace, Point, Rect, Size};
use crate::length::{CompactLength, Dimension};
use crate::types::{
    AlignContent, AlignContentKeyword, AlignItems, AlignItemsKeyword, AlignmentSafety, Contain,
    FlexDirection, FlexWrap, Overflow,
};

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(crate) const fn dir_main_axis(dir: FlexDirection) -> AbsoluteAxis {
    if dir.is_row() { AbsoluteAxis::Horizontal } else { AbsoluteAxis::Vertical }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(crate) const fn dir_cross_axis(dir: FlexDirection) -> AbsoluteAxis {
    if dir.is_row() { AbsoluteAxis::Vertical } else { AbsoluteAxis::Horizontal }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(crate) const fn wrap_is_multi_line(wrap: FlexWrap) -> bool {
    !matches!(wrap, FlexWrap::NoWrap)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(crate) const fn wrap_is_reverse(wrap: FlexWrap) -> bool {
    matches!(wrap, FlexWrap::WrapReverse)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(crate) const fn overflow_auto_min(overflow: Overflow) -> Option<f32> {
    if overflow.is_scroll_container() { Some(0.0) } else { None }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(crate) fn sum_axis_gaps(gap: f32, num_items: usize) -> f32 {
    if num_items <= 1 { 0.0 } else { gap * (num_items - 1) as f32 }
}

pub(crate) trait SizeAxisExt<T> {
    fn main_axis(self, dir: FlexDirection) -> T;
    fn cross_axis(self, dir: FlexDirection) -> T;
    fn set_main_axis(&mut self, dir: FlexDirection, value: T);
    fn set_cross_axis(&mut self, dir: FlexDirection, value: T);
    fn with_main_axis(self, dir: FlexDirection, value: T) -> Self;
    fn with_cross_axis(self, dir: FlexDirection, value: T) -> Self;
    #[cfg(any(feature = "css-grid", test))]
    fn with_abstract(self, axis: AbstractAxis, value: T) -> Self;
}

impl<T> SizeAxisExt<T> for Size<T> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn main_axis(self, dir: FlexDirection) -> T {
        if dir.is_row() { self.width } else { self.height }
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn cross_axis(self, dir: FlexDirection) -> T {
        if dir.is_row() { self.height } else { self.width }
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn set_main_axis(&mut self, dir: FlexDirection, value: T) {
        if dir.is_row() { self.width = value; } else { self.height = value; }
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn set_cross_axis(&mut self, dir: FlexDirection, value: T) {
        if dir.is_row() { self.height = value; } else { self.width = value; }
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn with_main_axis(mut self, dir: FlexDirection, value: T) -> Self {
        self.set_main_axis(dir, value);
        self
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn with_cross_axis(mut self, dir: FlexDirection, value: T) -> Self {
        self.set_cross_axis(dir, value);
        self
    }
    #[cfg(any(feature = "css-grid", test))]
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn with_abstract(mut self, axis: AbstractAxis, value: T) -> Self {
        self.set(axis, value);
        self
    }
}

pub(crate) trait RectAxisExt<T> {
    fn main_start(&self, dir: FlexDirection) -> T;
    fn main_end(&self, dir: FlexDirection) -> T;
    fn cross_start(&self, dir: FlexDirection) -> T;
    fn cross_end(&self, dir: FlexDirection) -> T;
    fn zip_with_size<R, U: Copy>(self, size: Size<U>, f: impl Fn(T, U) -> R) -> Rect<R>;
}

impl<T: Copy> RectAxisExt<T> for Rect<T> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn main_start(&self, dir: FlexDirection) -> T { if dir.is_row() { self.left } else { self.top } }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn main_end(&self, dir: FlexDirection) -> T { if dir.is_row() { self.right } else { self.bottom } }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn cross_start(&self, dir: FlexDirection) -> T { if dir.is_row() { self.top } else { self.left } }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn cross_end(&self, dir: FlexDirection) -> T { if dir.is_row() { self.bottom } else { self.right } }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn zip_with_size<R, U: Copy>(self, size: Size<U>, f: impl Fn(T, U) -> R) -> Rect<R> {
        Rect {
            left: f(self.left, size.width),
            right: f(self.right, size.width),
            top: f(self.top, size.height),
            bottom: f(self.bottom, size.height),
        }
    }
}

pub(crate) trait RectAxisSumExt<U> {
    fn main_axis_sum(&self, dir: FlexDirection) -> U;
    fn cross_axis_sum(&self, dir: FlexDirection) -> U;
}

impl<T: Copy + Add<Output = U>, U> RectAxisSumExt<U> for Rect<T> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn main_axis_sum(&self, dir: FlexDirection) -> U {
        if dir.is_row() { self.left + self.right } else { self.top + self.bottom }
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn cross_axis_sum(&self, dir: FlexDirection) -> U {
        if dir.is_row() { self.top + self.bottom } else { self.left + self.right }
    }
}

pub(crate) trait PointAxisExt<T> {
    fn main_axis(self, dir: FlexDirection) -> T;
    fn cross_axis(self, dir: FlexDirection) -> T;
}

impl<T> PointAxisExt<T> for Point<T> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn main_axis(self, dir: FlexDirection) -> T { if dir.is_row() { self.x } else { self.y } }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn cross_axis(self, dir: FlexDirection) -> T { if dir.is_row() { self.y } else { self.x } }
}

pub(crate) enum SizingKeywordResolution {
    Measure(AvailableSpace),
    Exact(f32),
}

#[inline]
pub(crate) fn resolve_sizing_keyword(
    style: Dimension,
    stretch_size: Option<f32>,
    percent_resolution_basis: Option<f32>,
) -> Option<SizingKeywordResolution> {
    match style.tag() {
        CompactLength::MIN_CONTENT_TAG => {
            Some(SizingKeywordResolution::Measure(AvailableSpace::MinContent))
        }
        CompactLength::MAX_CONTENT_TAG => {
            Some(SizingKeywordResolution::Measure(AvailableSpace::MaxContent))
        }
        CompactLength::FIT_CONTENT_PX_TAG => {
            Some(SizingKeywordResolution::Measure(AvailableSpace::Definite(style.value())))
        }
        CompactLength::FIT_CONTENT_PERCENT_TAG => percent_resolution_basis
            .map(|basis| SizingKeywordResolution::Measure(AvailableSpace::Definite(basis * style.value()))),
        CompactLength::FIT_CONTENT_KEYWORD_TAG => {
            stretch_size.map(|size| SizingKeywordResolution::Measure(AvailableSpace::Definite(size)))
        }
        CompactLength::STRETCH_TAG => stretch_size.map(SizingKeywordResolution::Exact),
        _ => None,
    }
}

#[inline]
pub(crate) const fn resolve_self_alignment_safety(
    alignment: AlignItems,
    overflows: bool,
) -> AlignItemsKeyword {
    if matches!(alignment.safety, AlignmentSafety::Safe) && overflows {
        AlignItemsKeyword::Start
    } else {
        alignment.keyword
    }
}

#[inline]
pub(crate) const fn apply_alignment_fallback(
    free_space: f32,
    num_items: usize,
    alignment_mode: AlignContent,
) -> AlignContentKeyword {
    let mut keyword = match alignment_mode.keyword {
        AlignContentKeyword::Normal => AlignContentKeyword::Stretch,
        keyword => keyword,
    };
    let mut is_safe = matches!(alignment_mode.safety, AlignmentSafety::Safe);
    if num_items <= 1 || free_space <= 0.0 {
        match keyword {
            AlignContentKeyword::Stretch | AlignContentKeyword::SpaceBetween => {
                keyword = AlignContentKeyword::FlexStart;
                is_safe = true;
            }
            AlignContentKeyword::SpaceAround | AlignContentKeyword::SpaceEvenly => {
                keyword = AlignContentKeyword::Center;
                is_safe = true;
            }
            _ => {}
        }
    }
    if free_space <= 0.0 && is_safe {
        AlignContentKeyword::Start
    } else {
        keyword
    }
}

#[inline]
pub(crate) fn compute_alignment_offset(
    free_space: f32,
    num_items: usize,
    gap: f32,
    alignment_mode: AlignContentKeyword,
    layout_is_flex_reversed: bool,
    is_first: bool,
) -> f32 {
    if is_first {
        match alignment_mode {
            AlignContentKeyword::Start
            | AlignContentKeyword::Normal
            | AlignContentKeyword::Stretch
            | AlignContentKeyword::SpaceBetween => 0.0,
            AlignContentKeyword::FlexStart => {
                if layout_is_flex_reversed { free_space } else { 0.0 }
            }
            AlignContentKeyword::End => free_space,
            AlignContentKeyword::FlexEnd => {
                if layout_is_flex_reversed { 0.0 } else { free_space }
            }
            AlignContentKeyword::Center => free_space / 2.0,
            AlignContentKeyword::SpaceAround => {
                if free_space >= 0.0 && num_items > 0 {
                    (free_space / num_items as f32) / 2.0
                } else {
                    free_space / 2.0
                }
            }
            AlignContentKeyword::SpaceEvenly => {
                if free_space >= 0.0 {
                    free_space / (num_items + 1) as f32
                } else {
                    free_space / 2.0
                }
            }
        }
    } else {
        let free = free_space.max(0.0);
        gap + match alignment_mode {
            AlignContentKeyword::SpaceBetween if num_items > 1 => free / (num_items - 1) as f32,
            AlignContentKeyword::SpaceAround if num_items > 0 => free / num_items as f32,
            AlignContentKeyword::SpaceEvenly => free / (num_items + 1) as f32,
            _ => 0.0,
        }
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(crate) fn compute_scrollable_overflow_contribution(
    location: Point<f32>,
    size: Size<f32>,
    scrollable_overflow_rect: Rect<f32>,
    overflow: Point<Overflow>,
    contain: Contain,
    parent_is_scroll_container: bool,
) -> Rect<f32> {
    let is_scroll = overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
    let contained = contain.contains_scrollable_overflow();
    let prop_x = !is_scroll && !contained && overflow.x == Overflow::Visible;
    let prop_y = !is_scroll && !contained && overflow.y == Overflow::Visible;
    let end_w = if prop_x { size.width.max(scrollable_overflow_rect.right) } else { size.width };
    let end_h = if prop_y { size.height.max(scrollable_overflow_rect.bottom) } else { size.height };
    if end_w <= 0.0 || end_h <= 0.0 {
        return Rect::ZERO;
    }
    let start_x = if prop_x { 0.0_f32.min(scrollable_overflow_rect.left) } else { 0.0 };
    let start_y = if prop_y { 0.0_f32.min(scrollable_overflow_rect.top) } else { 0.0 };
    let contribution = Rect {
        left: location.x + start_x,
        right: location.x + end_w,
        top: location.y + start_y,
        bottom: location.y + end_h,
    };
    if parent_is_scroll_container && (contribution.right <= 0.0 || contribution.bottom <= 0.0) {
        Rect::ZERO
    } else {
        contribution
    }
}
