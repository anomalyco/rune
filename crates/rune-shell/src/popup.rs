//! Out-of-window anchored popup hosting (`PopupHost`) on top of Rune's existing winit host.
//!
//! Unlike standalone overlays (`OverlaySpec`, each with its own `Runtime` and screen coordinates)
//! or OS-drawn menus (`PopupMenu`), `PopupHost` manages compositor-anchored popup lifecycles and
//! Rune-owned GPU surfaces for retained `El` subtrees belonging to a single parent window:
//!
//! - **Single dispatcher invariant:** One event loop, one source of focus, scale, and IME per
//!   parent window. `PopupHost` never spawns a parallel event loop or background reader thread and
//!   never steals a seat grab from outside the host.
//! - **Explicit state machine:** Every popup follows [`PopupState`] driven solely by [`step`]
//!   (`Closed -> PendingConfigure -> PendingCommit -> Mapped <-> Repositioning -> Dismissing ->
//!   Dismissed`), with explicit [`CommitOrigin`], [`RepositionPhase`], and [`DismissPhase`] enums
//!   (no boolean sub-phase flags). A popup only enters [`PopupState::Mapped`] after a rendered GPU
//!   buffer commits. Nested popup chains require a mapped parent, enforce a display-wide topmost
//!   grab stack, cascade dismissal in strict topmost-first order (`xdg_wm_base` requirement), and
//!   return keyboard focus to the parent window only when appropriate.
//! - **Rune-owned Wayland GPU surface & teardown order:** On Linux/BSD Wayland, `PopupHost`
//!   attaches an owned `wgpu::Surface` (sharing the parent window's live `Gpu`, with `wp_viewport` +
//!   `wp_fractional_scale_v1` for fractional scales) strictly before `xdg_popup.grab` and the
//!   initial empty commit, renders retained `El` subtrees on `xdg_surface.configure` and content
//!   updates, never exposes a raw `Copy` `RawWindowHandle`, and strictly drops (or abandons on
//!   dead display) the `wgpu::Surface` before `xdg_popup.destroy` -> `xdg_surface.destroy` ->
//!   `wl_surface.destroy`.
//! - **Rune-owned macOS `NSPanel` + Metal surface:** On macOS, `PopupHost` creates a
//!   borderless non-activating `NSPanel` attached to the parent window via `addChildWindow`,
//!   flips/clamps into the active screen's `visibleFrame`, shares the parent's live Metal `Gpu`
//!   device/queue, and strictly drops the `wgpu::Surface` before `removeChildWindow` /
//!   `orderOut` / `close`.
//! - **Rune-owned Win32 GPU surface & teardown order:** On Windows, `PopupHost` creates an owned,
//!   non-activating borderless `WS_POPUP` window (`WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`, plus
//!   `WS_EX_NOREDIRECTIONBITMAP` under DirectComposition) clamped and flipped against the anchor
//!   monitor's usable work area at per-monitor DPI (`GetDpiForWindow`), shares the parent window's
//!   live `Gpu`, reveals via `SW_SHOWNOACTIVATE` only after the first frame presents, and drops
//!   the DXGI swap chain and DirectComposition `Handover` strictly before `DestroyWindow`.
//! - **Rune-owned X11 `override_redirect` GPU surface:** On Linux/BSD X11 sessions (when the `x11`
//!   feature is enabled), `PopupHost` creates an `override_redirect` ARGB window tagged with
//!   `_NET_WM_WINDOW_TYPE_POPUP_MENU` and `WM_TRANSIENT_FOR`, clamps/flips against the anchor
//!   monitor's RandR + `_NET_WORKAREA` bounds, shares the parent window's live GPU, maps only after
//!   the first frame presents, handles pointer/keyboard grabs, outside-click, `FocusOut`, and
//!   Escape dismissal, and drops the `wgpu::Surface` strictly before `xcb_destroy_window`.
//! - **Honest fallback contract:** Unsupported fractional scales (without `wp_viewporter`),
//!   missing/lost GPU devices, surface-creation failures, and platforms without a native backend
//!   (iOS, Android, and web) return [`PopupOutcome::FallbackInWindow`] with a typed
//!   [`PopupFallbackReason`] so Rune never leaves an invisible unbuffered popup mapped or holding
//!   a seat grab.
//! - **Standalone builder API:** Configuration uses dedicated builder types ([`PopupSpec`],
//!   [`PopupPlacement`], [`PopupAnchorRect`]) without adding fields to existing window or overlay
//!   descriptor structs (`LayerSpec`, `WindowSpec`, `WindowOptions`, `OverlaySpec`).

#[doc(hidden)] pub mod actions;
#[cfg(any(
    target_os = "windows",
    all(unix, not(target_os = "ios"), not(target_os = "android"))
))]
#[doc(hidden)] pub mod cpu_surface;
#[cfg(any(test, feature = "test-hooks", target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
#[doc(hidden)] pub mod desktop_geometry;
#[cfg(any(
    target_os = "windows",
    all(unix, not(target_os = "ios"), not(target_os = "android"))
))]
#[doc(hidden)] pub mod gpu_surface;
#[doc(hidden)] pub mod host;
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub mod mac_keyboard;
#[doc(hidden)] pub mod machine;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub mod macos;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "macos")))]
#[path = "popup/macos"]
#[doc(hidden)] pub mod macos {
    #[doc(hidden)] pub mod geometry;
    #[doc(hidden)] pub mod lifecycle;
}
#[doc(hidden)] pub mod placement;
#[doc(hidden)] pub mod retry;
#[doc(hidden)] pub mod types;
#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)] pub mod wayland;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod win32;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[path = "popup/win32"]
#[doc(hidden)] pub mod win32 {
    #[doc(hidden)] pub mod geometry;
    #[doc(hidden)] pub mod machine;
}
#[cfg(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
#[doc(hidden)] pub mod x11;

pub use actions::{MAX_ACTIONS_PER_HOST, PopupAction, PopupActionSender, PopupContext};
pub use host::PopupHost;
pub use host::simulated::PopupScene;
#[cfg(any(
    target_os = "windows",
    all(unix, not(target_os = "ios"), not(target_os = "android"))
))]
#[doc(hidden)] pub use host::PresentOutcome;
#[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
#[doc(hidden)] pub use host::{BackendEvent, BackendKeyEvent, BackendOpenRequest, PopupBackend};
pub use machine::{
    CommitOrigin, DismissPhase, PopupEffect, PopupEffects, PopupEvent, PopupState,
    PriorCommitOrigin, PriorReposition, RepositionPhase, SerialTracker, SerialValidation, step,
};
pub use placement::{PopupPlacement, ResolvedPopupPlacement, sanitize_scale_factor};
pub use retry::{
    FrameRetryState, INITIAL_FRAME_RETRY_SECS, MAX_FRAME_RETRY_ATTEMPTS, MAX_FRAME_RETRY_SECS,
};
#[cfg(any(
    test, feature = "test-hooks",
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
))]
#[doc(hidden)] pub use types::AxisSide;
#[cfg(any(
    test, feature = "test-hooks",
    target_os = "windows",
    all(unix, not(target_os = "ios"), not(target_os = "android"))
))]
#[doc(hidden)] pub use types::sanitize_shadow_insets;
pub use types::{
    MAX_NOTIFICATIONS_PER_HOST, MAX_POPUP_DEPTH, MAX_POPUP_SHADOW_INSETS, MAX_POPUPS_PER_HOST,
    PopupAnchorEdge,
    PopupAnchorRect, PopupConstraintAdjustment, PopupDismissReason, PopupFallbackReason,
    PopupGrabPolicy, PopupGravity, PopupHandle, PopupId, PopupInputKind, PopupNotification,
    PopupOutcome, PopupParent, PopupSerial, PopupSpec,
};


#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use crate::platform::macos::panel_reattach_count as macos_panel_reattach_count;
