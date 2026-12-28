//! Windows DX12 partial-damage planning and `Present1` dirty-rectangle helpers for transparent
//! DirectComposition overlays.
//!
//! Full-screen premultiplied overlays are always alpha-blended by DWM (never promoted to
//! independent flip). Keeping their swapchain on `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL` and routing
//! small updates through the existing retained-damage `CopyRing` plus `Present1` dirty rectangles
//! avoids both a full-viewport `ClearRenderTargetView` and a full-viewport DWM recomposite when
//! only a small region changes.

use rune_render_core::damaged::RetainedDamagePolicy;

use crate::window::damage;

/// Selects the retained-damage policy for a Windows overlay's renderer.
///
/// Discrete GPUs default to [`RetainedDamagePolicy::Disabled`] so opaque windows skip retained
/// damage and use `FLIP_DISCARD`. On a premultiplied DX12 overlay (where whole frames are not
/// forced), promotes `Disabled` to [`RetainedDamagePolicy::Standard`] so small updates can redraw
/// and copy only dirty sub-rectangles and submit `Present1` dirty rectangles.
#[inline]
#[doc(hidden)]
pub const fn windows_overlay_retained_damage_policy(
    base: RetainedDamagePolicy,
    backend: rune_gpu::Backend,
    alpha_mode: rune_gpu::CompositeAlphaMode,
    forces_whole_frames: bool,
) -> RetainedDamagePolicy {
    if matches!(base, RetainedDamagePolicy::Disabled)
        && matches!(backend, rune_gpu::Backend::Dx12)
        && matches!(alpha_mode, rune_gpu::CompositeAlphaMode::PreMultiplied)
        && !forces_whole_frames
    {
        RetainedDamagePolicy::Standard
    } else {
        base
    }
}

/// Fail-closed conditions required before a Windows overlay frame may request a preserving
/// `CopyRing` target and arm partial-damage redraws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct WindowsOverlayPartialGate {
    pub whole: bool,
    pub prewarm: bool,
    pub backend: rune_gpu::Backend,
    pub alpha_mode: rune_gpu::CompositeAlphaMode,
    pub policy_disabled: bool,
    pub env_whole_frames: bool,
    pub has_native_surfaces: bool,
    pub surface_damage_changed: bool,
    pub exceeds_size_cap: bool,
    pub copy_dst: bool,
}

impl WindowsOverlayPartialGate {
    /// Returns `true` only when every prerequisite for preserving DX12 overlay partial damage holds.
    #[inline]
    #[doc(hidden)]
    pub const fn eligible(self) -> bool {
        !self.whole
            && !self.prewarm
            && matches!(self.backend, rune_gpu::Backend::Dx12)
            && matches!(self.alpha_mode, rune_gpu::CompositeAlphaMode::PreMultiplied)
            && !self.policy_disabled
            && !self.env_whole_frames
            && !self.has_native_surfaces
            && !self.surface_damage_changed
            && !self.exceeds_size_cap
            && self.copy_dst
    }
}

/// Resolves the `Present1` dirty rectangles for a Windows overlay after `Renderer::damage_drawn`.
///
/// Only [`crate::render::KeptDraw::Partial`] returns `Some`; initial ring-seeding and catch-up
/// frames (`PartialWholePresent`, `Whole`) and unarmed/failed draws (`Err`) return `None` so
/// `Present1` presents the full surface.
#[inline]
#[doc(hidden)]
pub fn resolve_windows_overlay_present_rects(
    drawn: Result<crate::render::KeptDraw, &'static str>,
    part: Option<damage::RectList<[i32; 4]>>,
) -> Option<damage::RectList<[i32; 4]>> {
    crate::window::host::render::resolve_kept_draw_present(drawn, part, false, None).0
}

/// Whether a submitted Windows overlay frame may pass dirty rectangles to `IDXGISwapChain1::Present1`.
#[inline]
#[doc(hidden)]
pub const fn should_set_windows_overlay_present_rects(
    prewarm: bool,
    gpu_lost: bool,
    gpu_forces_whole: bool,
    compositor_forces_whole: bool,
    alpha_mode: rune_gpu::CompositeAlphaMode,
    has_rects: bool,
) -> bool {
    !prewarm
        && !gpu_lost
        && !gpu_forces_whole
        && !compositor_forces_whole
        && matches!(alpha_mode, rune_gpu::CompositeAlphaMode::PreMultiplied)
        && has_rects
}

/// Plans and arms partial damage for one Windows overlay frame, returning the planned `Present1`
/// dirty rectangles when armed on a preserving `FLIP_SEQUENTIAL` swapchain.
#[cfg(target_os = "windows")]
#[allow(clippy::too_many_arguments)]
pub(super) fn plan_and_arm_windows_overlay(
    live: &mut crate::overlay::Live,
    renderer: &mut crate::render::Renderer,
    gpu: &crate::render::Gpu,
    rt: &crate::runtime::RuntimeCore,
    looped: Option<&[u32]>,
    size: (u32, u32),
    clear: [f32; 4],
    swap: u64,
    atlas: damage::GlyphAtlas,
    fade_stops: [f32; 2],
    copy_dst: bool,
    whole: bool,
    prewarm: bool,
) -> Option<damage::RectList<[i32; 4]>> {
    let surface_damage = renderer.core.plan_surface_damage(&rt.instances, size);
    let surface_damage_changed = !matches!(
        surface_damage,
        rune_render_core::upload::surfaces::SurfaceDamagePlan::Unchanged
    );
    let eligible = WindowsOverlayPartialGate {
        whole,
        prewarm,
        backend: gpu.backend(),
        alpha_mode: live.config.alpha_mode,
        policy_disabled: renderer.core.retained_damage_policy().is_disabled(),
        env_whole_frames: damage::whole_frames(),
        has_native_surfaces: !rt.surfaces.is_empty(),
        surface_damage_changed,
        exceeds_size_cap: renderer.core.damage_size_cap_reason(size, live.config.format).is_some(),
        copy_dst,
    }
    .eligible();
    let copy_target = damage::copy_ring_target_with_pacing(
        Some(&live.surface),
        swap,
        live.config.present_mode,
        eligible,
        live.compositor_pace.allows_preserving_copy_ring(),
    );
    renderer.set_damage_copy_target(copy_target);
    // Only arm when the swapchain preserves back buffers: on a non-preserving target (such as
    // `Immediate` or unpaced `Mailbox`), restoring from a retained texture would copy the entire
    // viewport every frame instead of saving bandwidth over a single clear.
    if !matches!(copy_target, crate::render::CopyRingTarget::Preserving { .. }) {
        let _ = live.damage.plan(
            renderer.last_instances(),
            &rt.instances,
            size,
            clear,
            swap,
            atlas,
            fade_stops,
            false,
        );
        live.damage.note_whole_damage();
        return None;
    }
    if let Some(p) = looped
        && live
            .damage
            .can_patch_loop(
                renderer.last_instances(),
                &rt.instances,
                p,
                size,
                clear,
                swap,
                atlas,
                fade_stops,
            )
            .is_ok()
        && let Ok((present, synthetic_present)) = renderer.core.arm_loop_inline_damage(
            &gpu.device,
            &gpu.queue,
            rt.paint_count(),
            &rt.instances,
            p,
            clear,
            size,
            live.config.format,
            copy_dst,
        )
    {
        live.damage.synthetic_present = synthetic_present;
        live.damage.note_partial_present(gpu, present.as_slice(), size, live.config.format);
        return Some(present);
    }
    let most_pct = live.damage.most_pct_for_gpu(gpu);
    let planned = live.damage.plan_with_images_surfaces_scroll_hint_and_most_inline(
        renderer.last_instances(),
        &rt.instances,
        size,
        clear,
        swap,
        atlas,
        fade_stops,
        true,
        &[],
        &[],
        0,
        false,
        false,
        most_pct,
    );
    match planned.plan {
        damage::InlinePlan::Part { draw, present } => {
            live.damage.note_partial_draw(draw.as_slice(), size, live.config.format);
            renderer.arm_damage_culled_with_synthetic(
                &gpu.device,
                &gpu.queue,
                &rt.instances,
                &draw,
                clear,
                size,
                live.config.format,
                copy_dst,
                live.damage.synthetic_present,
            );
            Some(present)
        }
        damage::InlinePlan::All(_) | damage::InlinePlan::ScrollBlit { .. } => {
            live.damage.note_whole_damage();
            None
        }
    }
}

/// Stages coalesced `Present1` dirty rectangles on a Windows DX12 overlay surface without heap
/// allocation.
#[cfg(target_os = "windows")]
pub(crate) fn set_dx12_overlay_present_rects(surface: &rune_gpu::Surface<'_>, rects: &[[i32; 4]]) {
    use rune_win32::Win32::Foundation::RECT;

    if rects.is_empty() {
        return;
    }
    if let Some([left, top, right, bottom]) =
        crate::window::host::render::submit::coalesce_dx12_present_rects(rects)
    {
        surface.set_present_rects(&[RECT { left, top, right, bottom }]);
        return;
    }
    let mut buf = [RECT { left: 0, top: 0, right: 0, bottom: 0 }; crate::render::MAX_RECTS];
    let count = rects.len().min(buf.len());
    for (dst, &[left, top, right, bottom]) in buf.iter_mut().zip(rects) {
        *dst = RECT { left, top, right, bottom };
    }
    surface.set_present_rects(&buf[..count]);
}

#[cfg(test)]
#[path = "damage_tests.rs"]
mod tests;
