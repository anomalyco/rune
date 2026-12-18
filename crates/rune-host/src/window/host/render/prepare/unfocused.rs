//! Fail-closed probes and direct arming helpers for unfocused retained partial damage:
//!
//! - [`UnfocusedQuietBlitProbe`] / [`prepare_unfocused_synthetic_quiet_blit`]: actively paced
//!   empty-damage (`synthetic_present`) stationary windows (`EmptyDamageBlitGate`).
//! - [`UnfocusedPartialCadenceProbe`] / [`prepare_unfocused_partial_cadence`]: visible unfocused
//!   windows emitting consecutive non-synthetic partial-damage frames at `>= 4 Hz` (`<= 250 ms`
//!   apart), re-arming `retained_damage` via `RetainedEvent::ArmPartial` while keeping slow
//!   `1–2 Hz` carets, empty frames, full-window redraws, and occluded/hidden/rested windows cold.

/// Fail-closed pre-plan probe deciding whether an actively paced unfocused window may evaluate
/// empty-damage (`synthetic_present`) quiet-blit priming instead of immediately reporting
/// `whole_why = "unfocused"`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct UnfocusedQuietBlitProbe {
    #[doc(hidden)]
    pub whole_none: bool,
    #[doc(hidden)]
    pub compositor_active: bool,
    #[doc(hidden)]
    pub corners_zero: bool,
    #[doc(hidden)]
    pub looped_none: bool,
    #[doc(hidden)]
    pub dirty_images_none: bool,
    #[doc(hidden)]
    pub surfaces_empty: bool,
    #[doc(hidden)]
    pub effects_empty: bool,
    #[doc(hidden)]
    pub loop_check_on: bool,
    #[doc(hidden)]
    pub actively_paced: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl UnfocusedQuietBlitProbe {
    #[inline]
    #[doc(hidden)]
    pub const fn eligible(self) -> bool {
        self.whole_none
            && !self.compositor_active
            && self.corners_zero
            && self.looped_none
            && self.dirty_images_none
            && self.surfaces_empty
            && self.effects_empty
            && !self.loop_check_on
            && self.actively_paced
    }
}

/// Fail-closed pre-plan probe deciding whether a visible, non-rested unfocused window may track
/// consecutive non-synthetic partial-damage frames for cadence-gated re-arming (`>= 4 Hz`,
/// `<= 250 ms` apart) instead of staying permanently pinned to `whole_why = "unfocused"`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct UnfocusedPartialCadenceProbe {
    #[doc(hidden)]
    pub whole_none: bool,
    #[doc(hidden)]
    pub compositor_active: bool,
    #[doc(hidden)]
    pub visible: bool,
    #[doc(hidden)]
    pub not_rested: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl UnfocusedPartialCadenceProbe {
    #[inline]
    #[doc(hidden)]
    pub const fn eligible(self) -> bool {
        self.whole_none && !self.compositor_active && self.visible && self.not_rested
    }
}

/// Outcome of preparing an unfocused `synthetic_present` quiet-blit or cadence-gated partial frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum UnfocusedQuietArm {
    /// Focused window, already-allocated matching unfocused `Retained` (with any active quiet-blit
    /// timestamp refreshed), or non-synthetic draw passed to the quiet-blit helper: continue into
    /// `arm_damage_culled_with_synthetic`.
    NotApplicable,
    /// Unfocused priming (`PrimingUnfocused` / `UnfocusedCadence::Priming`) or allocation
    /// (`Behind`) was armed on `DamageState`; skip `arm_damage_culled_with_synthetic`.
    #[cfg_attr(
        any(
            target_arch = "wasm32",
            not(any(feature = "partial-damage", feature = "test-hooks"))
        ),
        allow(dead_code)
    )]
    ArmedDirectly,
    /// Rejected due to clear, size, policy cap, or unfocused suppression; caller records the
    /// returned whole-frame reason.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Rejected(&'static str),
}

#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "partial-damage", feature = "test-hooks")
))]
fn reject_unfocused_arm(
    d: &mut rune_render_core::damaged::DamageState,
    why: &'static str,
) -> UnfocusedQuietArm {
    d.armed.clear();
    d.loop_armed = false;
    d.hazard_scratch.reset_armed();
    let old_runs = d.runs.take();
    d.scratch.stash_runs(old_runs);
    (d.layers_reached, d.use_copy, d.drawn) = (false, false, Some(Err(why)));
    d.present_baseline.begin_frame();
    d.sync_gauge();
    UnfocusedQuietArm::Rejected(why)
}

#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "partial-damage", feature = "test-hooks")
))]
fn allocate_and_install_unfocused_retained(
    d: &mut rune_render_core::damaged::DamageState,
    device: &rune_gpu::Device,
    clear: [f32; 4],
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
    view_format: rune_gpu::TextureFormat,
    needs_blit: bool,
) {
    use rune_render_core::damaged::{Blit, Clear, Retained, RetainedHazards};

    if clear == [0.0; 4]
        && d.clear_transparent
            .as_ref()
            .is_none_or(|c| c.format != view_format)
    {
        d.clear_transparent = Some(Clear::new(device, view_format));
    }
    if needs_blit && d.blit.as_ref().is_none_or(|b| b.format != view_format) {
        d.blit = Some(Blit::new(device, view_format));
    }
    let view_formats = if view_format != format {
        &[view_format][..]
    } else {
        &[]
    };
    let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT
        | rune_gpu::TextureUsages::COPY_SRC
        | if needs_blit {
            rune_gpu::TextureUsages::TEXTURE_BINDING
        } else {
            rune_gpu::TextureUsages::COPY_DST
        };
    let texture = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("last frame"),
        size: rune_gpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage,
        view_formats,
    });
    let view = texture.create_view(&rune_gpu::TextureViewDescriptor {
        format: (view_format != format).then_some(view_format),
        ..Default::default()
    });
    let blit_bind = needs_blit.then(|| d.blit.as_ref().expect("blit prepared").bind(device, &view));
    d.retained.install(Retained {
        texture: texture.into(),
        view,
        view_format,
        blit_bind,
        hazards: RetainedHazards::default(),
        scroll_back: None,
    });
}

#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "partial-damage", feature = "test-hooks")
))]
fn arm_unfocused_direct_state(
    d: &mut rune_render_core::damaged::DamageState,
    draw: &[[u32; 4]],
    clear: [f32; 4],
    copy_dst: bool,
) -> UnfocusedQuietArm {
    d.armed.clear();
    d.hazard_scratch.reset_armed();
    d.armed.extend(
        draw.iter()
            .take(rune_render_core::damaged::MAX_RECTS)
            .copied(),
    );
    let old_runs = d.runs.take();
    d.scratch.stash_runs(old_runs);
    (
        d.layers_reached,
        d.loop_armed,
        d.use_copy,
        d.clear,
        d.last_restore,
        d.last_copy_plan,
    ) = (
        false,
        false,
        copy_dst,
        clear,
        Default::default(),
        Default::default(),
    );
    d.scroll_blit = None;
    d.last_scroll_blit = Default::default();
    d.drawn = Some(Err("drawn by the compositor"));
    d.present_baseline.begin_frame();
    d.sync_gauge();
    UnfocusedQuietArm::ArmedDirectly
}

/// Whole-frame fallback when `partial-damage` is disabled.
#[cfg(all(
    not(target_arch = "wasm32"),
    not(any(feature = "partial-damage", feature = "test-hooks"))
))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn prepare_unfocused_synthetic_quiet_blit(
    _renderer: &crate::render::Renderer,
    _device: &rune_gpu::Device,
    _draw: &[[u32; 4]],
    _clear: [f32; 4],
    _size: (u32, u32),
    _format: rune_gpu::TextureFormat,
    _copy_dst: bool,
    _now: crate::time::Instant,
) -> UnfocusedQuietArm {
    UnfocusedQuietArm::Rejected("whole frames")
}

/// Advances unfocused `RetainedState` for an actively paced empty-damage (`synthetic_present`)
/// frame so stationary unfocused windows can prime and execute `EmptyDamageBlitGate` while still
/// expiring cleanly after `UNFOCUSED_RETAINED_RELEASE_AFTER` (`2 s`) of unfocused idle.
#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "partial-damage", feature = "test-hooks")
))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn prepare_unfocused_synthetic_quiet_blit(
    renderer: &crate::render::Renderer,
    device: &rune_gpu::Device,
    draw: &[[u32; 4]],
    clear: [f32; 4],
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
    copy_dst: bool,
    now: crate::time::Instant,
) -> UnfocusedQuietArm {
    use rune_render_core::damaged::retained::UNFOCUSED_RETAINED_RELEASE_AFTER;
    use rune_render_core::damaged::{Retained, RetainedDamagePolicy, RetainedSpec, RetainedState};

    if draw != [[0u32, 0, 1, 1]].as_slice() {
        return UnfocusedQuietArm::NotApplicable;
    }

    enum Step {
        NotApplicable,
        PrimeDirect,
        Allocate,
        Reject(&'static str),
    }

    let view_format = renderer.format();
    let needs_blit = !copy_dst;
    let spec = RetainedSpec {
        size,
        format,
        view_format,
        needs_blit,
    };

    let mut retired: Option<Retained> = None;
    let outcome = {
        let mut guard = renderer.core.lock_damage();
        let d = &mut *guard;
        let unfocused = matches!(
            d.retained,
            RetainedState::ColdUnfocused { .. }
                | RetainedState::UnfocusedCadence(_)
                | RetainedState::PrimingUnfocused { .. }
                | RetainedState::PrimedUnfocused { .. }
                | RetainedState::Behind {
                    unfocused_since: Some(_),
                    ..
                }
                | RetainedState::Current {
                    unfocused_since: Some(_),
                    ..
                }
        );
        if !unfocused {
            return UnfocusedQuietArm::NotApplicable;
        }
        let mobile_tbdr_gated = d.policy == RetainedDamagePolicy::MobileTbdr
            && d.policy.gates_small_area_for(size, format);
        let step = if !rune_render_core::damaged::supports_clear(clear) {
            Step::Reject("clear")
        } else if size.0 == 0 || size.1 == 0 {
            Step::Reject("size")
        } else if d.policy.exceeds_cap_for(size, format) {
            Step::Reject(d.policy.reject_reason(true))
        } else {
            match &mut d.retained {
                RetainedState::Behind {
                    retained,
                    unfocused_since: Some(since),
                    cadence_keep_until,
                    ..
                }
                | RetainedState::Current {
                    retained,
                    unfocused_since: Some(since),
                    cadence_keep_until,
                    ..
                } => {
                    let cadence_until = (*cadence_keep_until).filter(|&until| now < until);
                    let within_unfocus =
                        now.saturating_duration_since(*since) < UNFOCUSED_RETAINED_RELEASE_AFTER;
                    if (cadence_until.is_some() || within_unfocus) && retained.matches(spec) {
                        if let Some(until) = cadence_until {
                            // Keep `unfocused_since` intact so spare layers still reclaim at 2 s.
                            *cadence_keep_until =
                                Some(until.max(now + UNFOCUSED_RETAINED_RELEASE_AFTER));
                        } else {
                            *since = now;
                            *cadence_keep_until = None;
                        }
                        Step::NotApplicable
                    } else if mobile_tbdr_gated {
                        Step::Reject(d.policy.reject_reason_for(false, true))
                    } else {
                        Step::PrimeDirect
                    }
                }
                _ if mobile_tbdr_gated => Step::Reject(d.policy.reject_reason_for(false, true)),
                RetainedState::PrimedUnfocused { spec: old, since }
                    if *old == spec
                        && now.saturating_duration_since(*since)
                            < UNFOCUSED_RETAINED_RELEASE_AFTER =>
                {
                    Step::Allocate
                }
                RetainedState::ColdUnfocused { .. }
                | RetainedState::UnfocusedCadence(_)
                | RetainedState::PrimingUnfocused { .. }
                | RetainedState::PrimedUnfocused { .. } => Step::PrimeDirect,
                _ => Step::NotApplicable,
            }
        };
        match step {
            Step::NotApplicable => UnfocusedQuietArm::NotApplicable,
            Step::Reject(why) => {
                if d.policy.exceeds_cap_for(size, format) || mobile_tbdr_gated {
                    let prev = std::mem::replace(
                        &mut d.retained,
                        RetainedState::ColdUnfocused { since: now },
                    );
                    retired = match prev {
                        RetainedState::Behind { retained, .. }
                        | RetainedState::Current { retained, .. } => Some(retained),
                        _ => None,
                    };
                }
                reject_unfocused_arm(d, why)
            }
            Step::PrimeDirect | Step::Allocate => {
                if matches!(step, Step::PrimeDirect) {
                    let prev = std::mem::replace(
                        &mut d.retained,
                        RetainedState::PrimingUnfocused { spec, since: now },
                    );
                    retired = match prev {
                        RetainedState::Behind { retained, .. }
                        | RetainedState::Current { retained, .. } => Some(retained),
                        _ => None,
                    };
                } else {
                    d.retained = RetainedState::PrimedUnfocused { spec, since: now };
                    allocate_and_install_unfocused_retained(
                        d,
                        device,
                        clear,
                        size,
                        format,
                        view_format,
                        needs_blit,
                    );
                }
                arm_unfocused_direct_state(d, &[[0, 0, 1, 1]], clear, copy_dst)
            }
        }
    };
    drop(retired);
    outcome
}

/// Whole-frame fallback when `partial-damage` is disabled.
#[cfg(all(
    not(target_arch = "wasm32"),
    not(any(feature = "partial-damage", feature = "test-hooks"))
))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn prepare_unfocused_partial_cadence(
    _renderer: &crate::render::Renderer,
    _device: &rune_gpu::Device,
    _draw: &[[u32; 4]],
    _clear: [f32; 4],
    _size: (u32, u32),
    _format: rune_gpu::TextureFormat,
    _copy_dst: bool,
    _now: crate::time::Instant,
) -> UnfocusedQuietArm {
    UnfocusedQuietArm::Rejected("whole frames")
}

/// Advances a suppressed unfocused window's `RetainedState` via `RetainedEvent::ArmPartial` for a
/// visible, non-synthetic partial-damage frame.
///
/// Only consecutive partial frames arriving within `UNFOCUSED_ACTIVE_PARTIAL_MAX_INTERVAL`
/// (`250 ms`, `>= 4 Hz`) advance into `PrimeDirect` and then `Allocate` (seeding
/// `cadence_keep_until` for `2 s` without overwriting `unfocused_since`). Empty draws, slow
/// `1–2 Hz` carets, and policy-rejected surfaces remain unallocated and return
/// [`UnfocusedQuietArm::Rejected`].
#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "partial-damage", feature = "test-hooks")
))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn prepare_unfocused_partial_cadence(
    renderer: &crate::render::Renderer,
    device: &rune_gpu::Device,
    draw: &[[u32; 4]],
    clear: [f32; 4],
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
    copy_dst: bool,
    now: crate::time::Instant,
) -> UnfocusedQuietArm {
    use rune_render_core::damaged::{
        RetainedEffect, RetainedEvent, RetainedSpec, armed_rect_pixels, supports_clear,
    };

    if draw.is_empty() {
        return UnfocusedQuietArm::Rejected("unfocused");
    }

    let view_format = renderer.format();
    let needs_blit = !copy_dst;
    let spec = RetainedSpec {
        size,
        format,
        view_format,
        needs_blit,
    };

    let (outcome, retired) = {
        let mut guard = renderer.core.lock_damage();
        let d = &mut *guard;
        if !d.retained.is_suppressed_unfocused() {
            return UnfocusedQuietArm::NotApplicable;
        }
        if !supports_clear(clear) {
            return reject_unfocused_arm(d, "clear");
        }
        if size.0 == 0 || size.1 == 0 {
            return reject_unfocused_arm(d, "size");
        }
        let policy = d.policy;
        let exceeded_cap = policy.exceeds_cap_for(size, format);
        let armed_pixels = if !exceeded_cap && policy.gates_small_area_for(size, format) {
            armed_rect_pixels(draw, size)
        } else {
            0
        };
        let (effect, retired) = d.retained.step_with_clock(
            RetainedEvent::ArmPartial { spec, armed_pixels },
            policy,
            || now,
        );
        let outcome = match effect {
            RetainedEffect::None => {
                let why =
                    policy.reject_reason_for(exceeded_cap, d.retained.is_suppressed_unfocused());
                reject_unfocused_arm(d, why)
            }
            RetainedEffect::PrimeDirect => arm_unfocused_direct_state(d, draw, clear, copy_dst),
            RetainedEffect::Allocate => {
                allocate_and_install_unfocused_retained(
                    d,
                    device,
                    clear,
                    size,
                    format,
                    view_format,
                    needs_blit,
                );
                arm_unfocused_direct_state(d, draw, clear, copy_dst)
            }
            RetainedEffect::Reuse => UnfocusedQuietArm::NotApplicable,
        };
        (outcome, retired)
    };
    drop(retired);
    outcome
}
