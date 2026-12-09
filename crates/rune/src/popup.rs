//! Out-of-window anchored popup hosting (`PopupHost`) on top of Rune's existing winit host.
//!
//! Unlike standalone overlays (`OverlaySpec`, each with its own `Runtime` and screen coordinates)
//! or OS-drawn menus (`PopupMenu`), `PopupHost` manages compositor-anchored popup lifecycles for
//! retained element subtrees belonging to a single parent window:
//!
//! - **Single dispatcher invariant:** One event loop, one source of focus, scale, and IME per
//!   parent window. `PopupHost` never spawns a parallel event loop or background reader thread and
//!   never steals a seat grab from outside the host.
//! - **Explicit state machine:** Every popup follows [`PopupState`] driven solely by
//!   [`step`] (`Closed -> PendingConfigure -> Mapped <-> Repositioning -> Dismissing -> Dismissed`).
//!   Nested popup chains cascade dismissal in strict topmost-first order (`xdg_wm_base`
//!   requirement) and return keyboard focus to the parent window only when appropriate.
//! - **Explicit fallback contract:** Non-Wayland platforms (macOS, Windows, X11, iOS, Android, and
//!   web) compile cleanly and return [`PopupOutcome::FallbackInWindow`] with a typed
//!   [`PopupFallbackReason`], allowing callers to degrade directly to in-window rendering until
//!   each OS native backend lands. On Wayland, `xdg_popup` and `xdg_positioner` run on winit's
//!   shared `wl_display` via a watched private event queue (`watch_display_queue`).
//! - **Literal compatibility:** Configuration uses standalone builder types ([`PopupSpec`],
//!   [`PopupPlacement`], [`PopupAnchorRect`]) so existing struct literals (`WindowOptions`,
//!   `OverlaySpec`, `LayerSpec`, `WindowSpec`) stay 100% compatible.

mod host;
mod machine;
mod placement;
mod types;

pub use host::PopupHost;
pub use machine::{PopupEffect, PopupEffects, PopupEvent, PopupState, SerialTracker, SerialValidation, step};
pub use placement::{PopupPlacement, ResolvedPopupPlacement, sanitize_scale_factor};
pub use types::{
    MAX_POPUP_DEPTH, MAX_POPUPS_PER_HOST, PopupAnchorEdge, PopupAnchorRect,
    PopupConstraintAdjustment, PopupDismissReason, PopupFallbackReason, PopupGrabPolicy,
    PopupGravity, PopupHandle, PopupId, PopupInputKind, PopupNotification, PopupOutcome,
    PopupParent, PopupSerial, PopupSpec,
};

#[cfg(test)]
#[path = "popup/popup_tests.rs"]
mod tests;