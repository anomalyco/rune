//! Lazy `OnceLock` hook table decoupling `crate::window` and `crate::overlay` from desktop-shell
//! lifecycle modules.
//!
//! Desktop window modules (`event_loop`, `handler`, `handler/lifecycle`, `app_events`,
//! `app_events/exit`, `displays/watch`, `handle`, `startup`, `cpu_first/frame_host/setup`,
//! `host`, `host/any_host/turn`, `host/app`, `host/app/typed`, `host/create`,
//! `host/draw/reacquire`, `host/events`, `host/init`, `host/lifecycle/close`,
//! `host/lifecycle/show`, `host/render/submit`, `host/shared`, `session_lock`, `surface/native`,
//! `macos`, `linux/cpu_frame`, `win32/cpu_frame`, and `win32/cpu_frame/backend`) and overlay
//! modules (`overlay`, `overlay/any_host`, `overlay/cpu/win32`, `overlay/draw/work`,
//! `overlay/frame`, and `overlay/surface/attach`) call through [`WindowShellHooks`] instead of
//! calling `tray`, `handoff`, `desktop_pointer`, `power::PowerWatch`, `open_url::instance`,
//! `open_url::incoming`, `session_lock`, `shortcuts`, `taskbar`, `system_material`, or
//! `native_view` helpers directly.
//!
//! `runtime/host_hooks_bootstrap.rs` (and `open_url::instance`) register a lazy bootstrap `fn()`
//! via [`register_bootstrap`] before `main` (without eagerly populating [`HOOKS`]); the first call
//! to [`get`] invokes that bootstrap once, falling back to `crate::ensure_el_hooks()` when called
//! before a pre-main constructor. Once `rune-shell` splits out above `rune-host`, the facade wires
//! `register_bootstrap` / [`register`] directly (or leaves the table unregistered for lean builds).
//!
//! Placed under `window/host/` (desktop-only, keeping `wasm32`, `android`, and `ios` untouched and
//! keeping `crates/rune/src/window/` at its 40-file breadth ceiling) and mounted as
//! `crate::window::shell_hooks`.

#![forbid(unsafe_code)]

#[cfg(target_os = "macos")]
use std::cell::Cell;
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android")))
))]
use std::cell::OnceCell;
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android")))
))]
use std::rc::Rc;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android")))
))]
use rune_el::runtime_pods::native_view::{PlatformFocusEvent, ResponderCommand};
#[cfg(any(
    target_os = "macos",
    all(target_os = "windows", feature = "windows-system-material")
))]
use rune_el::runtime_pods::system_material::MaterialDraw;
#[cfg(target_os = "macos")]
use rune_objc::{AnyObject, Retained};
use rune_runtime::native_view::NativeViewDraw;
#[cfg(target_os = "windows")]
use rune_win32::Win32::Foundation::HWND;
use winit::event_loop::EventLoopProxy;
#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
use winit::event_loop::OwnedDisplayHandle;

#[doc(hidden)] pub use crate::app::shell_hooks::{
    HandleState, MaterialFrame, OnOpenArgs, SessionLockEvent, ShortcutsGuard,
};

#[cfg(target_os = "windows")]
use crate::platform::win32::dcomp_handover::Handover;
use crate::runtime::RuntimeCore;
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
use crate::window::taskbar_types::Taskbar;
use crate::window::{AnyHost, WakeEvent};

/// Callback registered by [`OverlaySpec::on_materials`](crate::OverlaySpec::on_materials).
#[doc(hidden)] pub type OnMaterials = Box<dyn FnMut(MaterialFrame<'_>)>;

/// Type-erased guard keeping a window's incoming shell-delivery subscriptions alive.
#[doc(hidden)] pub trait IncomingListenersHost {}

/// Non-generic sinks and opt-in flags handed from [`incoming_listen`] to `open_url::incoming`.
#[doc(hidden)] pub struct IncomingSinks {
    #[doc(hidden)] pub shared_core: Arc<crate::app::SharedCore>,
    #[doc(hidden)] pub urls: Option<crate::app::service::Sink<String>>,
    #[doc(hidden)] pub files: Option<crate::app::service::Sink<Vec<PathBuf>>>,
    #[doc(hidden)] pub args: bool,
    #[doc(hidden)] pub spotlight: bool,
    #[doc(hidden)] pub shares: bool,
}

/// A window's place among incoming link, file, launch-arg, Spotlight, share, and service
/// listeners; dropping it stops deliveries in the same order as `open_url::incoming::Listeners`.
#[derive(Default)]
#[doc(hidden)] pub struct IncomingListeners {
    _shell: Option<Box<dyn IncomingListenersHost>>,
    _services: Option<crate::app::service::ServiceListening>,
}

/// Callback delivered [`SessionLockEvent`] transitions from the desktop session-lock loop.
#[doc(hidden)] pub type OnSessionLockEvent = Box<dyn FnMut(SessionLockEvent) + Send + 'static>;

/// Command queued from `crate::session_lock` to the desktop event-loop session-lock controller.
#[doc(hidden)] pub enum HubCommand {
    Lock {
        on_event: OnSessionLockEvent,
        handle: Arc<HandleState>,
    },
    Unlock {
        /// `Some` when requested via a specific `SessionLockHandle`; `None` for
        /// `AppHandle::unlock_session`.
        target: Option<Arc<HandleState>>,
    },
}

/// The Metal layer's `presentsWithTransaction`, shared across native materials, a moving window
/// frame, a live resize, a synchronous non-live resize, and a newly created window's order-in
/// launch frame. One owner, so none turns it off under another.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)] pub struct PresentFlag {
    moving: bool,
    materials: bool,
    native_views: bool,
    dot_cycles: bool,
    carets: bool,
    live: bool,
    launch: bool,
    sync_resize: bool,
    written: bool,
}

#[rustfmt::skip]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl PresentFlag {
    #[doc(hidden)] pub fn written(&self) -> bool { self.written }
    #[doc(hidden)] pub fn has_non_live_window_transaction(&self) -> bool { self.moving || self.launch || self.sync_resize }
    #[doc(hidden)] pub fn moving(&mut self, on: bool) -> Option<bool> { self.moving = on; self.write() }
    #[doc(hidden)] pub fn materials(&mut self, on: bool) -> Option<bool> { self.materials = on; self.write() }
    #[doc(hidden)] pub fn native_views(&mut self, on: bool) -> Option<bool> { self.native_views = on; self.write() }
    #[doc(hidden)] pub fn dot_cycles(&mut self, on: bool) -> Option<bool> { self.dot_cycles = on; self.write() }
    #[doc(hidden)] pub fn carets(&mut self, on: bool) -> Option<bool> { self.carets = on; self.write() }
    #[doc(hidden)] pub fn live(&mut self, on: bool) -> Option<bool> { self.live = on; self.write() }
    #[doc(hidden)] pub fn launch(&mut self, on: bool) -> Option<bool> { self.launch = on; self.write() }
    #[doc(hidden)] pub fn sync_resize(&mut self, on: bool) -> Option<bool> { self.sync_resize = on; self.write() }
    #[doc(hidden)] pub fn apply_sync_resize(&mut self, has_surface: bool, on: bool) -> Option<bool> {
        if on && !has_surface { return None; }
        self.sync_resize(on)
    }
    fn write(&mut self) -> Option<bool> {
        let on = self.moving || self.materials || self.native_views || self.dot_cycles || self.carets
            || self.live || self.launch || self.sync_resize;
        (on != self.written).then(|| { self.written = on; on })
    }
}

/// System-level Windows policy facts that decide whether DWM will draw `HostBackdropBrush` rather
/// than a solid black rectangle.
#[cfg(any(
    all(any(test, feature = "test-hooks"), feature = "desktop-shell"),
    all(target_os = "windows", feature = "windows-system-material")
))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct EffectsPolicy {
    pub advanced_effects: bool,
    pub energy_saver: bool,
    pub composition_effects: bool,
    pub high_contrast: bool,
    pub remote_session: bool,
}

#[cfg(any(
    all(any(test, feature = "test-hooks"), feature = "desktop-shell"),
    all(target_os = "windows", feature = "windows-system-material")
))]
impl EffectsPolicy {
    /// All system conditions allowing DWM host backdrop blur.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const ENABLED: Self = Self {
        advanced_effects: true,
        energy_saver: false,
        composition_effects: true,
        high_contrast: false,
        remote_session: false,
    };

    /// Whether the Windows system policy permits `HostBackdropBrush` to render blur.
    #[doc(hidden)] pub const fn allows_blur(self) -> bool {
        self.advanced_effects
            && !self.energy_saver
            && self.composition_effects
            && !self.high_contrast
            && !self.remote_session
    }

    /// Compact bitmask encoding for change deduplication across event sources.
    #[cfg_attr(
        not(any(test, feature = "test-hooks", all(target_os = "windows", feature = "windows-system-material"))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub const fn bits(self) -> u8 {
        (self.advanced_effects as u8)
            | ((self.energy_saver as u8) << 1)
            | ((self.composition_effects as u8) << 2)
            | ((self.high_contrast as u8) << 3)
            | ((self.remote_session as u8) << 4)
    }
}

#[cfg(any(
    target_os = "macos",
    all(target_os = "windows", feature = "windows-system-material")
))]
#[inline]
fn with_thunk<T>(present: impl FnOnce(), run: impl FnOnce(&mut dyn FnMut()) -> T) -> T {
    let mut f = Some(present);
    let mut thunk = || {
        if let Some(f) = f.take() {
            f();
        }
    };
    run(&mut thunk)
}

#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(any(target_os = "ios", target_os = "android")))
))]
macro_rules! impl_once_cell_native_views_base {
    () => {
        #[inline]
        fn host(&self) -> Option<&(dyn NativeViewsHost + 'static)> {
            self.inner.get()?.as_deref()
        }
        #[inline]
        fn get_or_init(&self) -> Option<&(dyn NativeViewsHost + 'static)> {
            self.inner.get_or_init(|| self.init_host()).as_deref()
        }
        #[inline]
        fn get_or_init_mut(&mut self) -> Option<&mut (dyn NativeViewsHost + 'static)> {
            if self.inner.get().is_none() {
                self.inner.set(self.init_host()).ok();
            }
            self.inner.get_mut()?.as_deref_mut()
        }
        #[inline]
        #[doc(hidden)] pub fn set_wake(&self, wake: Rc<dyn Fn()>) {
            if let Some(inner) = self.get_or_init() {
                inner.set_wake(wake);
            }
        }
        #[inline]
        #[doc(hidden)] pub fn schedule_focus(&self, cmd: ResponderCommand) {
            if let Some(inner) = self.get_or_init() {
                inner.schedule_focus(cmd);
            }
        }
        #[inline]
        #[doc(hidden)] pub fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
            self.host()
                .map_or_else(Vec::new, |inner| inner.take_focus_events())
        }
        #[inline]
        #[doc(hidden)] pub fn has_hosted_first_responder(&self) -> bool {
            self.host()
                .is_some_and(|inner| inner.has_hosted_first_responder())
        }
        #[inline]
        #[doc(hidden)] pub fn schedule_reclaim_on_rune_press(&self) {
            if let Some(inner) = self.host() {
                inner.schedule_reclaim_on_rune_press();
            }
        }
    };
    (with_mut) => {
        impl_once_cell_native_views_base!();
        #[inline]
        fn host_mut(&mut self) -> Option<&mut (dyn NativeViewsHost + 'static)> {
            self.inner.get_mut()?.as_deref_mut()
        }
    };
}

/// Type-erased macOS system-material coordinator backed by `crate::system_material::macos::Materials`.
#[rustfmt::skip]
#[cfg(target_os = "macos")]
#[doc(hidden)] pub trait MaterialsHost {
    fn present_flag(&self) -> Rc<Cell<PresentFlag>>;
    fn native(&self) -> bool;
    fn requires_sync(&self) -> bool;
    fn requires_quiet_sync(&self, draws: &[MaterialDraw], scale: f32, ignore_live_resize: bool) -> bool;
    fn note_frame_presented(&mut self, transactional: bool, resizing: bool, launch_waiting: bool);
    fn reset_tx_flush(&mut self);
    fn flush_pending_turn_transaction(&mut self);
    fn presents_with_transaction(&self) -> bool;
    fn presents_plainly(&self) -> bool;
    fn set_moving(&mut self, surface: &rune_gpu::Surface<'_>, on: bool);
    fn set_launch(&mut self, surface: &rune_gpu::Surface<'_>, on: bool);
    fn set_live(&mut self, window: &winit::window::Window, surface: &rune_gpu::Surface<'_>, on: bool);
    fn set_sync_resize(&mut self, surface: Option<&rune_gpu::Surface<'_>>, on: bool);
    fn update_cpu(&mut self, transparent: bool, found: bool, window: &winit::window::Window, layer: &Retained<AnyObject>) -> bool;
    fn update(&mut self, transparent: bool, found: bool, window: &winit::window::Window, surface: &rune_gpu::Surface<'_>) -> bool;
    fn update_draws(&mut self, transparent: bool, draws: &[MaterialDraw], scale: f32, window: &winit::window::Window, surface: &rune_gpu::Surface<'_>) -> bool;
    fn present(&mut self, draws: &[MaterialDraw], scale: f32, present: &mut dyn FnMut());
}

/// Owned slot holding the type-erased macOS system-material host for a window or overlay.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub struct MacosMaterials {
    inner: Option<Box<dyn MaterialsHost>>,
    flag: Rc<Cell<PresentFlag>>,
}

#[rustfmt::skip]
#[cfg(target_os = "macos")]
impl MacosMaterials {
    #[doc(hidden)] pub fn new() -> Self {
        let inner = get().map(|hooks| (hooks.new_materials)());
        let flag = inner.as_ref().map_or_else(Rc::default, |m| m.present_flag());
        Self { inner, flag }
    }
    #[inline] #[doc(hidden)] pub fn present_flag(&self) -> Rc<Cell<PresentFlag>> { Rc::clone(&self.flag) }
    #[inline] #[doc(hidden)] pub fn native(&self) -> bool { self.inner.as_ref().is_some_and(|m| m.native()) }
    #[inline] #[doc(hidden)] pub fn requires_sync(&self) -> bool { self.inner.as_ref().map_or_else(|| self.flag.get().written(), |m| m.requires_sync()) }
    #[inline]
    #[doc(hidden)] pub fn requires_quiet_sync(&self, draws: &[MaterialDraw], scale: f32, ignore_live_resize: bool) -> bool {
        if let Some(m) = self.inner.as_ref() { return m.requires_quiet_sync(draws, scale, ignore_live_resize); }
        if ignore_live_resize { self.flag.get().has_non_live_window_transaction() } else { self.flag.get().written() }
    }
    #[inline] #[doc(hidden)] pub fn note_frame_presented(&mut self, transactional: bool, resizing: bool, launch_waiting: bool) { if let Some(m) = self.inner.as_mut() { m.note_frame_presented(transactional, resizing, launch_waiting); } }
    #[inline] #[doc(hidden)] pub fn reset_tx_flush(&mut self) { if let Some(m) = self.inner.as_mut() { m.reset_tx_flush(); } }
    #[inline] #[doc(hidden)] pub fn flush_pending_turn_transaction(&mut self) { if let Some(m) = self.inner.as_mut() { m.flush_pending_turn_transaction(); } }
    #[inline] #[doc(hidden)] pub fn presents_with_transaction(&self) -> bool { self.inner.as_ref().map_or_else(|| self.flag.get().written(), |m| m.presents_with_transaction()) }
    #[inline] #[doc(hidden)] pub fn presents_plainly(&self) -> bool { self.inner.as_ref().map_or_else(|| !self.flag.get().written(), |m| m.presents_plainly()) }
    #[inline] #[doc(hidden)] pub fn set_moving(&mut self, surface: &rune_gpu::Surface<'_>, on: bool) { if let Some(m) = self.inner.as_mut() { m.set_moving(surface, on); } }
    #[inline] #[doc(hidden)] pub fn set_launch(&mut self, surface: &rune_gpu::Surface<'_>, on: bool) { if let Some(m) = self.inner.as_mut() { m.set_launch(surface, on); } }
    #[inline] #[doc(hidden)] pub fn set_live(&mut self, window: &winit::window::Window, surface: &rune_gpu::Surface<'_>, on: bool) { if let Some(m) = self.inner.as_mut() { m.set_live(window, surface, on); } }
    #[inline] #[doc(hidden)] pub fn set_sync_resize(&mut self, surface: Option<&rune_gpu::Surface<'_>>, on: bool) { if let Some(m) = self.inner.as_mut() { m.set_sync_resize(surface, on); } }
    #[inline] #[doc(hidden)] pub fn update_cpu(&mut self, transparent: bool, found: bool, window: &winit::window::Window, layer: &Retained<AnyObject>) -> bool { self.inner.as_mut().is_some_and(|m| m.update_cpu(transparent, found, window, layer)) }
    #[inline] #[doc(hidden)] pub fn update(&mut self, transparent: bool, found: bool, window: &winit::window::Window, surface: &rune_gpu::Surface<'_>) -> bool { self.inner.as_mut().is_some_and(|m| m.update(transparent, found, window, surface)) }
    #[inline] #[doc(hidden)] pub fn update_draws(&mut self, transparent: bool, draws: &[MaterialDraw], scale: f32, window: &winit::window::Window, surface: &rune_gpu::Surface<'_>) -> bool { self.inner.as_mut().is_some_and(|m| m.update_draws(transparent, draws, scale, window, surface)) }
    #[inline]
    #[doc(hidden)] pub fn present<R>(&mut self, draws: &[MaterialDraw], scale: f32, present: impl FnOnce() -> R) -> R {
        let Some(inner) = self.inner.as_mut() else { return present(); };
        let mut out = None;
        with_thunk(|| out = Some(present()), |t| inner.present(draws, scale, t));
        out.expect("MacosMaterials::present must invoke present closure")
    }
}

/// Type-erased Windows 11 system-material coordinator backed by
/// `crate::system_material::windows::Materials`.
#[rustfmt::skip]
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[doc(hidden)] pub trait MaterialsHost {
    fn native(&self) -> bool;
    fn update(&mut self, hwnd: Option<isize>, frame: WindowsMaterialFrame, found: bool, handover: Option<&mut Handover>) -> bool;
    fn present(&mut self, draws: &[MaterialDraw], dark: bool, handover: Option<&mut Handover>, present: &mut dyn FnMut()) -> bool;
    fn on_policy_changed(&mut self, policy: EffectsPolicy, handover: Option<&mut Handover>) -> bool;
    fn teardown(&mut self, handover: Option<&mut Handover>);
    fn on_device_loss(&mut self, handover: Option<&mut Handover>);
}

/// Owned slot holding the lazily-constructed Windows 11 system-material host for a window or
/// overlay.
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[derive(Default)]
#[doc(hidden)] pub struct WindowsMaterials {
    inner: Option<Box<dyn MaterialsHost>>,
}

#[rustfmt::skip]
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
impl WindowsMaterials {
    #[inline] #[doc(hidden)] pub fn new() -> Self { Self::default() }
    #[inline] #[doc(hidden)] pub fn native(&self) -> bool { self.inner.as_ref().is_some_and(|m| m.native()) }
    #[inline] #[doc(hidden)] pub fn has_host(&self) -> bool { self.inner.is_some() }
    #[inline]
    fn update(&mut self, hwnd: Option<isize>, frame: WindowsMaterialFrame, found: bool, handover: Option<&mut Handover>) -> bool {
        let inner = match self.inner.as_mut() {
            Some(inner) => inner,
            None => {
                if !found { return false; }
                let Some(hooks) = get() else { return false; };
                self.inner.insert((hooks.new_materials)())
            }
        };
        inner.update(hwnd, frame, found, handover)
    }
    #[inline]
    #[doc(hidden)] pub fn present(&mut self, draws: &[MaterialDraw], dark: bool, handover: Option<&mut Handover>, present: impl FnOnce()) -> bool {
        let Some(inner) = self.inner.as_mut() else { present(); return true; };
        with_thunk(present, |t| inner.present(draws, dark, handover, t))
    }
    #[inline] #[doc(hidden)] pub fn on_policy_changed(&mut self, policy: EffectsPolicy, handover: Option<&mut Handover>) -> bool { self.inner.as_mut().is_some_and(|m| m.on_policy_changed(policy, handover)) }
    #[inline] #[doc(hidden)] pub fn teardown(&mut self, handover: Option<&mut Handover>) { if let Some(m) = self.inner.as_mut() { m.teardown(handover); } }
    #[inline] #[doc(hidden)] pub fn on_device_loss(&mut self, handover: Option<&mut Handover>) { if let Some(m) = self.inner.as_mut() { m.on_device_loss(handover); } }
}

/// Type-erased macOS native-view coordinator backed by `crate::native_view::macos::NativeViews`.
#[rustfmt::skip]
#[cfg(target_os = "macos")]
#[doc(hidden)] pub trait NativeViewsHost {
    fn set_wake(&self, wake: Rc<dyn Fn()>);
    fn schedule_focus(&self, cmd: ResponderCommand);
    fn take_focus_events(&self) -> Vec<PlatformFocusEvent>;
    fn has_hosted_first_responder(&self) -> bool;
    fn schedule_reclaim_on_rune_press(&self);
    fn requires_sync(&self) -> bool;
    fn requires_quiet_sync(&self, draws: &[NativeViewDraw], scale: f32, ignore_live_resize: bool) -> bool;
    fn presents_plainly(&self) -> bool;
    fn update_draws(&mut self, draws: &[NativeViewDraw], scale: f32, window: &winit::window::Window, surface: &rune_gpu::Surface<'_>) -> bool;
    fn present(&mut self, draws: &[NativeViewDraw], scale: f32, present: &mut dyn FnMut());
    fn present_cpu(&mut self, window: &winit::window::Window, draws: &[NativeViewDraw], scale: f32, present: &mut dyn FnMut());
}

/// Owned slot holding the lazily-constructed macOS native-view coordinator for a window or
/// overlay.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub struct MacosNativeViews {
    flag: Rc<Cell<PresentFlag>>,
    inner: OnceCell<Option<Box<dyn NativeViewsHost>>>,
}

#[rustfmt::skip]
#[cfg(target_os = "macos")]
impl MacosNativeViews {
    #[inline] #[doc(hidden)] pub fn new(flag: Rc<Cell<PresentFlag>>) -> Self { Self { flag, inner: OnceCell::new() } }
    #[inline] fn init_host(&self) -> Option<Box<dyn NativeViewsHost>> { get().map(|h| (h.new_native_views)(Rc::clone(&self.flag))) }
    impl_once_cell_native_views_base!();
    #[inline] #[doc(hidden)] pub fn requires_sync(&self) -> bool { self.host().map_or_else(|| self.flag.get().written(), |i| i.requires_sync()) }
    #[inline]
    #[doc(hidden)] pub fn requires_quiet_sync(&self, draws: &[NativeViewDraw], scale: f32, ignore_live_resize: bool) -> bool {
        if let Some(i) = self.host() { return i.requires_quiet_sync(draws, scale, ignore_live_resize); }
        if ignore_live_resize { self.flag.get().has_non_live_window_transaction() || (cfg!(feature = "desktop-shell") && !draws.is_empty()) } else { self.flag.get().written() }
    }
    #[inline] #[doc(hidden)] pub fn presents_plainly(&self) -> bool { self.host().map_or_else(|| !self.flag.get().written(), |i| i.presents_plainly()) }
    #[inline]
    #[doc(hidden)] pub fn update_draws(&mut self, draws: &[NativeViewDraw], scale: f32, window: &winit::window::Window, surface: &rune_gpu::Surface<'_>) -> bool {
        if self.inner.get().is_none() && draws.is_empty() { return false; }
        self.get_or_init_mut().is_some_and(|i| i.update_draws(draws, scale, window, surface))
    }
    #[inline]
    #[doc(hidden)] pub fn present(&mut self, draws: &[NativeViewDraw], scale: f32, present: impl FnOnce()) {
        if self.inner.get().is_none() && draws.is_empty() { return present(); }
        let Some(inner) = self.get_or_init_mut() else { return present(); };
        with_thunk(present, |t| inner.present(draws, scale, t));
    }
    #[inline]
    #[doc(hidden)] pub fn present_cpu<R>(&mut self, window: &winit::window::Window, draws: &[NativeViewDraw], scale: f32, present: impl FnOnce() -> R) -> R {
        if self.inner.get().is_none() && draws.is_empty() { return present(); }
        let Some(inner) = self.get_or_init_mut() else { return present(); };
        let mut out = None;
        with_thunk(|| out = Some(present()), |t| inner.present_cpu(window, draws, scale, t));
        out.expect("MacosNativeViews::present_cpu must invoke present closure")
    }
}

/// Type-erased Windows native-view coordinator backed by
/// `crate::native_view::windows::NativeViews`.
#[rustfmt::skip]
#[cfg(target_os = "windows")]
#[doc(hidden)] pub trait NativeViewsHost {
    fn set_wake(&self, wake: Rc<dyn Fn()>);
    fn schedule_focus(&self, cmd: ResponderCommand);
    fn take_focus_events(&self) -> Vec<PlatformFocusEvent>;
    fn has_hosted_first_responder(&self) -> bool;
    fn schedule_reclaim_on_rune_press(&self);
    fn has_active_under_visuals(&self) -> bool;
    fn clear_under_visuals(&mut self, handover: Option<&Handover>);
    fn sync(&mut self, parent: HWND, draws: &[NativeViewDraw]);
    fn sync_with_handover(&mut self, parent: HWND, draws: &[NativeViewDraw], handover: Option<&Handover>, defer_dcomp_commit: bool) -> bool;
    fn detach_all(&mut self);
}

/// Owned slot holding the lazily-constructed Windows native-view coordinator for a window or
/// overlay.
#[cfg(target_os = "windows")]
#[derive(Default)]
#[doc(hidden)] pub struct WindowsNativeViews {
    inner: OnceCell<Option<Box<dyn NativeViewsHost>>>,
}

#[rustfmt::skip]
#[cfg(target_os = "windows")]
impl WindowsNativeViews {
    #[inline] fn init_host(&self) -> Option<Box<dyn NativeViewsHost>> { get().map(|h| (h.new_native_views)()) }
    impl_once_cell_native_views_base!(with_mut);
    #[inline] #[doc(hidden)] pub fn has_active_under_visuals(&self) -> bool { self.host().is_some_and(|i| i.has_active_under_visuals()) }
    #[inline] #[doc(hidden)] pub fn clear_under_visuals(&mut self, handover: Option<&Handover>) { if let Some(i) = self.host_mut() { i.clear_under_visuals(handover); } }
    #[inline]
    #[doc(hidden)] pub fn sync(&mut self, parent: HWND, draws: &[NativeViewDraw]) {
        if self.inner.get().is_none() && draws.is_empty() { return; }
        if let Some(i) = self.get_or_init_mut() { i.sync(parent, draws); }
    }
    #[inline]
    #[doc(hidden)] pub fn sync_with_handover(&mut self, parent: HWND, draws: &[NativeViewDraw], handover: Option<&Handover>, defer_dcomp_commit: bool) -> bool {
        if self.inner.get().is_none() && draws.is_empty() { return false; }
        self.get_or_init_mut().is_some_and(|i| i.sync_with_handover(parent, draws, handover, defer_dcomp_commit))
    }
    #[inline] #[doc(hidden)] pub fn detach_all(&mut self) { if let Some(i) = self.host_mut() { i.detach_all(); } }
}

/// Type-erased Linux/Unix native-view coordinator backed by
/// `crate::native_view::linux::NativeViews`.
#[rustfmt::skip]
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[doc(hidden)] pub trait NativeViewsHost {
    fn set_owned_display(&mut self, display: OwnedDisplayHandle);
    fn set_wake(&self, wake: Rc<dyn Fn()>);
    fn schedule_focus(&self, cmd: ResponderCommand);
    fn take_focus_events(&self) -> Vec<PlatformFocusEvent>;
    fn has_hosted_first_responder(&self) -> bool;
    fn schedule_reclaim_on_rune_press(&self);
    fn on_host_focus_change(&mut self, focused: bool);
    fn poll(&mut self);
    fn sync(&mut self, window: &winit::window::Window, draws: &[NativeViewDraw], scale: f32);
    fn sync_wayland(&mut self, display: winit::raw_window_handle::WaylandDisplayHandle, handle: winit::raw_window_handle::WaylandWindowHandle, draws: &[NativeViewDraw], scale: f32);
    fn after_present(&mut self);
    fn detach_all(&mut self);
    fn detach_destroyed(&mut self);
}

/// Owned slot holding the lazily-constructed Linux/Unix native-view coordinator for a window.
#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
#[derive(Default)]
#[doc(hidden)] pub struct LinuxNativeViews {
    inner: OnceCell<Option<Box<dyn NativeViewsHost>>>,
}

#[rustfmt::skip]
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
impl LinuxNativeViews {
    #[inline] fn init_host(&self) -> Option<Box<dyn NativeViewsHost>> { get().map(|h| (h.new_native_views)()) }
    impl_once_cell_native_views_base!(with_mut);
    #[inline] #[doc(hidden)] pub fn set_owned_display(&mut self, display: OwnedDisplayHandle) { if let Some(i) = self.get_or_init_mut() { i.set_owned_display(display); } }
    #[inline] #[doc(hidden)] pub fn on_host_focus_change(&mut self, focused: bool) { if let Some(i) = self.host_mut() { i.on_host_focus_change(focused); } }
    #[inline] #[doc(hidden)] pub fn poll(&mut self) { if let Some(i) = self.host_mut() { i.poll(); } }
    #[inline]
    #[doc(hidden)] pub fn sync(&mut self, window: &winit::window::Window, draws: &[NativeViewDraw], scale: f32) {
        if self.inner.get().is_none() && draws.is_empty() { return; }
        if let Some(i) = self.get_or_init_mut() { i.sync(window, draws, scale); }
    }
    #[inline]
    #[doc(hidden)] pub fn sync_wayland(&mut self, display: winit::raw_window_handle::WaylandDisplayHandle, handle: winit::raw_window_handle::WaylandWindowHandle, draws: &[NativeViewDraw], scale: f32) {
        if self.inner.get().is_none() && draws.is_empty() { return; }
        if let Some(i) = self.get_or_init_mut() { i.sync_wayland(display, handle, draws, scale); }
    }
    #[inline] #[doc(hidden)] pub fn after_present(&mut self) { if let Some(i) = self.host_mut() { i.after_present(); } }
    #[inline] #[doc(hidden)] pub fn detach_all(&mut self) { if let Some(i) = self.host_mut() { i.detach_all(); } }
    #[inline] #[doc(hidden)] pub fn detach_destroyed(&mut self) { if let Some(i) = self.host_mut() { i.detach_destroyed(); } }
}

/// Type-erased event-loop power and session-lock watcher backed by `crate::power::PowerWatch`.
#[cfg(feature = "desktop-shell")]
#[doc(hidden)] pub trait PowerWatcher {
    fn sync(&mut self, hosts: &[Option<Box<dyn AnyHost>>], proxy: &EventLoopProxy<WakeEvent>);
    fn shutdown(&mut self);
}

/// Owned slot holding the lazily-constructed platform power watcher inside `Windows`.
#[derive(Default)]
#[doc(hidden)] pub struct PowerWatch {
    #[cfg(feature = "desktop-shell")]
    inner: Option<Box<dyn PowerWatcher>>,
}

impl PowerWatch {
    /// Starts the platform watcher once any live host registers `App::on_power`, or tears it down
    /// when no live host remains that listens for power events.
    #[doc(hidden)] pub fn sync(
        &mut self,
        hosts: &[Option<Box<dyn AnyHost>>],
        proxy: &EventLoopProxy<WakeEvent>,
    ) {
        #[cfg(feature = "desktop-shell")]
        {
            let inner = match self.inner.as_mut() {
                Some(inner) => inner,
                None => {
                    if !hosts
                        .iter()
                        .flatten()
                        .any(|h| !h.finished() && h.has_power_hook())
                    {
                        return;
                    }
                    let Some(hooks) = get() else {
                        return;
                    };
                    self.inner.insert((hooks.new_power_watch)())
                }
            };
            inner.sync(hosts, proxy);
        }
        #[cfg(not(feature = "desktop-shell"))]
        let _ = (hosts, proxy);
    }

    /// Tears down the platform watcher before the event loop closes.
    #[doc(hidden)] pub fn shutdown(&mut self) {
        #[cfg(feature = "desktop-shell")]
        if let Some(inner) = self.inner.as_mut() {
            inner.shutdown();
        }
    }
}

/// Guard holding the native desktop event loop's active pointer-observation lifetime.
///
/// Dropping this guard invokes [`desktop_pointer_shutdown`] so OS monitors and hook threads always
/// tear down on normal exit, early error return, or panic unwind.
#[must_use = "hold DesktopPointerRunningGuard for the duration of EventLoop::run_app"]
#[doc(hidden)] pub struct DesktopPointerRunningGuard;

impl Drop for DesktopPointerRunningGuard {
    fn drop(&mut self) {
        desktop_pointer_shutdown();
    }
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[doc(hidden)] pub type RelaunchCallback = Box<dyn Fn() -> bool + Send + 'static>;

/// Host-side inputs for updating Windows 11 `El::system_material` activation without exposing
/// `system_material::Mode`, `EffectsPolicy`, or `MaterialInputs` to `window/host/draw` or
/// `overlay/draw`.
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct WindowsMaterialFrame {
    #[doc(hidden)] pub transparent: bool,
    #[doc(hidden)] pub build: Option<u32>,
    #[doc(hidden)] pub swapchain: rune_gpu::Dx12SwapchainKind,
    #[doc(hidden)] pub alpha_mode: Option<rune_gpu::CompositeAlphaMode>,
    #[doc(hidden)] pub cpu_painter: bool,
    #[doc(hidden)] pub renderer_kind: crate::RendererKind,
    #[doc(hidden)] pub device_type: Option<rune_gpu::DeviceType>,
    #[doc(hidden)] pub window_backdrop: crate::WindowBackdrop,
    #[doc(hidden)] pub has_handover: bool,
    #[doc(hidden)] pub composition_topmost: bool,
    #[doc(hidden)] pub has_native_views: bool,
    #[doc(hidden)] pub high_contrast: bool,
}

/// Non-generic callbacks supplied by desktop-shell modules (or a future `rune-shell` crate).
#[doc(hidden)] pub struct WindowShellHooks {
    #[cfg(feature = "desktop-shell")]
    #[doc(hidden)] pub tray_remove_all: fn(),
    #[cfg(feature = "desktop-shell")]
    #[doc(hidden)] pub handoff_drain_prev_pid_asn: fn(),
    #[cfg(feature = "desktop-shell")]
    #[doc(hidden)] pub desktop_pointer_enter_running: fn(bool, Arc<dyn Fn() -> bool + Send + Sync>),
    #[cfg(feature = "desktop-shell")]
    #[doc(hidden)] pub desktop_pointer_drain: fn(),
    #[cfg(feature = "desktop-shell")]
    #[doc(hidden)] pub desktop_pointer_shutdown: fn(),
    #[cfg(all(feature = "desktop-shell", target_os = "linux", feature = "x11"))]
    #[doc(hidden)] pub desktop_pointer_has_active_subscribers: fn() -> bool,
    #[cfg(feature = "desktop-shell")]
    #[doc(hidden)] pub new_power_watch: fn() -> Box<dyn PowerWatcher>,
    #[doc(hidden)] pub instance_start_dbus: fn(bool),
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    #[doc(hidden)] pub instance_on_relaunch: fn(RelaunchCallback),
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    #[doc(hidden)] pub instance_launches_waiting: fn() -> bool,
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    #[doc(hidden)] pub instance_served: fn(),
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    #[doc(hidden)] pub instance_exited: fn(),
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub instance_reopen_done: fn(),
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub instance_token_waiting: fn() -> bool,
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub instance_raise_front: fn(),
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub instance_released: fn(u32) -> bool,
    #[doc(hidden)] pub instance_handed_token: fn(Option<String>) -> Option<String>,
    #[doc(hidden)] pub incoming_prepare: fn(),
    #[doc(hidden)] pub incoming_listen: fn(IncomingSinks) -> Box<dyn IncomingListenersHost>,
    #[doc(hidden)] pub incoming_settle: fn(),
    #[doc(hidden)] pub session_lock_connect: fn(Arc<dyn Fn() + Send + Sync>),
    #[doc(hidden)] pub session_lock_set_supported: fn(bool),
    #[doc(hidden)] pub session_lock_drain: fn() -> Vec<HubCommand>,
    #[doc(hidden)] pub session_lock_disconnect: fn(),
    #[cfg(all(
        feature = "desktop-shell",
        any(target_os = "windows", target_os = "macos", target_os = "linux")
    ))]
    #[doc(hidden)] pub taskbar_apply_to_window: fn(&winit::window::Window, Taskbar),
    #[cfg(all(
        feature = "desktop-shell",
        any(target_os = "macos", target_os = "linux")
    ))]
    #[doc(hidden)] pub taskbar_remove_window: fn(&winit::window::Window),
    #[cfg(all(feature = "desktop-shell", target_os = "linux"))]
    #[doc(hidden)] pub taskbar_register_window_app_id: fn(u64, &str),
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub new_materials: fn() -> Box<dyn MaterialsHost>,
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    #[doc(hidden)] pub new_materials: fn() -> Box<dyn MaterialsHost>,
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    #[doc(hidden)] pub system_material_set_policy_waker: fn(crate::Waker),
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    #[doc(hidden)] pub system_material_windows_current_policy: fn() -> EffectsPolicy,
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub system_material_present_draws: fn(&RuntimeCore) -> (&[MaterialDraw], f32),
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    #[doc(hidden)] pub system_material_windows_present_draws: fn(&RuntimeCore) -> &[MaterialDraw],
    #[doc(hidden)] pub system_material_announce: fn(&mut Option<OnMaterials>, &RuntimeCore),
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub new_native_views: fn(Rc<Cell<PresentFlag>>) -> Box<dyn NativeViewsHost>,
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub new_native_views: fn() -> Box<dyn NativeViewsHost>,
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    #[doc(hidden)] pub new_native_views: fn() -> Box<dyn NativeViewsHost>,
    #[doc(hidden)] pub native_view_present_draws: fn(&RuntimeCore) -> (&[NativeViewDraw], f32),
}

/// Callbacks supplied by `crate::system_material::windows` (or a future `rune-shell` crate)
/// for Win32 platform callers.
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[doc(hidden)] pub struct WindowsMaterialHooks {
    #[doc(hidden)] pub advanced_effects_if_started: fn() -> Option<bool>,
    #[doc(hidden)] pub notify_wm_setting_change: fn(),
    #[doc(hidden)] pub overlay_no_layered: fn() -> bool,
}

static HOOKS: OnceLock<WindowShellHooks> = OnceLock::new();
static BOOTSTRAP: OnceLock<fn()> = OnceLock::new();
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
static WINDOWS_MATERIAL_HOOKS: OnceLock<WindowsMaterialHooks> = OnceLock::new();
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
static WINDOWS_MATERIAL_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

/// Registers the lazy window-shell bootstrap callback. The first registration wins.
#[doc(hidden)] pub fn register_bootstrap(boot: fn()) {
    BOOTSTRAP.get_or_init(|| boot);
}

/// Registers the window shell callback table. The first registration wins.
#[doc(hidden)] pub fn register(hooks: WindowShellHooks) {
    HOOKS.get_or_init(|| hooks);
}

#[inline]
fn get() -> Option<&'static WindowShellHooks> {
    if let Some(hooks) = HOOKS.get() {
        return Some(hooks);
    }
    register_default()
}

#[cold]
#[inline(never)]
fn register_default() -> Option<&'static WindowShellHooks> {
    if BOOTSTRAP.get().is_none() {
        rune_runtime::runtime::host_hooks::ensure_el_hooks();
    }
    if let Some(boot) = BOOTSTRAP.get() {
        boot();
    }
    HOOKS.get()
}

#[inline]
#[doc(hidden)] pub fn tray_remove_all() {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        (hooks.tray_remove_all)();
    }
}

#[inline]
#[doc(hidden)] pub fn handoff_drain_prev_pid_asn() {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        (hooks.handoff_drain_prev_pid_asn)();
    }
}

#[inline]
#[doc(hidden)] pub fn desktop_pointer_enter_running(
    wayland_loop: bool,
    send_wake: Arc<dyn Fn() -> bool + Send + Sync>,
) -> DesktopPointerRunningGuard {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        (hooks.desktop_pointer_enter_running)(wayland_loop, send_wake);
    }
    #[cfg(not(feature = "desktop-shell"))]
    let _ = (wayland_loop, send_wake);
    DesktopPointerRunningGuard
}

#[inline]
#[doc(hidden)] pub fn desktop_pointer_drain() {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        (hooks.desktop_pointer_drain)();
    }
}

#[inline]
#[doc(hidden)] pub fn desktop_pointer_shutdown() {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        (hooks.desktop_pointer_shutdown)();
    }
}

#[cfg(all(target_os = "linux", feature = "x11"))]
#[inline]
#[doc(hidden)] pub fn desktop_pointer_has_active_subscribers() -> bool {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        return (hooks.desktop_pointer_has_active_subscribers)();
    }
    false
}

#[inline]
#[doc(hidden)] pub fn instance_start_dbus(enabled: bool) {
    if let Some(hooks) = get() {
        (hooks.instance_start_dbus)(enabled);
    }
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[inline]
#[doc(hidden)] pub fn instance_on_relaunch(relaunch: impl Fn() -> bool + Send + 'static) {
    if let Some(hooks) = get() {
        (hooks.instance_on_relaunch)(Box::new(relaunch));
    }
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[inline]
#[doc(hidden)] pub fn instance_launches_waiting() -> bool {
    get().is_some_and(|hooks| (hooks.instance_launches_waiting)())
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[inline]
#[doc(hidden)] pub fn instance_served() {
    if let Some(hooks) = get() {
        (hooks.instance_served)();
    }
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[inline]
#[doc(hidden)] pub fn instance_exited() {
    if let Some(hooks) = get() {
        (hooks.instance_exited)();
    }
}

#[cfg(target_os = "linux")]
#[inline]
#[doc(hidden)] pub fn instance_reopen_done() {
    if let Some(hooks) = get() {
        (hooks.instance_reopen_done)();
    }
}

#[cfg(target_os = "linux")]
#[inline]
#[doc(hidden)] pub fn instance_token_waiting() -> bool {
    get().is_some_and(|hooks| (hooks.instance_token_waiting)())
}

#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)] pub fn instance_raise_front() {
    if let Some(hooks) = get() {
        (hooks.instance_raise_front)();
    }
}

#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)] pub fn instance_released(pid: u32) -> bool {
    get().is_none_or(|hooks| (hooks.instance_released)(pid))
}

#[inline]
#[doc(hidden)] pub fn instance_handed_token(own: Option<String>) -> Option<String> {
    if let Some(hooks) = get() {
        return (hooks.instance_handed_token)(own);
    }
    own
}

#[inline]
#[doc(hidden)] pub fn incoming_prepare() {
    if let Some(hooks) = get() {
        (hooks.incoming_prepare)();
    }
}

#[doc(hidden)] pub fn incoming_listen<S: 'static>(app: &crate::app::App<S>) -> IncomingListeners {
    let urls = app.on_open_url.map(|hook| -> crate::app::service::Sink<String> {
        let handle = app.handle();
        Arc::new(move |url: String| {
            handle.update(move |s, tx| {
                #[cfg(feature = "hot")]
                crate::app::tooling_hooks::patched_or_original!(
                    "on_open_url",
                    hook,
                    s,
                    url.as_str(),
                    tx
                );
                #[cfg(not(feature = "hot"))]
                hook(s, &url, tx);
            });
        })
    });
    let files = app.on_open_files.map(|hook| -> crate::app::service::Sink<Vec<PathBuf>> {
        let handle = app.handle();
        Arc::new(move |paths: Vec<PathBuf>| {
            handle.update(move |s, tx| {
                #[cfg(feature = "hot")]
                crate::app::tooling_hooks::patched_or_original!(
                    "on_open_files",
                    hook,
                    s,
                    paths.as_slice(),
                    tx
                );
                #[cfg(not(feature = "hot"))]
                hook(s, &paths, tx);
            });
        })
    });
    let sinks = IncomingSinks {
        shared_core: app.shared.core.clone(),
        urls,
        files,
        args: app.on_open_args.is_some(),
        spotlight: app.on_spotlight_open.is_some(),
        shares: app.on_share.is_some(),
    };
    let _shell = get().map(|hooks| (hooks.incoming_listen)(sinks));
    let _services = crate::app::service::listen(app);
    IncomingListeners { _shell, _services }
}

#[inline]
#[doc(hidden)] pub fn incoming_settle() {
    if let Some(hooks) = get() {
        (hooks.incoming_settle)();
    }
}

#[inline]
#[doc(hidden)] pub fn session_lock_connect(wake: Arc<dyn Fn() + Send + Sync>) {
    if let Some(hooks) = get() {
        (hooks.session_lock_connect)(wake);
    }
}

#[inline]
#[doc(hidden)] pub fn session_lock_set_supported(supported: bool) {
    if let Some(hooks) = get() {
        (hooks.session_lock_set_supported)(supported);
    }
}

#[inline]
#[doc(hidden)] pub fn session_lock_drain() -> Vec<HubCommand> {
    if let Some(hooks) = get() {
        return (hooks.session_lock_drain)();
    }
    Vec::new()
}

#[inline]
#[doc(hidden)] pub fn session_lock_disconnect() {
    if let Some(hooks) = get() {
        (hooks.session_lock_disconnect)();
    }
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
#[inline]
#[doc(hidden)] pub fn taskbar_apply_to_window(window: &winit::window::Window, state: Taskbar) {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        (hooks.taskbar_apply_to_window)(window, state);
    }
    #[cfg(not(feature = "desktop-shell"))]
    let _ = (window, state);
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[inline]
#[doc(hidden)] pub fn taskbar_remove_window(window: &winit::window::Window) {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        (hooks.taskbar_remove_window)(window);
    }
    #[cfg(not(feature = "desktop-shell"))]
    let _ = window;
}

#[cfg(target_os = "linux")]
#[inline]
#[doc(hidden)] pub fn taskbar_register_window_app_id(window_id: u64, app_id: &str) {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        (hooks.taskbar_register_window_app_id)(window_id, app_id);
    }
    #[cfg(not(feature = "desktop-shell"))]
    let _ = (window_id, app_id);
}

/// Registers the lazy Windows system-material platform-hook bootstrap callback. The first
/// registration wins.
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[doc(hidden)] pub fn register_windows_material_bootstrap(boot: fn()) {
    WINDOWS_MATERIAL_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers the Windows system-material platform callbacks. The first registration wins.
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[doc(hidden)] pub fn register_windows_material_hooks(hooks: WindowsMaterialHooks) {
    WINDOWS_MATERIAL_HOOKS.get_or_init(|| hooks);
}

#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[inline]
#[doc(hidden)] pub fn system_material_windows_advanced_effects_if_started() -> Option<bool> {
    (WINDOWS_MATERIAL_HOOKS.get()?.advanced_effects_if_started)()
}

#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[inline]
#[doc(hidden)] pub fn system_material_windows_notify_wm_setting_change() {
    if let Some(hooks) = WINDOWS_MATERIAL_HOOKS.get() {
        (hooks.notify_wm_setting_change)();
    }
}

#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[inline]
#[doc(hidden)] pub fn system_material_windows_overlay_no_layered() -> bool {
    if let Some(hooks) = WINDOWS_MATERIAL_HOOKS.get() {
        return (hooks.overlay_no_layered)();
    }
    system_material_windows_overlay_no_layered_cold()
}

#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[cold]
#[inline(never)]
fn system_material_windows_overlay_no_layered_cold() -> bool {
    if WINDOWS_MATERIAL_BOOTSTRAP.get().is_none() {
        rune_runtime::runtime::host_hooks::ensure_el_hooks();
    }
    if let Some(boot) = WINDOWS_MATERIAL_BOOTSTRAP.get() {
        boot();
    }
    WINDOWS_MATERIAL_HOOKS
        .get()
        .is_some_and(|hooks| (hooks.overlay_no_layered)())
}

#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[inline]
#[doc(hidden)] pub fn system_material_set_policy_waker(waker: crate::Waker) {
    if let Some(hooks) = get() {
        (hooks.system_material_set_policy_waker)(waker);
    }
}

#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[inline]
#[doc(hidden)] pub fn system_material_windows_current_policy() -> EffectsPolicy {
    if let Some(hooks) = get() {
        return (hooks.system_material_windows_current_policy)();
    }
    EffectsPolicy {
        advanced_effects: false,
        energy_saver: false,
        composition_effects: false,
        high_contrast: false,
        remote_session: false,
    }
}

#[cfg(target_os = "macos")]
#[inline]
#[doc(hidden)] pub fn system_material_present_draws(rt: &RuntimeCore) -> (&[MaterialDraw], f32) {
    if let Some(hooks) = get() {
        return (hooks.system_material_present_draws)(rt);
    }
    (&[], rt.window_scale())
}

#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[inline]
#[doc(hidden)] pub fn system_material_windows_update(
    materials: &mut WindowsMaterials,
    hwnd: Option<isize>,
    frame: WindowsMaterialFrame,
    found: bool,
    handover: Option<&mut Handover>,
) -> bool {
    materials.update(hwnd, frame, found, handover)
}

#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[inline]
#[doc(hidden)] pub fn system_material_windows_present_draws(rt: &RuntimeCore) -> &[MaterialDraw] {
    if let Some(hooks) = get() {
        return (hooks.system_material_windows_present_draws)(rt);
    }
    &[]
}

#[inline]
#[doc(hidden)] pub fn system_material_announce(hook: &mut Option<OnMaterials>, rt: &RuntimeCore) {
    if hook.is_none() {
        return;
    }
    if let Some(hooks) = get() {
        (hooks.system_material_announce)(hook, rt);
    }
}

#[inline]
#[doc(hidden)] pub fn native_view_present_draws(rt: &RuntimeCore) -> (&[NativeViewDraw], f32) {
    if let Some(hooks) = get() {
        return (hooks.native_view_present_draws)(rt);
    }
    (&[], rt.window_scale())
}
