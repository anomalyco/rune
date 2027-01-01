//! Platform backend trait and implementations for [`super::PopupHost`].

use std::rc::Rc;

use crate::input::host_events::WheelInput;
use crate::runtime::RuntimeCore;
use crate::{
    KeyEvent, KeyModifierState, Modifier, Mods, PhysicalKeyCode, PointerButton, TouchPhase,
    WindowHandle,
};

use super::super::placement::PopupPlacement;
use super::super::types::{PopupAnchorRect, PopupFallbackReason, PopupId, PopupInputKind};

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
#[doc(hidden)] pub mod wayland;
#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
#[doc(hidden)] pub use wayland::WaylandBackend;

/// Explicit result of attempting to render and present a popup GPU frame.
///
/// `wl_surface.frame`-gated deferrals wake automatically when `wl_callback.done` arrives
/// (`BackendEvent::FrameReady`). Acquire-miss deferrals (`Timeout` / `Occluded` before any frame
/// callback is requested) remain pending (`PopupHost::has_pending_frames() == true`) so the host
/// poll loop retries them on the next turn or timer wake without spinning while idle.
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        target_os = "windows",
        all(unix, not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PresentOutcome {
    /// Frame was rendered, submitted, and presented (committing any paired `ack_configure`).
    Presented,
    /// Presentation was transiently deferred by a swapchain acquire miss (`Timeout`, `Occluded`,
    /// or post-reconfigure `Outdated`/`Lost` on a live GPU) before any `wl_surface.frame`
    /// callback was armed. Callers should retry via `PopupHost::next_retry_deadline` /
    /// `PopupHost::schedule_retry_wake`.
    Deferred,
    /// Presentation was deferred because a `wl_surface.frame` callback is already in flight.
    /// Wakes automatically when `wl_callback.done` emits [`BackendEvent::FrameReady`]; no timer
    /// retry is needed while waiting.
    #[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(dead_code))]
    DeferredForFrameCallback,
}

impl PresentOutcome {
    #[doc(hidden)] pub const fn is_deferred(self) -> bool {
        matches!(self, Self::Deferred | Self::DeferredForFrameCallback)
    }
}

/// Internal backend events surfaced from platform queues to [`super::PopupHost::poll_events`].
#[cfg_attr(
    not(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )),
    allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum BackendEvent {
    Configured {
        id: PopupId,
        serial: u32,
        rect: PopupAnchorRect,
    },
    Repositioned {
        id: PopupId,
        token: u32,
    },
    PopupDone {
        id: PopupId,
    },
    FrameReady {
        id: PopupId,
    },
    PreferredScale {
        id: PopupId,
        scale_factor: f32,
    },
    PreferredFractionalScale {
        id: PopupId,
        scale_factor: f32,
    },
    PointerEnter {
        id: PopupId,
        x: f32,
        y: f32,
    },
    PointerMotion {
        id: PopupId,
        x: f32,
        y: f32,
    },
    PointerLeave {
        id: PopupId,
    },
    PointerCancel {
        id: PopupId,
    },
    PointerButton {
        id: PopupId,
        seat: u32,
        serial: u32,
        button: PointerButton,
        pressed: bool,
        x: f32,
        y: f32,
    },
    PointerWheel {
        id: PopupId,
        x: f32,
        y: f32,
        wheel: WheelInput,
    },
    Touch {
        id: PopupId,
        touch_id: u64,
        seat: u32,
        serial: u32,
        phase: TouchPhase,
        x: f32,
        y: f32,
    },
    OutsidePointerPress,
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
    ParentMoved,
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
    ParentMovedPopup {
        id: PopupId,
    },
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
    ParentMinimized,
    #[cfg_attr(
        not(any(test, feature = "test-hooks", target_os = "windows", target_os = "macos", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))),
        allow(dead_code)
    )]
    ParentDeactivated,
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
    ParentClosed,
    KeyboardFocus {
        id: PopupId,
        focused: bool,
    },
    KeyboardModifiers {
        id: PopupId,
        mods: Mods,
        modifier_state: KeyModifierState,
    },
    KeyboardKey(Box<BackendKeyEvent>),
    /// Native external file or text drag step routed to popup `id`. Boxed to keep `BackendEvent`
    /// within its 56-byte size lock.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    FileDrop {
        id: PopupId,
        step: Box<crate::window::FileStep>,
    },
    SeatRemoved {
        seat: u32,
    },
    DisplayLost,
}

/// Incoming external drag payload classes requested by a mapped, non-passive popup's live tree.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct PopupDropInterest {
    pub files: bool,
    pub text: bool,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl PopupDropInterest {
    #[doc(hidden)] pub const fn is_empty(self) -> bool {
        !self.files && !self.text
    }
}

/// Boxed payload for [`BackendEvent::KeyboardKey`] so high-rate pointer and frame events in popup
/// backend queues stay `<= 56 B`.
#[cfg_attr(
    not(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )),
    allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct BackendKeyEvent {
    pub id: PopupId,
    pub seat: u32,
    pub serial: u32,
    pub physical: Option<PhysicalKeyCode>,
    pub logical: Option<KeyEvent>,
    pub text: Option<String>,
    pub consumed_mods: Mods,
    pub logical_modifier: Option<Modifier>,
    pub mods: Mods,
    pub modifier_state: KeyModifierState,
    pub pressed: bool,
    pub repeat: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<BackendEvent>() <= 56);

/// Request handed to a [`PopupBackend`] when opening a popup.
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        target_os = "windows",
        all(unix, not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[doc(hidden)] pub struct BackendOpenRequest<'a> {
    pub id: PopupId,
    pub parent_popup: Option<PopupId>,
    pub placement: &'a PopupPlacement,
    pub scale_factor: f32,
    pub grab: Option<(u32, u32)>,
    #[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(dead_code))]
    pub grab_required: bool,
    pub passive: bool,
    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))),
        allow(dead_code)
    )]
    pub dismiss_on_escape: bool,
    #[cfg_attr(
        not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")),
        allow(dead_code)
    )]
    pub dismiss_on_outside_click: bool,
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
    pub native_shadow: bool,
    pub shadow_insets: f32,
}

/// Host-side platform abstraction for native anchored popup surfaces.
#[doc(hidden)] pub trait PopupBackend {
    fn is_supported(&self, parent: Option<&WindowHandle>, scale_factor: f32) -> bool;
    /// True when this backend requires a retained [`RuntimeCore`] on every frame commit even if
    /// the caller has not yet attached custom `El` content.
    fn needs_runtime(&self) -> bool;
    fn attach_parent(&mut self, parent: &WindowHandle);
    /// Binds an overlay (such as a Wayland `zwlr_layer_surface_v1`) as the popup parent.
    fn attach_overlay(&mut self, _overlay: std::sync::Arc<rune_host::overlay::SharedCore>) {}
    /// Immediately releases any held parent-window serial listener guard (for example on parent
    /// close) instead of retaining it until rebind or host drop.
    fn release_serial_guard(&mut self);
    fn set_waker(&mut self, parent: Option<&WindowHandle>, waker: Option<Rc<dyn Fn()>>);
    /// Non-allocating peek of the currently tracked press serial (must not trigger a roundtrip).
    fn peek_input_serial(
        &self,
        parent: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)>;
    /// Lazily ensures serial capture is active for `parent` and returns the latest press serial.
    fn latest_input_serial(
        &mut self,
        parent: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)>;
    fn open(
        &mut self,
        parent: Option<&WindowHandle>,
        req: BackendOpenRequest<'_>,
    ) -> Result<bool, PopupFallbackReason>;
    /// Atomically acknowledges `serial`, applies `set_window_geometry`, configures the GPU
    /// surface to `(rect.size * scale_factor)`, renders `rt`, and commits the buffer.
    fn commit_configured(
        &mut self,
        id: PopupId,
        serial: u32,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason>;
    /// Re-renders and commits a buffer for an already-mapped popup without a new configure serial.
    fn present_frame(
        &mut self,
        id: PopupId,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason>;
    fn reposition(
        &mut self,
        parent: Option<&WindowHandle>,
        id: PopupId,
        placement: &PopupPlacement,
        scale_factor: f32,
        token: u32,
    ) -> Result<(), PopupFallbackReason>;
    fn set_buffer_scale(
        &mut self,
        id: PopupId,
        scale_factor: f32,
    ) -> Result<(), PopupFallbackReason>;
    /// True when the compositor owns explicit popup grabs and dismisses them via
    /// [`BackendEvent::PopupDone`] (such as Wayland `xdg_popup.grab`), so a parent-window
    /// focus-loss event while a grabbing popup is open may simply be focus moving into the popup
    /// before its own `KeyboardFocus(true)` arrives.
    fn compositor_manages_grab_dismiss(&self) -> bool {
        false
    }
    /// True when the backend currently has an in-flight `wl_surface.frame` callback for `id`
    /// (so `wl_callback.done` will wake the host automatically when the next frame can present).
    fn is_frame_pending(&self, _id: PopupId) -> bool {
        false
    }
    /// True when the native surface backing `id` supports per-pixel alpha transparency
    /// (macOS `NSPanel`, Wayland `wl_surface`, Win32 DirectComposition, X11 32-bit ARGB visual),
    /// or `false` when running on an opaque WSI fallback.
    fn supports_transparency(&self, _id: PopupId) -> bool {
        false
    }
    /// Effective symmetric logical shadow bleed (in points) applied to `id`'s backing surface
    /// (`0.0` when `shadow_insets == 0.0` or when an opaque WSI fallback clamped insets to zero).
    fn effective_shadow_insets(&self, _id: PopupId) -> f32 {
        0.0
    }
    /// Creates an OS accessibility adapter for mapped popup `id`, waking the parent host with
    /// `wake`. Callers must drop the returned adapter strictly before [`Self::destroy`].
    fn create_a11y_adapter(
        &mut self,
        _id: PopupId,
        _wake: crate::Waker,
    ) -> Option<crate::a11y_host::Adapter> {
        None
    }
    /// Registers, updates, or unregisters the native external drop target for mapped popup `id`.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn set_drop_interest(
        &mut self,
        _id: PopupId,
        _interest: PopupDropInterest,
        _wake: Option<crate::Waker>,
    ) {
    }
    /// Publishes the popup runtime's latest hovered [`DropFeedback`](crate::el::DropFeedback) to
    /// the native drop target for `id`.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn set_drop_feedback(&mut self, _id: PopupId, _feedback: Option<&crate::el::DropFeedback>) {}
    /// Resolves or cancels a pending `Ask` drop on popup `id` (`Tx::finish_drop`).
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn finish_drop(
        &mut self,
        _id: PopupId,
        _action: Option<rune_transfer::drag_out::DragOperation>,
    ) {
    }
    fn destroy(&mut self, id: PopupId);
    fn drain_events(&mut self) -> Vec<BackendEvent>;
    fn shutdown(&mut self);
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub type MacBackend = crate::popup::macos::MacPopupBackend;

#[cfg(target_os = "windows")]
#[doc(hidden)] pub type Win32Backend = crate::popup::win32::Win32PopupBackend;

#[cfg(not(any(
    target_os = "windows",
    all(unix, not(target_os = "ios"), not(target_os = "android"))
)))]
#[doc(hidden)] pub struct UnsupportedBackend;

#[cfg(not(any(
    target_os = "windows",
    all(unix, not(target_os = "ios"), not(target_os = "android"))
)))]
impl PopupBackend for UnsupportedBackend {
    fn is_supported(&self, _: Option<&WindowHandle>, _: f32) -> bool {
        false
    }
    fn needs_runtime(&self) -> bool {
        false
    }
    fn attach_parent(&mut self, _: &WindowHandle) {}
    fn release_serial_guard(&mut self) {}
    fn set_waker(&mut self, _: Option<&WindowHandle>, _: Option<Rc<dyn Fn()>>) {}
    fn peek_input_serial(&self, _: Option<&WindowHandle>) -> Option<(u32, u32, PopupInputKind)> {
        None
    }
    fn latest_input_serial(
        &mut self,
        _: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        None
    }
    fn open(
        &mut self,
        _: Option<&WindowHandle>,
        _: BackendOpenRequest<'_>,
    ) -> Result<bool, PopupFallbackReason> {
        Err(PopupFallbackReason::UnsupportedPlatform)
    }
    fn commit_configured(
        &mut self,
        _: PopupId,
        _: u32,
        _: PopupAnchorRect,
        _: f32,
        _: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        Err(PopupFallbackReason::UnsupportedPlatform)
    }
    fn present_frame(
        &mut self,
        _: PopupId,
        _: PopupAnchorRect,
        _: f32,
        _: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        Err(PopupFallbackReason::UnsupportedPlatform)
    }
    fn reposition(
        &mut self,
        _: Option<&WindowHandle>,
        _: PopupId,
        _: &PopupPlacement,
        _: f32,
        _: u32,
    ) -> Result<(), PopupFallbackReason> {
        Err(PopupFallbackReason::UnsupportedPlatform)
    }
    fn set_buffer_scale(&mut self, _: PopupId, _: f32) -> Result<(), PopupFallbackReason> {
        Ok(())
    }
    fn destroy(&mut self, _: PopupId) {}
    fn drain_events(&mut self) -> Vec<BackendEvent> {
        Vec::new()
    }
    fn shutdown(&mut self) {}
}

#[doc(hidden)] pub enum HostBackend {
    #[cfg(target_os = "macos")]
    Mac(MacBackend),
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    Unix(super::unix::UnixDesktopBackend),
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), not(feature = "x11")))]
    Wayland(WaylandBackend),
    #[cfg(target_os = "windows")]
    Win32(Win32Backend),
    #[cfg(not(any(
        target_os = "windows",
        all(unix, not(target_os = "ios"), not(target_os = "android"))
    )))]
    Unsupported(UnsupportedBackend),
    Simulated(Box<super::simulated::SimulatedBackend>),
    #[cfg(any(test, feature = "test-hooks"))]
    Mock(Box<dyn PopupBackend>),
}

impl HostBackend {
    #[doc(hidden)] pub fn native(host_id: u64) -> Self {
        let _ = host_id;
        #[cfg(target_os = "macos")]
        { Self::Mac(MacBackend::new(host_id)) }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        { Self::Unix(super::unix::UnixDesktopBackend::new(host_id)) }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), not(feature = "x11")))]
        { Self::Wayland(WaylandBackend::new(host_id)) }
        #[cfg(target_os = "windows")]
        { Self::Win32(Win32Backend::new()) }
        #[cfg(not(any(
            target_os = "windows",
            all(unix, not(target_os = "ios"), not(target_os = "android"))
        )))]
        { Self::Unsupported(UnsupportedBackend) }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) const fn is_native(&self) -> bool {
        match self {
            Self::Simulated(_) => false,
            #[cfg(any(test, feature = "test-hooks"))]
            Self::Mock(_) => false,
            _ => true,
        }
    }

    #[doc(hidden)] pub fn as_ref(&self) -> &dyn PopupBackend {
        match self {
            #[cfg(target_os = "macos")]
            Self::Mac(b) => b,
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            Self::Unix(b) => b,
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), not(feature = "x11")))]
            Self::Wayland(b) => b,
            #[cfg(target_os = "windows")]
            Self::Win32(b) => b,
            #[cfg(not(any(
                target_os = "windows",
                all(unix, not(target_os = "ios"), not(target_os = "android"))
            )))]
            Self::Unsupported(b) => b,
            Self::Simulated(b) => &**b,
            #[cfg(any(test, feature = "test-hooks"))]
            Self::Mock(b) => &**b,
        }
    }

    #[doc(hidden)] pub fn as_mut(&mut self) -> &mut dyn PopupBackend {
        match self {
            #[cfg(target_os = "macos")]
            Self::Mac(b) => b,
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            Self::Unix(b) => b,
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), not(feature = "x11")))]
            Self::Wayland(b) => b,
            #[cfg(target_os = "windows")]
            Self::Win32(b) => b,
            #[cfg(not(any(
                target_os = "windows",
                all(unix, not(target_os = "ios"), not(target_os = "android"))
            )))]
            Self::Unsupported(b) => b,
            Self::Simulated(b) => &mut **b,
            #[cfg(any(test, feature = "test-hooks"))]
            Self::Mock(b) => &mut **b,
        }
    }
}
