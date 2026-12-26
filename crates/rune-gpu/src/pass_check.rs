//! Pure, cross-platform validation for Metal render-pass dynamic state (`set_scissor_rect`,
//! `set_viewport`) before encoding `unsafe` Metal commands.

#![forbid(unsafe_code)]

#[cold]
#[inline(never)]
fn pass_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Validates a render-pass scissor rectangle against `u32` overflow and the active render pass
/// target `extent` (`(width, height)`), matching WebGPU and Metal's `setScissorRect:` contract.
pub(crate) fn validate_scissor_rect(
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    extent: (u32, u32),
) -> Result<(), String> {
    let right = x.checked_add(width).ok_or_else(|| {
        pass_err(format_args!(
            "RenderPass::set_scissor_rect: x ({x}) + width ({width}) overflows u32"
        ))
    })?;
    let bottom = y.checked_add(height).ok_or_else(|| {
        pass_err(format_args!(
            "RenderPass::set_scissor_rect: y ({y}) + height ({height}) overflows u32"
        ))
    })?;
    if right > extent.0 || bottom > extent.1 {
        return Err(pass_err(format_args!(
            "RenderPass::set_scissor_rect: rect ({x}, {y}, {width}, {height}) exceeds render pass extent {}x{}",
            extent.0, extent.1,
        )));
    }
    Ok(())
}

/// Validates a render-pass viewport's finiteness, positive dimensions, and depth bounds
/// (`0.0 <= min_depth <= max_depth <= 1.0`), matching WebGPU and Metal's `setViewport:` contract.
///
/// Negative `x`/`y` origins are preserved for offscreen effect and damage sub-passes.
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
            "RenderPass::set_viewport: viewport parameters must be finite"
        )));
    }
    if width <= 0.0 || height <= 0.0 {
        return Err(pass_err(format_args!(
            "RenderPass::set_viewport: width ({width}) and height ({height}) must be positive"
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
#[path = "pass_check_tests.rs"]
mod tests;
