//! Explicit lifecycle, hover, and window-chrome state machines for native Win32 popups.
//!
//! Every Win32 popup transitions strictly through:
//! `Closed -> Opening -> Open -> Closing(AwaitingSurfaceDrop) -> Closing(AwaitingHwndDestroy) -> Closed`.
//!
//! Invariants enforced by construction:
//! - A popup `HWND` stays hidden while `Opening` and is revealed via `SW_SHOWNOACTIVATE` only
//!   after its first rendered GPU frame presents (`Win32PopupEvent::FramePresented`).
//! - Teardown never destroys the `HWND` before the DX12 `wgpu::Surface` and DirectComposition
//!   `Handover` have been dropped (`TeardownPhase::AwaitingSurfaceDrop` -> `SurfaceDropped` ->
//!   `TeardownPhase::AwaitingHwndDestroy`).
//! - External OS window destruction (`ExternalHwndDestroyed`) still drops the GPU surface cleanly
//!   without issuing a redundant `DestroyWindow`.

use crate::machine::Effects;
use crate::popup::{PopupAnchorRect, PopupId, sanitize_scale_factor};

#[doc(hidden)] pub use super::geometry::PhysicalRect;

/// Ordered teardown sub-phase guaranteeing DX12 swapchain destruction strictly precedes
/// `DestroyWindow(hwnd)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub enum TeardownPhase {
    /// GPU surface (`wgpu::Surface` + optional DirectComposition `Handover`) must drop first.
    AwaitingSurfaceDrop,
    /// GPU surface has dropped; `DestroyWindow(hwnd)` may now execute.
    AwaitingHwndDestroy,
    /// The OS already began destroying the `HWND` externally; only the GPU surface remains to
    /// drop (never call `DestroyWindow` again).
    ExternalSurfaceOnly,
}

/// Explicit lifecycle state of a single native Win32 popup window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum Win32PopupState {
    /// No `HWND` or GPU surface exists.
    #[default]
    Closed,
    /// Hidden owned `WS_POPUP` `HWND` and GPU surface exist; awaiting first GPU frame present
    /// before revealing via `SW_SHOWNOACTIVATE`.
    Opening {
        physical_rect: PhysicalRect,
        logical_rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
        grab_attached: bool,
    },
    /// Revealed non-activating `HWND` with a presented GPU surface.
    Open {
        physical_rect: PhysicalRect,
        logical_rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
        grab_attached: bool,
    },
    /// Ordered teardown in progress; prevents any further rendering, repositioning, or
    /// `DestroyWindow` before the GPU surface has been released.
    Closing { phase: TeardownPhase },
}

impl Win32PopupState {
    #[doc(hidden)] pub const fn is_live(self) -> bool {
        matches!(self, Self::Opening { .. } | Self::Open { .. })
    }

    #[doc(hidden)] pub const fn is_open(self) -> bool {
        matches!(self, Self::Open { .. })
    }

    #[doc(hidden)] pub const fn physical_rect(self) -> Option<PhysicalRect> {
        match self {
            Self::Opening { physical_rect, .. } | Self::Open { physical_rect, .. } => {
                Some(physical_rect)
            }
            Self::Closed | Self::Closing { .. } => None,
        }
    }

    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    #[doc(hidden)] pub const fn logical_rect(self) -> Option<PopupAnchorRect> {
        match self {
            Self::Opening { logical_rect, .. } | Self::Open { logical_rect, .. } => {
                Some(logical_rect)
            }
            Self::Closed | Self::Closing { .. } => None,
        }
    }

    #[doc(hidden)] pub const fn scale_factor(self) -> Option<f32> {
        match self {
            Self::Opening { scale_factor, .. } | Self::Open { scale_factor, .. } => {
                Some(scale_factor)
            }
            Self::Closed | Self::Closing { .. } => None,
        }
    }

    #[doc(hidden)] pub const fn grab_attached(self) -> bool {
        match self {
            Self::Opening { grab_attached, .. } | Self::Open { grab_attached, .. } => grab_attached,
            Self::Closed | Self::Closing { .. } => false,
        }
    }
}

/// Inputs driving [`step_lifecycle`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Win32PopupEvent {
    /// Hidden `HWND` and GPU surface were created at `physical_rect`.
    BeginOpen {
        physical_rect: PhysicalRect,
        logical_rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
        grab_attached: bool,
    },
    /// First (or subsequent) GPU frame presented cleanly onto the popup surface.
    FramePresented { configure_serial: u32 },
    /// Application requested a live reposition to a newly resolved geometry.
    Reposition {
        physical_rect: PhysicalRect,
        logical_rect: PopupAnchorRect,
        scale_factor: f32,
        token: u32,
        configure_serial: u32,
    },
    /// Popup window DPI or parent scale factor changed while live.
    ScaleChanged {
        physical_rect: PhysicalRect,
        logical_rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
    },
    /// Synchronizes stored physical dimensions when a configure commit presents at a different
    /// physical pixel size than the initial `Opening` rect (e.g. DPI changed before first frame).
    SyncPhysicalSize { width: u32, height: u32 },
    /// Host requested teardown of this popup.
    BeginClose,
    /// GPU surface (and DirectComposition `Handover`) finished dropping.
    SurfaceDropped,
    /// `DestroyWindow` completed for this popup's `HWND`.
    HwndDestroyed,
    /// OS began destroying the `HWND` externally (e.g. owner window destroyed before host cleanup).
    ExternalHwndDestroyed,
}

/// Side effects emitted by [`step_lifecycle`] for the Win32 backend to execute in order.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Win32PopupEffect {
    /// Emit `BackendEvent::Configured` so `PopupHost` steps into `PendingCommit` and renders.
    EmitConfigured { rect: PopupAnchorRect, serial: u32 },
    /// Emit `BackendEvent::Repositioned` before the paired `Configured`.
    EmitRepositioned { token: u32 },
    /// Show the `HWND` without activating or stealing focus (`SW_SHOWNOACTIVATE` + z-order).
    RevealNoActivate,
    /// Move and resize the `HWND` atomically without activating (`SetWindowPos(..., SWP_NOACTIVATE)`).
    MoveResizeNoActivate { rect: PhysicalRect },
    /// Hide the `HWND` immediately (`ShowWindow(hwnd, SW_HIDE)`).
    HideWindow,
    /// Drop the DX12 `wgpu::Surface` and DirectComposition `Handover` strictly before `DestroyWindow`.
    DropGpuSurface,
    /// Destroy the native `HWND` after `DropGpuSurface` has completed.
    DestroyHwnd,
}

/// Advances one Win32 popup's lifecycle state machine.
#[doc(hidden)] pub fn step_lifecycle(
    state: &mut Win32PopupState,
    event: Win32PopupEvent,
) -> Effects<Win32PopupEffect> {
    match (*state, event) {
        (
            Win32PopupState::Closed,
            Win32PopupEvent::BeginOpen {
                physical_rect,
                logical_rect,
                scale_factor,
                configure_serial,
                grab_attached,
            },
        ) => {
            *state = Win32PopupState::Opening {
                physical_rect,
                logical_rect,
                scale_factor: sanitize_scale_factor(scale_factor),
                configure_serial,
                grab_attached,
            };
            Effects::one(Win32PopupEffect::EmitConfigured {
                rect: logical_rect,
                serial: configure_serial,
            })
        }

        (
            Win32PopupState::Opening {
                physical_rect,
                logical_rect,
                scale_factor,
                configure_serial: expected,
                grab_attached,
            },
            Win32PopupEvent::FramePresented { configure_serial },
        ) if configure_serial == expected => {
            *state = Win32PopupState::Open {
                physical_rect,
                logical_rect,
                scale_factor,
                configure_serial,
                grab_attached,
            };
            Effects::one(Win32PopupEffect::RevealNoActivate)
        }

        (
            Win32PopupState::Open { grab_attached, .. },
            Win32PopupEvent::Reposition {
                physical_rect,
                logical_rect,
                scale_factor,
                token,
                configure_serial,
            },
        ) => {
            *state = Win32PopupState::Open {
                physical_rect,
                logical_rect,
                scale_factor: sanitize_scale_factor(scale_factor),
                configure_serial,
                grab_attached,
            };
            let mut out = Effects::two(
                Win32PopupEffect::MoveResizeNoActivate {
                    rect: physical_rect,
                },
                Win32PopupEffect::EmitRepositioned { token },
            );
            out.push(Win32PopupEffect::EmitConfigured {
                rect: logical_rect,
                serial: configure_serial,
            });
            out
        }

        (
            Win32PopupState::Opening { grab_attached, .. },
            Win32PopupEvent::ScaleChanged {
                physical_rect,
                logical_rect,
                scale_factor,
                configure_serial,
            },
        ) => {
            *state = Win32PopupState::Opening {
                physical_rect,
                logical_rect,
                scale_factor: sanitize_scale_factor(scale_factor),
                configure_serial,
                grab_attached,
            };
            Effects::two(
                Win32PopupEffect::MoveResizeNoActivate {
                    rect: physical_rect,
                },
                Win32PopupEffect::EmitConfigured {
                    rect: logical_rect,
                    serial: configure_serial,
                },
            )
        }

        (
            Win32PopupState::Open { grab_attached, .. },
            Win32PopupEvent::ScaleChanged {
                physical_rect,
                logical_rect,
                scale_factor,
                configure_serial,
            },
        ) => {
            *state = Win32PopupState::Open {
                physical_rect,
                logical_rect,
                scale_factor: sanitize_scale_factor(scale_factor),
                configure_serial,
                grab_attached,
            };
            Effects::two(
                Win32PopupEffect::MoveResizeNoActivate {
                    rect: physical_rect,
                },
                Win32PopupEffect::EmitConfigured {
                    rect: logical_rect,
                    serial: configure_serial,
                },
            )
        }

        (
            Win32PopupState::Opening {
                physical_rect,
                logical_rect,
                scale_factor,
                configure_serial,
                grab_attached,
            },
            Win32PopupEvent::SyncPhysicalSize { width, height },
        ) => {
            let next_w = width.max(1);
            let next_h = height.max(1);
            if physical_rect.width == next_w && physical_rect.height == next_h {
                return Effects::none();
            }
            let updated = PhysicalRect::new(physical_rect.x, physical_rect.y, next_w, next_h);
            *state = Win32PopupState::Opening {
                physical_rect: updated,
                logical_rect,
                scale_factor,
                configure_serial,
                grab_attached,
            };
            Effects::one(Win32PopupEffect::MoveResizeNoActivate { rect: updated })
        }

        (
            Win32PopupState::Open {
                physical_rect,
                logical_rect,
                scale_factor,
                configure_serial,
                grab_attached,
            },
            Win32PopupEvent::SyncPhysicalSize { width, height },
        ) => {
            let next_w = width.max(1);
            let next_h = height.max(1);
            if physical_rect.width == next_w && physical_rect.height == next_h {
                return Effects::none();
            }
            let updated = PhysicalRect::new(physical_rect.x, physical_rect.y, next_w, next_h);
            *state = Win32PopupState::Open {
                physical_rect: updated,
                logical_rect,
                scale_factor,
                configure_serial,
                grab_attached,
            };
            Effects::one(Win32PopupEffect::MoveResizeNoActivate { rect: updated })
        }

        (
            Win32PopupState::Opening { .. } | Win32PopupState::Open { .. },
            Win32PopupEvent::BeginClose,
        ) => {
            *state = Win32PopupState::Closing {
                phase: TeardownPhase::AwaitingSurfaceDrop,
            };
            Effects::two(
                Win32PopupEffect::HideWindow,
                Win32PopupEffect::DropGpuSurface,
            )
        }

        (
            Win32PopupState::Opening { .. } | Win32PopupState::Open { .. },
            Win32PopupEvent::ExternalHwndDestroyed,
        ) => {
            *state = Win32PopupState::Closing {
                phase: TeardownPhase::ExternalSurfaceOnly,
            };
            Effects::one(Win32PopupEffect::DropGpuSurface)
        }

        (
            Win32PopupState::Closing {
                phase: TeardownPhase::AwaitingSurfaceDrop,
            },
            Win32PopupEvent::SurfaceDropped,
        ) => {
            *state = Win32PopupState::Closing {
                phase: TeardownPhase::AwaitingHwndDestroy,
            };
            Effects::one(Win32PopupEffect::DestroyHwnd)
        }

        (
            Win32PopupState::Closing {
                phase: TeardownPhase::ExternalSurfaceOnly,
            },
            Win32PopupEvent::SurfaceDropped,
        ) => {
            *state = Win32PopupState::Closed;
            Effects::none()
        }

        (
            Win32PopupState::Closing {
                phase: TeardownPhase::AwaitingSurfaceDrop,
            },
            Win32PopupEvent::ExternalHwndDestroyed,
        ) => {
            *state = Win32PopupState::Closing {
                phase: TeardownPhase::ExternalSurfaceOnly,
            };
            Effects::none()
        }

        (
            Win32PopupState::Closing {
                phase: TeardownPhase::AwaitingHwndDestroy,
            },
            Win32PopupEvent::HwndDestroyed | Win32PopupEvent::ExternalHwndDestroyed,
        ) => {
            *state = Win32PopupState::Closed;
            Effects::none()
        }

        _ => Effects::none(),
    }
}

/// Snapshot of a live Win32 popup used to decide which popups follow a parent-window move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct Win32ParentMoveEntry {
    pub id: PopupId,
    pub parent_popup: Option<PopupId>,
    pub reactive: bool,
}

/// Partition of live Win32 popups after the root parent window moves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct Win32ParentMovePlan {
    /// Reactive popups (whose ancestor chain is also reactive) in creation order so parents are
    /// repositioned before their children.
    pub reposition: Vec<PopupId>,
    /// Non-reactive popups and descendants of dismissed popups in topmost-first dismissal order.
    pub dismiss: Vec<PopupId>,
}

/// Partitions live Win32 popups (supplied in creation order, parents before children) into those
/// that should be repositioned with a moved parent window and those that should be dismissed.
#[doc(hidden)] pub fn plan_win32_parent_move(
    entries_in_creation_order: &[Win32ParentMoveEntry],
) -> Win32ParentMovePlan {
    let mut plan = Win32ParentMovePlan::default();
    for entry in entries_in_creation_order {
        let parent_kept = entry
            .parent_popup
            .is_none_or(|parent_id| plan.reposition.contains(&parent_id));
        if entry.reactive && parent_kept {
            plan.reposition.push(entry.id);
        } else {
            plan.dismiss.push(entry.id);
        }
    }
    plan.dismiss.reverse();
    plan
}

/// Applies a reactive parent-move geometry update to a live (`Opening` or `Open`) Win32 popup.
///
/// Pure screen-coordinate translations at the same DPI emit only
/// [`Win32PopupEffect::MoveResizeNoActivate`] and preserve the current `configure_serial` (so an
/// in-flight initial frame still reveals without a redundant repaint). When the parent-local
/// `logical_rect` changes (for example after flipping, sliding, or resizing against a monitor work
/// area) or `scale_factor` changes (moving across mixed-DPI monitors), `configure_serial` advances
/// to `next_serial` and [`Win32PopupEffect::EmitConfigured`] is emitted as well.
#[doc(hidden)] pub fn step_reactive_move(
    state: &mut Win32PopupState,
    next_phys: PhysicalRect,
    next_logical: PopupAnchorRect,
    next_scale: f32,
    next_serial: u32,
) -> Effects<Win32PopupEffect> {
    match state {
        Win32PopupState::Opening {
            physical_rect,
            logical_rect,
            scale_factor,
            configure_serial,
            ..
        }
        | Win32PopupState::Open {
            physical_rect,
            logical_rect,
            scale_factor,
            configure_serial,
            ..
        } => {
            let sanitized_scale = sanitize_scale_factor(next_scale);
            let phys_changed = *physical_rect != next_phys;
            let logical_changed = *logical_rect != next_logical;
            let scale_changed = (*scale_factor - sanitized_scale).abs() > f32::EPSILON;
            *physical_rect = next_phys;
            *logical_rect = next_logical;
            *scale_factor = sanitized_scale;
            let mut out = Effects::none();
            if phys_changed {
                out.push(Win32PopupEffect::MoveResizeNoActivate { rect: next_phys });
            }
            if logical_changed || scale_changed {
                *configure_serial = next_serial;
                out.push(Win32PopupEffect::EmitConfigured {
                    rect: next_logical,
                    serial: next_serial,
                });
            }
            out
        }
        Win32PopupState::Closed | Win32PopupState::Closing { .. } => Effects::none(),
    }
}

/// Explicit per-popup pointer tracking state for `TrackMouseEvent(TME_LEAVE)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum HoverTrackState {
    #[default]
    Outside,
    Inside,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum HoverTrackEvent {
    Move { x: f32, y: f32 },
    Leave,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum HoverTrackEffect {
    ArmTrackMouseLeave,
    EmitEnter { x: f32, y: f32 },
    EmitMotion { x: f32, y: f32 },
    EmitLeave,
}

/// Transitions per-window `WM_MOUSEMOVE` / `WM_MOUSELEAVE` tracking without raw booleans.
#[doc(hidden)] pub fn step_hover_track(
    state: &mut HoverTrackState,
    event: HoverTrackEvent,
) -> Effects<HoverTrackEffect> {
    match (*state, event) {
        (HoverTrackState::Outside, HoverTrackEvent::Move { x, y }) => {
            *state = HoverTrackState::Inside;
            Effects::two(
                HoverTrackEffect::ArmTrackMouseLeave,
                HoverTrackEffect::EmitEnter { x, y },
            )
        }
        (HoverTrackState::Inside, HoverTrackEvent::Move { x, y }) => {
            Effects::one(HoverTrackEffect::EmitMotion { x, y })
        }
        (HoverTrackState::Inside, HoverTrackEvent::Leave) => {
            *state = HoverTrackState::Outside;
            Effects::one(HoverTrackEffect::EmitLeave)
        }
        (HoverTrackState::Outside, HoverTrackEvent::Leave) => Effects::none(),
    }
}

/// Minimum Windows 11 build exposing `DWMWA_WINDOW_CORNER_PREFERENCE` (33).
#[doc(hidden)] pub const WIN11_CORNER_BUILD: u32 = 22000;

/// Documented Win32 window style / extended-style constants mirrored as plain `u32`s so unit tests
/// run on every OS target.
#[doc(hidden)] pub const STYLE_WS_POPUP: u32 = 0x8000_0000;
#[doc(hidden)] pub const STYLE_WS_CLIPSIBLINGS: u32 = 0x0400_0000;
#[doc(hidden)] pub const STYLE_WS_CLIPCHILDREN: u32 = 0x0200_0000;
#[doc(hidden)] pub const EX_WS_EX_TOPMOST: u32 = 0x0000_0008;
#[doc(hidden)] pub const EX_WS_EX_TRANSPARENT: u32 = 0x0000_0020;
#[doc(hidden)] pub const EX_WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
#[doc(hidden)] pub const EX_WS_EX_LAYERED: u32 = 0x0008_0000;
#[doc(hidden)] pub const EX_WS_EX_NOACTIVATE: u32 = 0x0800_0000;
#[doc(hidden)] pub const EX_WS_EX_NOREDIRECTIONBITMAP: u32 = 0x0020_0000;

/// DWM corner & non-client policy resolved for a Win32 popup `HWND`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PopupDwmChrome {
    /// DirectComposition per-pixel-alpha popup (`WS_EX_NOREDIRECTIONBITMAP`): disable DWM NC
    /// border painting (`DWMNCRP_DISABLED`) so Rune's own rounded corners and shadows composite
    /// cleanly with zero stray 1 px border.
    TransparentDirectComposition,
    /// CPU-rendered per-pixel-alpha layered popup (`WS_EX_LAYERED` +
    /// `UpdateLayeredWindowIndirect`, never `WS_EX_NOREDIRECTIONBITMAP`): disable DWM NC border
    /// painting (`DWMNCRP_DISABLED`) so Rune's own rounded corners and shadows composite cleanly.
    TransparentLayeredCpu,
    /// Opaque `DxgiFromHwnd` fallback on Windows 11 (build >= 22000): keep DWM NC rendering and
    /// request `DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUNDSMALL` (rounded corners + native
    /// shadow).
    OpaqueWin11RoundSmall,
    /// Opaque `DxgiFromHwnd` fallback on Windows 10 (build < 22000): use `CS_DROPSHADOW` class
    /// style without calling Win11-only DWM corner attributes.
    OpaqueWin10DropShadow,
}

impl PopupDwmChrome {
    /// True when this Win32 popup composites per-pixel alpha transparency.
    #[doc(hidden)] pub const fn supports_transparency(self) -> bool {
        matches!(
            self,
            Self::TransparentDirectComposition | Self::TransparentLayeredCpu
        )
    }

    /// Resolves effective logical shadow insets for this chrome policy (`0.0` on opaque fallbacks
    /// so shadow bleed never renders as an opaque dark frame).
    #[doc(hidden)] pub fn effective_shadow_insets(self, requested: f32) -> f32 {
        crate::popup::desktop_geometry::effective_shadow_insets(
            requested,
            self.supports_transparency(),
        )
    }
}

/// Complete Win32 creation styles and DWM chrome policy for a floating popup window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PopupWindowChrome {
    pub style: u32,
    pub ex_style: u32,
    pub dwm: PopupDwmChrome,
    pub disable_transitions: bool,
}

/// Pure OS-version-aware style and DWM chrome resolver for a native Win32 popup `HWND`.
///
/// Guarantees:
/// - Always sets `WS_POPUP | WS_CLIPSIBLINGS | WS_CLIPCHILDREN` (never `WS_VISIBLE`, revealed
///   strictly after first GPU frame present).
/// - Always sets `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` (zero focus/activation steal, never
///   appears on taskbar or Alt-Tab).
/// - Adds `WS_EX_NOREDIRECTIONBITMAP` only when `use_dcomp` is `true` (`DxgiFromVisual`).
/// - Preserves `WS_EX_TOPMOST` only when the parent window itself is topmost.
/// - Adds `WS_EX_TRANSPARENT` when `passive` is `true` (paired with `WM_NCHITTEST =>
///   HTTRANSPARENT` in `popup_wnd_proc` for click-through without `WS_EX_LAYERED`).
#[doc(hidden)] pub const fn resolve_popup_window_chrome(
    windows_build: Option<u32>,
    use_dcomp: bool,
    parent_topmost: bool,
    passive: bool,
) -> PopupWindowChrome {
    let style = STYLE_WS_POPUP | STYLE_WS_CLIPSIBLINGS | STYLE_WS_CLIPCHILDREN;
    let mut ex_style = EX_WS_EX_NOACTIVATE | EX_WS_EX_TOOLWINDOW;
    if use_dcomp {
        ex_style |= EX_WS_EX_NOREDIRECTIONBITMAP;
    }
    if parent_topmost {
        ex_style |= EX_WS_EX_TOPMOST;
    }
    if passive {
        ex_style |= EX_WS_EX_TRANSPARENT;
    }
    let dwm = if use_dcomp {
        PopupDwmChrome::TransparentDirectComposition
    } else if let Some(build) = windows_build
        && build >= WIN11_CORNER_BUILD
    {
        PopupDwmChrome::OpaqueWin11RoundSmall
    } else {
        PopupDwmChrome::OpaqueWin10DropShadow
    };
    PopupWindowChrome {
        style,
        ex_style,
        dwm,
        disable_transitions: true,
    }
}

/// Pure style and DWM chrome resolver for a CPU-rendered (`WS_EX_LAYERED` +
/// `UpdateLayeredWindowIndirect`) native Win32 popup `HWND`.
///
/// Never sets `WS_EX_NOREDIRECTIONBITMAP`, which is incompatible with layered DIB presentation.
#[doc(hidden)] pub const fn resolve_cpu_popup_window_chrome(
    parent_topmost: bool,
    passive: bool,
) -> PopupWindowChrome {
    let style = STYLE_WS_POPUP | STYLE_WS_CLIPSIBLINGS | STYLE_WS_CLIPCHILDREN;
    let mut ex_style = EX_WS_EX_NOACTIVATE | EX_WS_EX_TOOLWINDOW | EX_WS_EX_LAYERED;
    if parent_topmost {
        ex_style |= EX_WS_EX_TOPMOST;
    }
    if passive {
        ex_style |= EX_WS_EX_TRANSPARENT;
    }
    PopupWindowChrome {
        style,
        ex_style,
        dwm: PopupDwmChrome::TransparentLayeredCpu,
        disable_transitions: true,
    }
}
