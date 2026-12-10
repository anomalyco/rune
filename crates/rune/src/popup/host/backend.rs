//! Platform backend trait and implementations for [`super::PopupHost`].

use std::rc::Rc;

use crate::input::host_events::WheelInput;
use crate::runtime::RuntimeCore;
use crate::{
    KeyEvent, KeyModifierState, Modifier, Mods, PhysicalKeyCode, PointerButton, WindowHandle,
};

use super::super::placement::PopupPlacement;
use super::super::types::{PopupAnchorRect, PopupFallbackReason, PopupId, PopupInputKind};

/// Explicit result of attempting to render and present a popup GPU frame.
///
/// `wl_surface.frame`-gated deferrals wake automatically when `wl_callback.done` arrives
/// (`BackendEvent::FrameReady`). Acquire-miss deferrals (`Timeout` / `Occluded` before any frame
/// callback is requested) remain pending (`PopupHost::has_pending_frames() == true`) so the host
/// poll loop retries them on the next turn or timer wake without spinning while idle.
#[cfg_attr(
    not(any(
        test,
        target_os = "windows",
        all(unix, not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresentOutcome {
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
    pub(crate) const fn is_deferred(self) -> bool {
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
pub(crate) enum BackendEvent {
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
    OutsidePointerPress,
    #[cfg_attr(not(any(test, target_os = "windows", x11)), allow(dead_code))]
    ParentMoved,
    #[cfg_attr(not(any(test, target_os = "windows", x11)), allow(dead_code))]
    ParentMinimized,
    #[cfg_attr(
        not(any(test, target_os = "windows", target_os = "macos", x11)),
        allow(dead_code)
    )]
    ParentDeactivated,
    #[cfg_attr(not(any(test, target_os = "windows", x11)), allow(dead_code))]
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
    SeatRemoved {
        seat: u32,
    },
    DisplayLost,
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
pub(crate) struct BackendKeyEvent {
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
        test,
        target_os = "windows",
        all(unix, not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(dead_code)
)]
pub(crate) struct BackendOpenRequest<'a> {
    pub id: PopupId,
    pub parent_popup: Option<PopupId>,
    pub placement: &'a PopupPlacement,
    pub scale_factor: f32,
    pub grab: Option<(u32, u32)>,
    #[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(dead_code))]
    pub grab_required: bool,
    pub passive: bool,
    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", x11)),
        allow(dead_code)
    )]
    pub dismiss_on_escape: bool,
}

/// Host-side platform abstraction for native anchored popup surfaces.
pub(crate) trait PopupBackend {
    fn is_supported(&self, parent: Option<&WindowHandle>, scale_factor: f32) -> bool;
    /// True when this backend requires a retained [`RuntimeCore`] on every frame commit even if
    /// the caller has not yet attached custom `El` content.
    fn needs_runtime(&self) -> bool;
    fn attach_parent(&mut self, parent: &WindowHandle);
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
    fn destroy(&mut self, id: PopupId);
    fn drain_events(&mut self) -> Vec<BackendEvent>;
    fn shutdown(&mut self);
}

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
pub(super) struct WaylandBackend {
    host_id: u64,
    display_ptr: Option<usize>,
    serial_surface: Option<(usize, u32)>,
    serial_guard: Option<crate::platform::wayland::serial::wire::SerialGuard>,
    custom_waker: Option<Rc<dyn Fn()>>,
}

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
impl WaylandBackend {
    pub(super) fn new(host_id: u64) -> Self {
        Self {
            host_id,
            display_ptr: None,
            serial_surface: None,
            serial_guard: None,
            custom_waker: None,
        }
    }

    fn key(&self, id: PopupId) -> crate::platform::wayland::popup::wire::WirePopupKey {
        crate::platform::wayland::popup::wire::WirePopupKey {
            host_id: self.host_id,
            popup_id: id,
        }
    }

    fn effective_waker(&self, parent: Option<&WindowHandle>) -> Option<Rc<dyn Fn()>> {
        if let Some(w) = &self.custom_waker {
            return Some(Rc::clone(w));
        }
        let handle = parent?.clone();
        let waker: Rc<dyn Fn()> = Rc::new(move || handle.wake_app());
        Some(waker)
    }

    fn ensure_serial_guard(&mut self, window: &winit::window::Window) {
        let Some(ids) = crate::platform::wayland::popup::wire::window_wayland_ids(window) else {
            self.release_serial_guard();
            return;
        };
        if self.serial_surface == Some(ids) && self.serial_guard.is_some() {
            return;
        }
        self.release_serial_guard();
        if let Some(guard) = crate::platform::wayland::popup::wire::attach_serial_guard(window) {
            self.serial_guard = Some(guard);
            self.serial_surface = Some(ids);
        }
    }
}

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
impl PopupBackend for WaylandBackend {
    fn is_supported(&self, parent: Option<&WindowHandle>, scale_factor: f32) -> bool {
        let Some(window) = parent.and_then(WindowHandle::native_window) else {
            return false;
        };
        let Ok(display_ptr) = crate::platform::wayland::popup::wire::check_wayland_window(&window)
        else {
            return false;
        };
        crate::platform::wayland::popup::wire::is_surface_renderer_ready(display_ptr, scale_factor)
    }

    fn needs_runtime(&self) -> bool {
        true
    }

    fn attach_parent(&mut self, parent: &WindowHandle) {
        // Always release any prior window's serial guard on rebind; attach lazily only when a
        // grabbing popup is opened so idle windows never pay a blocking `wl_seat` roundtrip.
        self.release_serial_guard();
        let next_display = parent
            .native_window()
            .and_then(|w| crate::platform::wayland::popup::wire::window_wayland_ids(&w))
            .map(|(ptr, _)| ptr);
        if let Some(old_ptr) = self.display_ptr
            && Some(old_ptr) != next_display
        {
            crate::platform::wayland::popup::wire::forget_host(old_ptr, self.host_id);
            self.display_ptr = None;
        }
        if let Some(ptr) = next_display {
            self.display_ptr = Some(ptr);
            let waker = self.effective_waker(Some(parent));
            crate::platform::wayland::popup::wire::set_host_waker(ptr, self.host_id, waker);
        }
    }

    fn release_serial_guard(&mut self) {
        self.serial_guard = None;
        self.serial_surface = None;
    }

    fn set_waker(&mut self, parent: Option<&WindowHandle>, waker: Option<Rc<dyn Fn()>>) {
        self.custom_waker = waker;
        if let Some(ptr) = self.display_ptr {
            let effective = self.effective_waker(parent);
            crate::platform::wayland::popup::wire::set_host_waker(ptr, self.host_id, effective);
        }
    }

    fn peek_input_serial(
        &self,
        parent: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        if !crate::platform::wayland::popup::wire::has_serial_listeners() {
            return None;
        }
        let window = parent?.native_window()?;
        crate::platform::wayland::popup::wire::latest_window_press_serial(&window)
    }

    fn latest_input_serial(
        &mut self,
        parent: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        let window = parent?.native_window()?;
        if crate::platform::wayland::popup::wire::check_wayland_window(&window).is_err() {
            return None;
        }
        self.ensure_serial_guard(&window);
        crate::platform::wayland::popup::wire::latest_window_press_serial(&window)
    }

    fn open(
        &mut self,
        parent: Option<&WindowHandle>,
        req: BackendOpenRequest<'_>,
    ) -> Result<bool, PopupFallbackReason> {
        let handle = parent.ok_or(PopupFallbackReason::ParentNotAvailable)?;
        let window = handle
            .native_window()
            .ok_or(PopupFallbackReason::ParentNotAvailable)?;
        let display_ptr = crate::platform::wayland::popup::wire::check_wayland_window(&window)?;
        if req.grab.is_some() {
            self.ensure_serial_guard(&window);
        }
        let waker = self.effective_waker(Some(handle));
        crate::platform::wayland::popup::wire::set_host_waker(display_ptr, self.host_id, waker);
        let grab =
            req.grab.map(
                |(seat, serial)| crate::platform::wayland::popup::wire::WireGrabRequest {
                    seat,
                    serial,
                    required: req.grab_required,
                },
            );
        let opened = crate::platform::wayland::popup::wire::open_for_window(
            self.key(req.id),
            &window,
            req.parent_popup,
            req.placement,
            req.scale_factor,
            grab,
            req.passive,
        )?;
        self.display_ptr = Some(opened.display_ptr);
        Ok(opened.grab_attached)
    }

    fn commit_configured(
        &mut self,
        id: PopupId,
        serial: u32,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let ptr = self.display_ptr.ok_or(PopupFallbackReason::BackendError)?;
        let rt = rt.ok_or(PopupFallbackReason::NoSurfaceRenderer)?;
        crate::platform::wayland::popup::wire::commit_configured(
            ptr,
            self.key(id),
            serial,
            rect.width(),
            rect.height(),
            scale_factor,
            rt,
        )
    }

    fn present_frame(
        &mut self,
        id: PopupId,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let ptr = self.display_ptr.ok_or(PopupFallbackReason::BackendError)?;
        let rt = rt.ok_or(PopupFallbackReason::NoSurfaceRenderer)?;
        crate::platform::wayland::popup::wire::present_frame(
            ptr,
            self.key(id),
            rect.width(),
            rect.height(),
            scale_factor,
            rt,
        )
    }

    fn reposition(
        &mut self,
        parent: Option<&WindowHandle>,
        id: PopupId,
        placement: &PopupPlacement,
        scale_factor: f32,
        token: u32,
    ) -> Result<(), PopupFallbackReason> {
        let ptr = self.display_ptr.ok_or(PopupFallbackReason::BackendError)?;
        let geom = parent
            .and_then(WindowHandle::native_window)
            .and_then(|w| crate::platform::wayland::popup::wire::parent_window_geometry(&w));
        crate::platform::wayland::popup::wire::reposition(
            ptr,
            self.key(id),
            placement,
            scale_factor,
            token,
            geom,
        )
    }

    fn set_buffer_scale(
        &mut self,
        id: PopupId,
        scale_factor: f32,
    ) -> Result<(), PopupFallbackReason> {
        let Some(ptr) = self.display_ptr else {
            return Ok(());
        };
        crate::platform::wayland::popup::wire::set_buffer_scale(ptr, self.key(id), scale_factor)
    }

    fn destroy(&mut self, id: PopupId) {
        if let Some(ptr) = self.display_ptr {
            crate::platform::wayland::popup::wire::destroy_popup(ptr, self.key(id));
        }
    }

    fn drain_events(&mut self) -> Vec<BackendEvent> {
        let Some(ptr) = self.display_ptr else {
            return Vec::new();
        };
        use crate::platform::wayland::popup::wire::{WireKeyEvent, WirePopupEvent};
        crate::platform::wayland::popup::wire::drain_events(ptr, self.host_id)
            .into_iter()
            .map(|ev| match ev {
                WirePopupEvent::Configured {
                    id,
                    serial,
                    x,
                    y,
                    width,
                    height,
                } => BackendEvent::Configured {
                    id,
                    serial,
                    rect: PopupAnchorRect::new(x as f32, y as f32, width as f32, height as f32),
                },
                WirePopupEvent::Repositioned { id, token } => {
                    BackendEvent::Repositioned { id, token }
                }
                WirePopupEvent::PopupDone { id } => BackendEvent::PopupDone { id },
                WirePopupEvent::FrameReady { id } => BackendEvent::FrameReady { id },
                WirePopupEvent::PreferredScale { id, scale_factor } => {
                    BackendEvent::PreferredScale { id, scale_factor }
                }
                WirePopupEvent::PreferredFractionalScale { id, scale_factor } => {
                    BackendEvent::PreferredFractionalScale { id, scale_factor }
                }
                WirePopupEvent::PointerEnter { id, x, y } => {
                    BackendEvent::PointerEnter { id, x, y }
                }
                WirePopupEvent::PointerMotion { id, x, y } => {
                    BackendEvent::PointerMotion { id, x, y }
                }
                WirePopupEvent::PointerLeave { id } => BackendEvent::PointerLeave { id },
                WirePopupEvent::PointerButton {
                    id,
                    seat,
                    serial,
                    button,
                    pressed,
                    x,
                    y,
                } => BackendEvent::PointerButton {
                    id,
                    seat,
                    serial,
                    button,
                    pressed,
                    x,
                    y,
                },
                WirePopupEvent::PointerWheel { id, x, y, wheel } => {
                    BackendEvent::PointerWheel { id, x, y, wheel }
                }
                WirePopupEvent::OutsidePointerPress => BackendEvent::OutsidePointerPress,
                WirePopupEvent::KeyboardFocus { id, focused } => {
                    BackendEvent::KeyboardFocus { id, focused }
                }
                WirePopupEvent::KeyboardModifiers {
                    id,
                    mods,
                    modifier_state,
                } => BackendEvent::KeyboardModifiers {
                    id,
                    mods,
                    modifier_state,
                },
                WirePopupEvent::KeyboardKey(key) => {
                    let WireKeyEvent {
                        id,
                        seat,
                        serial,
                        physical,
                        logical,
                        text,
                        consumed_mods,
                        logical_modifier,
                        mods,
                        modifier_state,
                        pressed,
                        repeat,
                    } = *key;
                    BackendEvent::KeyboardKey(Box::new(BackendKeyEvent {
                        id,
                        seat,
                        serial,
                        physical,
                        logical,
                        text,
                        consumed_mods,
                        logical_modifier,
                        mods,
                        modifier_state,
                        pressed,
                        repeat,
                    }))
                }
                WirePopupEvent::SeatRemoved { seat } => BackendEvent::SeatRemoved { seat },
                WirePopupEvent::DisplayLost => BackendEvent::DisplayLost,
            })
            .collect()
    }

    fn shutdown(&mut self) {
        if let Some(ptr) = self.display_ptr.take() {
            crate::platform::wayland::popup::wire::forget_host(ptr, self.host_id);
        }
        self.release_serial_guard();
        self.custom_waker = None;
    }
}

#[cfg(target_os = "macos")]
pub(super) type MacBackend = crate::platform::macos::popup::MacPopupBackend;

#[cfg(target_os = "windows")]
pub(super) type Win32Backend = crate::platform::win32::popup::Win32PopupBackend;

#[cfg(not(any(
    target_os = "windows",
    all(unix, not(target_os = "ios"), not(target_os = "android"))
)))]
pub(super) struct UnsupportedBackend;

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

pub(super) enum HostBackend {
    #[cfg(target_os = "macos")]
    Mac(MacBackend),
    #[cfg(x11)]
    Unix(super::unix::UnixDesktopBackend),
    #[cfg(wayland_only)]
    Wayland(WaylandBackend),
    #[cfg(target_os = "windows")]
    Win32(Win32Backend),
    #[cfg(not(any(
        target_os = "windows",
        all(unix, not(target_os = "ios"), not(target_os = "android"))
    )))]
    Unsupported(UnsupportedBackend),
    #[cfg(test)]
    Mock(Box<dyn PopupBackend>),
}

impl HostBackend {
    pub(super) fn as_ref(&self) -> &dyn PopupBackend {
        match self {
            #[cfg(target_os = "macos")]
            Self::Mac(b) => b,
            #[cfg(x11)]
            Self::Unix(b) => b,
            #[cfg(wayland_only)]
            Self::Wayland(b) => b,
            #[cfg(target_os = "windows")]
            Self::Win32(b) => b,
            #[cfg(not(any(
                target_os = "windows",
                all(unix, not(target_os = "ios"), not(target_os = "android"))
            )))]
            Self::Unsupported(b) => b,
            #[cfg(test)]
            Self::Mock(b) => &**b,
        }
    }

    pub(super) fn as_mut(&mut self) -> &mut dyn PopupBackend {
        match self {
            #[cfg(target_os = "macos")]
            Self::Mac(b) => b,
            #[cfg(x11)]
            Self::Unix(b) => b,
            #[cfg(wayland_only)]
            Self::Wayland(b) => b,
            #[cfg(target_os = "windows")]
            Self::Win32(b) => b,
            #[cfg(not(any(
                target_os = "windows",
                all(unix, not(target_os = "ios"), not(target_os = "android"))
            )))]
            Self::Unsupported(b) => b,
            #[cfg(test)]
            Self::Mock(b) => &mut **b,
        }
    }
}
