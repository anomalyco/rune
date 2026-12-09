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
//!   [`step`] (`Closed -> PendingConfigure -> Mapped <-> Repositioning -> Dismissing -> Dismissed`),
//!   with explicit [`RepositionPhase`] and [`DismissPhase`] enums (no boolean sub-phase flags).
//!   Nested popup chains require a mapped parent, enforce a display-wide topmost grab stack,
//!   cascade dismissal in strict topmost-first order (`xdg_wm_base` requirement), and return
//!   keyboard focus to the parent window only when appropriate.
//! - **Honest fallback contract:** Non-Wayland platforms (macOS, Windows, X11, iOS, Android, and
//!   web) compile cleanly and return [`PopupOutcome::FallbackInWindow`] with a typed
//!   [`PopupFallbackReason`]. In Phase 1, the internal Wayland `xdg_popup` + `xdg_positioner`
//!   wire layer is implemented and verified against mock compositors, while public
//!   [`PopupHost::open`] on Wayland returns
//!   [`PopupFallbackReason::NoSurfaceRenderer`] until Phase 1b attaches a real GPU surface buffer
//!   (with `wp_viewport` destination sizing for fractional scales) and destroys that GPU surface
//!   strictly before `xdg_popup.destroy()`. Rune never leaves an invisible unbuffered popup mapped
//!   or holding a seat grab.
//! - **Literal compatibility:** Configuration uses standalone builder types ([`PopupSpec`],
//!   [`PopupPlacement`], [`PopupAnchorRect`]) so existing struct literals (`WindowOptions`,
//!   `OverlaySpec`, `LayerSpec`, `WindowSpec`) stay 100% compatible.

mod host;
mod machine;
mod placement;
mod types;

pub use host::PopupHost;
pub use machine::{
    DismissPhase, PopupEffect, PopupEffects, PopupEvent, PopupState, RepositionPhase,
    SerialTracker, SerialValidation, step,
};
pub use placement::{PopupPlacement, ResolvedPopupPlacement, sanitize_scale_factor};
pub use types::{
    MAX_NOTIFICATIONS_PER_HOST, MAX_POPUP_DEPTH, MAX_POPUPS_PER_HOST, PopupAnchorEdge,
    PopupAnchorRect, PopupConstraintAdjustment, PopupDismissReason, PopupFallbackReason,
    PopupGrabPolicy, PopupGravity, PopupHandle, PopupId, PopupInputKind, PopupNotification,
    PopupOutcome, PopupParent, PopupSerial, PopupSpec,
};

#[cfg(test)]
#[path = "popup/popup_tests.rs"]
mod tests;