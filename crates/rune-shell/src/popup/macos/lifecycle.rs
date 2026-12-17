//! Explicit per-panel lifecycle state machine for macOS `NSPanel` popup hosting.
//!
//! Transitions strictly through `Closed -> Opening -> Open -> Closing -> Closed` using
//! data-carrying variants (zero boolean phase flags). Guarantees two key invariants:
//! 1. A panel is never attached as a child window or ordered on screen until its first Metal frame
//!    has been rendered and committed (`Opening -> Open`).
//! 2. Teardown always drops the `wgpu::Surface` (`DropGpuSurface`) strictly before detaching the
//!    child window (`DetachChildWindow`, when attached) and ordering out/closing the `NSPanel`
//!    (`OrderOutAndClosePanel`).

use crate::machine::Effects;
use crate::popup::sanitize_scale_factor;

/// Sub-stage of [`PanelLifecycle::Closing`] enforcing exact native teardown order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum CloseStage {
    /// Waiting for `wgpu::Surface` / `Renderer` teardown before touching AppKit child relationships
    /// or closing the `NSPanel`.
    DroppingSurface {
        /// Whether `addChildWindow:ordered:` was called while open and therefore requires
        /// `removeChildWindow:` before `orderOut`/`close`.
        detach_child: bool,
    },
    /// GPU surface has been dropped; waiting for `parent.removeChildWindow(&panel)`.
    DetachingChild,
    /// Child window has been detached (or was never attached); waiting for `orderOut`/`close`.
    ClosingPanel,
}

/// Explicit lifecycle state of one native macOS `NSPanel` popup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum PanelLifecycle {
    /// No native panel or GPU surface exists (initial and terminal state).
    #[default]
    Closed,
    /// Hidden `NSPanel` and Metal `wgpu::Surface` are created; waiting for the first GPU frame
    /// matching `configure_serial` to commit before attaching to the parent window and ordering
    /// on screen.
    Opening {
        configure_serial: u32,
        passive: bool,
    },
    /// First GPU frame has landed; the `NSPanel` is attached to its parent via `addChildWindow`
    /// and visible without activating the app or stealing key focus.
    Open {
        configure_serial: u32,
        passive: bool,
    },
    /// Deterministic teardown sequence ensuring GPU surface drop strictly precedes
    /// `removeChildWindow` and `orderOut`/`close`.
    Closing { stage: CloseStage },
}

impl PanelLifecycle {
    #[doc(hidden)] pub const fn is_opening(self) -> bool {
        matches!(self, Self::Opening { .. })
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn is_open(self) -> bool {
        matches!(self, Self::Open { .. })
    }

    #[doc(hidden)] pub const fn is_closed(self) -> bool {
        matches!(self, Self::Closed)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn is_passive(self) -> bool {
        match self {
            Self::Opening { passive, .. } | Self::Open { passive, .. } => passive,
            Self::Closed | Self::Closing { .. } => false,
        }
    }
}

/// Inputs driving [`step`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum PanelEvent {
    /// Native hidden `NSPanel` and Metal surface were created; publish initial `Configured`.
    Open {
        configure_serial: u32,
        passive: bool,
    },
    /// First (or updated) GPU frame was rendered and presented for `configure_serial`.
    FrameCommitted { configure_serial: u32 },
    /// Host requested a live reposition with `token` and newly solved frame serial.
    Reposition { token: u32, configure_serial: u32 },
    /// Backing display scale factor changed.
    ScaleChanged { scale_factor: f32 },
    /// Begin deterministic teardown (idempotent when already `Closing` or `Closed`).
    BeginClose,
    /// `MacPopupSurface` finished tearing down and dropped its `wgpu::Surface`.
    SurfaceDropped,
    /// `parent.removeChildWindow(&panel)` completed.
    ChildDetached,
    /// `panel.orderOut(None)` and `panel.close()` completed.
    PanelClosed,
}

/// Ordered side effects returned by [`step`] for the native macOS backend to execute.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum PanelEffect {
    EmitConfigured { serial: u32 },
    EmitRepositionedAndConfigured { token: u32, serial: u32 },
    AttachChildAndOrderFront,
    ApplyPanelFrame,
    SyncBackingScale(f32),
    DropGpuSurface,
    DetachChildWindow,
    OrderOutAndClosePanel,
}

/// Pure transition function for [`PanelLifecycle`].
#[doc(hidden)] pub fn step(state: &mut PanelLifecycle, event: PanelEvent) -> Effects<PanelEffect> {
    match (*state, event) {
        (
            PanelLifecycle::Closed,
            PanelEvent::Open {
                configure_serial,
                passive,
            },
        ) => {
            *state = PanelLifecycle::Opening {
                configure_serial,
                passive,
            };
            Effects::one(PanelEffect::EmitConfigured {
                serial: configure_serial,
            })
        }

        (
            PanelLifecycle::Opening {
                configure_serial,
                passive,
            },
            PanelEvent::FrameCommitted {
                configure_serial: committed,
            },
        ) if committed == configure_serial => {
            *state = PanelLifecycle::Open {
                configure_serial,
                passive,
            };
            Effects::one(PanelEffect::AttachChildAndOrderFront)
        }

        (
            PanelLifecycle::Open {
                configure_serial, ..
            },
            PanelEvent::FrameCommitted {
                configure_serial: committed,
            },
        ) if committed == configure_serial => Effects::one(PanelEffect::ApplyPanelFrame),

        (
            PanelLifecycle::Open { passive, .. },
            PanelEvent::Reposition {
                token,
                configure_serial,
            },
        ) => {
            *state = PanelLifecycle::Open {
                configure_serial,
                passive,
            };
            Effects::one(PanelEffect::EmitRepositionedAndConfigured {
                token,
                serial: configure_serial,
            })
        }

        (
            PanelLifecycle::Opening { .. } | PanelLifecycle::Open { .. },
            PanelEvent::ScaleChanged { scale_factor },
        ) => Effects::one(PanelEffect::SyncBackingScale(sanitize_scale_factor(
            scale_factor,
        ))),

        (PanelLifecycle::Opening { .. }, PanelEvent::BeginClose) => {
            *state = PanelLifecycle::Closing {
                stage: CloseStage::DroppingSurface {
                    detach_child: false,
                },
            };
            Effects::one(PanelEffect::DropGpuSurface)
        }

        (PanelLifecycle::Open { .. }, PanelEvent::BeginClose) => {
            *state = PanelLifecycle::Closing {
                stage: CloseStage::DroppingSurface { detach_child: true },
            };
            Effects::one(PanelEffect::DropGpuSurface)
        }

        (
            PanelLifecycle::Closing {
                stage: CloseStage::DroppingSurface { detach_child: true },
            },
            PanelEvent::SurfaceDropped,
        ) => {
            *state = PanelLifecycle::Closing {
                stage: CloseStage::DetachingChild,
            };
            Effects::one(PanelEffect::DetachChildWindow)
        }

        (
            PanelLifecycle::Closing {
                stage:
                    CloseStage::DroppingSurface {
                        detach_child: false,
                    },
            },
            PanelEvent::SurfaceDropped,
        ) => {
            *state = PanelLifecycle::Closing {
                stage: CloseStage::ClosingPanel,
            };
            Effects::one(PanelEffect::OrderOutAndClosePanel)
        }

        (
            PanelLifecycle::Closing {
                stage: CloseStage::DetachingChild,
            },
            PanelEvent::ChildDetached,
        ) => {
            *state = PanelLifecycle::Closing {
                stage: CloseStage::ClosingPanel,
            };
            Effects::one(PanelEffect::OrderOutAndClosePanel)
        }

        (
            PanelLifecycle::Closing {
                stage: CloseStage::ClosingPanel,
            },
            PanelEvent::PanelClosed,
        ) => {
            *state = PanelLifecycle::Closed;
            Effects::none()
        }

        _ => Effects::none(),
    }
}
