//! Explicit state machine for long-jump animated virtual reveals (`> GLIDE_REACH * viewport` away).
//!
//! Instead of mounting and discarding the destination on frame 0 before rewinding to the glide
//! launch point, a long-jump animated reveal jumps straight to the launch point in
//! [`GlideRevealState::Approaching`] and transitions to [`GlideRevealState::SettlingExact`] once
//! the glide enters the destination overscan window so `GlideTo` refines against exact measured
//! geometry.
use rune_motion::NodeId;

use super::ScrollReveal;
use crate::machine::Effects;

/// Maximum exact-geometry refinement and re-approach passes across the entire lifetime of one
/// long-jump animated reveal.
pub(in crate::runtime) const GLIDE_SETTLE_PASSES: u8 = 8;

/// Explicit state machine for long-jump animated virtual reveals.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::runtime) enum GlideRevealState {
    #[default]
    Idle,
    Approaching {
        id: NodeId,
        viewport: String,
        reveal: ScrollReveal,
        detached: bool,
        estimated_end: f64,
        passes_left: u8,
        launch_frame: Option<u64>,
    },
    SettlingExact {
        id: NodeId,
        viewport: String,
        reveal: ScrollReveal,
        detached: bool,
        passes_left: u8,
    },
}

impl GlideRevealState {
    #[inline]
    pub(in crate::runtime) fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    #[inline]
    pub(in crate::runtime) fn launched_on(&self, target: NodeId, frame: u64) -> bool {
        matches!(
            self,
            Self::Approaching { id, launch_frame: Some(f), .. }
                if *id == target && *f == frame
        )
    }

    #[inline]
    pub(in crate::runtime) fn viewport(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Approaching { viewport, .. } | Self::SettlingExact { viewport, .. } => {
                Some(viewport.as_str())
            }
        }
    }

    #[inline]
    pub(in crate::runtime) fn viewport_id(&self) -> Option<NodeId> {
        match self {
            Self::Idle => None,
            Self::Approaching { id, .. } | Self::SettlingExact { id, .. } => Some(*id),
        }
    }

    #[inline]
    pub(in crate::runtime) fn viewport_of(&self, target: NodeId) -> Option<&str> {
        match self {
            Self::Approaching { id, viewport, .. } | Self::SettlingExact { id, viewport, .. }
                if *id == target =>
            {
                Some(viewport.as_str())
            }
            _ => None,
        }
    }

    #[inline]
    pub(in crate::runtime) fn reveal(&self) -> Option<&ScrollReveal> {
        match self {
            Self::Idle => None,
            Self::Approaching { reveal, .. } | Self::SettlingExact { reveal, .. } => Some(reveal),
        }
    }

    #[inline]
    pub(in crate::runtime) fn detached(&self) -> bool {
        match self {
            Self::Idle => false,
            Self::Approaching { detached, .. } | Self::SettlingExact { detached, .. } => *detached,
        }
    }
}

pub(in crate::runtime) enum GlideRevealEvent<'a> {
    BeginApproach {
        id: NodeId,
        viewport: String,
        reveal: ScrollReveal,
        detached: bool,
        estimated_end: f64,
    },
    MarkLaunched {
        frame: u64,
    },
    ClampEstimate {
        max: f64,
    },
    NewTail {
        viewport: &'a str,
        key: &'a str,
    },
    Tick {
        offset: f64,
        viewport_h: f64,
        gliding: bool,
        frame: u64,
    },
    Refined {
        mounted: bool,
        target_offset: f64,
        current_offset: f64,
        aim_offset: Option<f64>,
        viewport_h: f64,
        gliding: bool,
    },
    NoProgress,
    ReleasePin {
        viewport: &'a str,
    },
    Stop {
        viewport: &'a str,
    },
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) enum GlideRevealEffect {
    Launch {
        estimated_end: f64,
        detached: bool,
    },
    RefineExact,
    Retarget {
        target_offset: f64,
        detached: bool,
    },
    MountAndRefine {
        detached: bool,
    },
}

/// Pure transition function for [`GlideRevealState`].
pub(in crate::runtime) fn step_glide_reveal(
    state: &mut GlideRevealState,
    event: GlideRevealEvent<'_>,
) -> Effects<GlideRevealEffect> {
    match event {
        GlideRevealEvent::Cancel | GlideRevealEvent::NoProgress => {
            *state = GlideRevealState::Idle;
            Effects::none()
        }
        GlideRevealEvent::Stop { viewport: target } => {
            if state.viewport() == Some(target) {
                *state = GlideRevealState::Idle;
            }
            Effects::none()
        }
        GlideRevealEvent::ReleasePin { viewport: target } => {
            match state {
                GlideRevealState::Approaching { viewport, detached, .. }
                | GlideRevealState::SettlingExact { viewport, detached, .. }
                    if viewport == target =>
                {
                    *detached = true;
                }
                _ => {}
            }
            Effects::none()
        }
        GlideRevealEvent::NewTail { viewport: target, key } => {
            match state {
                GlideRevealState::Approaching { viewport, reveal, detached, .. }
                | GlideRevealState::SettlingExact { viewport, reveal, detached, .. }
                    if viewport == target && !*detached =>
                {
                    reveal.scope = None;
                    reveal.key.clear();
                    reveal.key.push_str(key);
                    reveal.highlight = None;
                }
                _ => {}
            }
            Effects::none()
        }
        GlideRevealEvent::MarkLaunched { frame } => {
            if let GlideRevealState::Approaching { launch_frame, .. } = state {
                *launch_frame = Some(frame);
            }
            Effects::none()
        }
        GlideRevealEvent::ClampEstimate { max } => {
            if let GlideRevealState::Approaching { estimated_end, .. } = state {
                *estimated_end = estimated_end.clamp(0.0, max.max(0.0));
            }
            Effects::none()
        }
        GlideRevealEvent::BeginApproach { id, viewport, mut reveal, detached, estimated_end } => {
            reveal.unless_visible = false;
            *state = GlideRevealState::Approaching {
                id,
                viewport,
                reveal,
                detached,
                estimated_end,
                passes_left: GLIDE_SETTLE_PASSES,
                launch_frame: None,
            };
            Effects::one(GlideRevealEffect::Launch { estimated_end, detached })
        }
        GlideRevealEvent::Tick { offset, viewport_h, gliding, frame } => match state {
            GlideRevealState::Idle => Effects::none(),
            GlideRevealState::Approaching { estimated_end, launch_frame, .. } => {
                if *launch_frame == Some(frame) {
                    return Effects::none();
                }
                *launch_frame = None;
                if (offset - *estimated_end).abs() <= viewport_h.max(0.0) || !gliding {
                    if let GlideRevealState::Approaching { id, viewport, reveal, detached, passes_left, .. } =
                        std::mem::take(state)
                    {
                        *state = GlideRevealState::SettlingExact {
                            id,
                            viewport,
                            reveal,
                            detached,
                            passes_left,
                        };
                    }
                    Effects::one(GlideRevealEffect::RefineExact)
                } else {
                    Effects::none()
                }
            }
            GlideRevealState::SettlingExact { passes_left, .. } => {
                if *passes_left == 0 && !gliding {
                    *state = GlideRevealState::Idle;
                    Effects::none()
                } else {
                    Effects::one(GlideRevealEffect::RefineExact)
                }
            }
        },
        GlideRevealEvent::Refined {
            mounted,
            target_offset,
            current_offset,
            aim_offset,
            viewport_h,
            gliding,
        } => match state {
            GlideRevealState::SettlingExact { detached, passes_left, .. } => {
                let detached = *detached;
                if mounted {
                    if gliding {
                        if aim_offset.is_some_and(|aim| (target_offset - aim).abs() < 0.5) {
                            Effects::none()
                        } else if *passes_left > 0 {
                            *passes_left -= 1;
                            Effects::one(GlideRevealEffect::Retarget { target_offset, detached })
                        } else {
                            *state = GlideRevealState::Idle;
                            Effects::none()
                        }
                    } else if (target_offset - current_offset).abs() < 0.5 {
                        *state = GlideRevealState::Idle;
                        Effects::none()
                    } else if *passes_left > 0 {
                        *passes_left -= 1;
                        Effects::one(GlideRevealEffect::Retarget { target_offset, detached })
                    } else {
                        *state = GlideRevealState::Idle;
                        Effects::none()
                    }
                } else if (target_offset - current_offset).abs() > viewport_h.max(0.0) {
                    if *passes_left > 0 {
                        let next_passes = *passes_left - 1;
                        if let GlideRevealState::SettlingExact { id, viewport, reveal, detached, .. } =
                            std::mem::take(state)
                        {
                            *state = GlideRevealState::Approaching {
                                id,
                                viewport,
                                reveal,
                                detached,
                                estimated_end: target_offset,
                                passes_left: next_passes,
                                launch_frame: None,
                            };
                        }
                        if !gliding || aim_offset.is_none_or(|aim| (target_offset - aim).abs() >= 0.5) {
                            Effects::one(GlideRevealEffect::Retarget { target_offset, detached })
                        } else {
                            Effects::none()
                        }
                    } else {
                        *state = GlideRevealState::Idle;
                        Effects::none()
                    }
                } else if gliding {
                    if aim_offset.is_none_or(|aim| (target_offset - aim).abs() >= 0.5) && *passes_left > 0 {
                        *passes_left -= 1;
                        Effects::one(GlideRevealEffect::Retarget { target_offset, detached })
                    } else {
                        Effects::none()
                    }
                } else if (target_offset - current_offset).abs() >= 0.5 {
                    if *passes_left > 0 {
                        *passes_left -= 1;
                        Effects::one(GlideRevealEffect::Retarget { target_offset, detached })
                    } else {
                        *state = GlideRevealState::Idle;
                        Effects::none()
                    }
                } else if *passes_left > 0 {
                    *passes_left -= 1;
                    Effects::one(GlideRevealEffect::MountAndRefine { detached })
                } else {
                    *state = GlideRevealState::Idle;
                    Effects::none()
                }
            }
            GlideRevealState::Idle | GlideRevealState::Approaching { .. } => Effects::none(),
        },
    }
}
