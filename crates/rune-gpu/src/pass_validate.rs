//! Pure-Rust validation for Metal render-pass scissor rects and viewports.
//!
//! Kept free of `rune-objc` types so attachment-extent tracking, scissor bounds, and viewport
//! finiteness/range checks compile and unit-test on every host target.

#![forbid(unsafe_code)]

/// Formats a rejected render-pass call out of line so valid calls never allocate.
#[cold]
#[inline(never)]
fn pass_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Records an attachment's 2D mip extent `(width, height)` into the render pass's effective
/// render-target extent, taking the componentwise minimum when multiple attachments are present.
#[inline]
pub(crate) fn merge_attachment_extent(current: &mut Option<(u32, u32)>, next: (u32, u32)) {
    *current = Some(match *current {
        Some((w, h)) => (w.min(next.0), h.min(next.1)),
        None => next,
    });
}

/// Validates a render-pass scissor rectangle against the active render-pass attachment extent
/// `(rt_width, rt_height)`, guarding against `u32` addition overflow and out-of-bounds rectangles
/// that would trigger Metal API Validation (`SIGABRT`) or invalid hardware scissor state.
pub(crate) fn validate_scissor_rect(
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    rt_extent: (u32, u32),
) -> Result<(), String> {
    let (rt_width, rt_height) = rt_extent;
    let right_ok = x.checked_add(width).is_some_and(|r| r <= rt_width);
    let bottom_ok = y.checked_add(height).is_some_and(|b| b <= rt_height);
    if !right_ok || !bottom_ok {
        return Err(pass_err(format_args!(
            "RenderPass::set_scissor_rect: rect ({x}, {y}, {width}, {height}) exceeds render pass extent ({rt_width}x{rt_height})"
        )));
    }
    Ok(())
}

/// Validates render-pass viewport parameters before forwarding to `MTLRenderCommandEncoder`.
///
/// Preserves finite negative `x`/`y` origins and viewports extending past the attachment bounds
/// (used by offscreen effect/damage sub-passes and allowed by Metal), while rejecting non-finite
/// values, negative `width`/`height`, and depth bounds outside `0.0 <= min_depth <= max_depth <= 1.0`.
pub(crate) fn validate_viewport(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    min_depth: f32,
    max_depth: f32,
) -> Result<(), String> {
    if !(x.is_finite()
        && y.is_finite()
        && width.is_finite()
        && height.is_finite()
        && min_depth.is_finite()
        && max_depth.is_finite())
    {
        return Err(pass_err(format_args!(
            "RenderPass::set_viewport: viewport parameters ({x}, {y}, {width}, {height}, {min_depth}, {max_depth}) must be finite"
        )));
    }
    if width < 0.0 || height < 0.0 {
        return Err(pass_err(format_args!(
            "RenderPass::set_viewport: viewport dimensions ({width}x{height}) must be non-negative"
        )));
    }
    if !(0.0..=1.0).contains(&min_depth)
        || !(0.0..=1.0).contains(&max_depth)
        || min_depth > max_depth
    {
        return Err(pass_err(format_args!(
            "RenderPass::set_viewport: depth bounds ({min_depth}..={max_depth}) must satisfy 0.0 <= min_depth <= max_depth <= 1.0"
        )));
    }
    Ok(())
}

#[cfg(test)]
#[path = "pass_validate_tests.rs"]
mod tests;
