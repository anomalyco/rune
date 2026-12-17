//! Lazy `OnceLock` hook table decoupling `crate::window` from desktop-shell lifecycle modules.
//!
//! Desktop window modules (`event_loop`, `handler`, `handler/lifecycle`, `app_events`,
//! `app_events/exit`, `displays/watch`, `handle`, `startup`, `cpu_first/frame_host/setup`,
//! `host`, `host/any_host/turn`, `host/app`, `host/app/typed`, `host/create`,
//! `host/draw/reacquire`, `host/events`, `host/init`, `host/lifecycle/close`,
//! `host/lifecycle/show`, `host/render/submit`, `host/shared`, `session_lock`, `surface/native`,
//! `macos`, `linux/cpu_frame`, `win32/cpu_frame`, and `win32/cpu_frame/backend`) call through
//! [`WindowShellHooks`] instead of calling `tray`, `handoff`, `desktop_pointer`,
//! `power::PowerWatch`, `open_url::instance`, `open_url::incoming`, `session_lock`, `shortcuts`,
//! `taskbar`, `system_material`, or `native_view` helpers directly. While
//! `window` and those shell modules live in the same crate, the first call lazily invokes
//! `crate::open_url::instance::ensure_window_shell_hooks()`; once `rune-shell` splits out above
//! `rune-host`, the shell crate calls [`register`] directly (or leaves the table unregistered for
//! lean builds).
//!
//! Placed under `window/host/` (desktop-only, keeping `wasm32`, `android`, and `ios` untouched and
//! keeping `crates/rune/src/window/` at its 40-file breadth ceiling) and mounted as
//! `crate::window::shell_hooks`.

#![forbid(unsafe_code)]

use std::sync::{Arc, OnceLock};

#[cfg(any(
    target_os = "macos",
    all(target_os = "windows", feature = "windows-system-material")
))]
use crate::MaterialDraw;
use crate::NativeViewDraw;
// Temporary type-preserving bridge re-exports while these `pub(crate)` handles (and generic
// `open_url::incoming::listen<S>`, whose `Listeners` fields, static inboxes, and native glue
// stay private to `open_url::incoming`) remain in `native_view`, `open_url::incoming`,
// `shortcuts`, and `system_material`; replace with type-erased handles and a non-generic
// `WindowShellHooks` entry once `open_url::incoming` exposes a non-generic sink constructor and
// `rune-shell` splits out.
#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
pub(crate) use crate::native_view::linux::NativeViews as LinuxNativeViews;
#[cfg(target_os = "macos")]
pub(crate) use crate::native_view::macos::NativeViews as MacosNativeViews;
#[cfg(target_os = "windows")]
pub(crate) use crate::native_view::windows::NativeViews as WindowsNativeViews;
pub(crate) use crate::open_url::incoming::{
    Listeners as IncomingListeners, OnOpenArgs, listen as incoming_listen,
};
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
use crate::platform::win32::dcomp_handover::Handover;
use crate::runtime::RuntimeCore;
// Temporary re-exports while these `pub(crate)` items remain in `crate::session_lock`;
// move them here when `session_lock.rs` is lowered.
pub(crate) use crate::session_lock::{HandleState, HubCommand, OnSessionLockEvent};
pub(crate) use crate::shortcuts::Guard as ShortcutsGuard;
#[cfg(target_os = "macos")]
pub(crate) use crate::system_material::macos::Materials as MacosMaterials;
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
use crate::system_material::windows::EffectsPolicy;
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
pub(crate) use crate::system_material::windows::Materials as WindowsMaterials;
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
use crate::window::taskbar_types::Taskbar;
use crate::window::{AnyHost, WakeEvent};
use winit::event_loop::EventLoopProxy;

/// Type-erased event-loop power and session-lock watcher backed by `crate::power::PowerWatch`.
#[cfg(feature = "desktop-shell")]
pub(crate) trait PowerWatcher {
    fn sync(&mut self, hosts: &[Option<Box<dyn AnyHost>>], proxy: &EventLoopProxy<WakeEvent>);
    fn shutdown(&mut self);
}

/// Owned slot holding the lazily-constructed platform power watcher inside `Windows`.
#[derive(Default)]
pub(crate) struct PowerWatch {
    #[cfg(feature = "desktop-shell")]
    inner: Option<Box<dyn PowerWatcher>>,
}

impl PowerWatch {
    /// Starts the platform watcher once any live host registers `App::on_power`, or tears it down
    /// when no live host remains that listens for power events.
    pub(crate) fn sync(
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
    pub(crate) fn shutdown(&mut self) {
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
pub(crate) struct DesktopPointerRunningGuard;

impl Drop for DesktopPointerRunningGuard {
    fn drop(&mut self) {
        desktop_pointer_shutdown();
    }
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
pub(crate) type RelaunchCallback = Box<dyn Fn() -> bool + Send + 'static>;

/// Host-side inputs for updating Windows 11 `El::system_material` activation without exposing
/// `system_material::Mode`, `EffectsPolicy`, or `MaterialInputs` to `window/host/draw`.
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct WindowsMaterialFrame {
    pub(crate) transparent: bool,
    pub(crate) build: Option<u32>,
    pub(crate) swapchain: rune_gpu::Dx12SwapchainKind,
    pub(crate) alpha_mode: Option<rune_gpu::CompositeAlphaMode>,
    pub(crate) cpu_painter: bool,
    pub(crate) renderer_kind: crate::RendererKind,
    pub(crate) device_type: Option<rune_gpu::DeviceType>,
    pub(crate) window_backdrop: crate::WindowBackdrop,
    pub(crate) has_handover: bool,
    pub(crate) composition_topmost: bool,
    pub(crate) has_native_views: bool,
    pub(crate) high_contrast: bool,
}

/// Non-generic callbacks supplied by desktop-shell modules (or a future `rune-shell` crate).
pub(crate) struct WindowShellHooks {
    #[cfg(feature = "desktop-shell")]
    pub(crate) tray_remove_all: fn(),

    #[cfg(feature = "desktop-shell")]
    pub(crate) handoff_drain_prev_pid_asn: fn(),

    #[cfg(feature = "desktop-shell")]
    pub(crate) desktop_pointer_enter_running: fn(bool, Arc<dyn Fn() -> bool + Send + Sync>),

    #[cfg(feature = "desktop-shell")]
    pub(crate) desktop_pointer_drain: fn(),

    #[cfg(feature = "desktop-shell")]
    pub(crate) desktop_pointer_shutdown: fn(),

    #[cfg(all(feature = "desktop-shell", target_os = "linux", feature = "x11"))]
    pub(crate) desktop_pointer_has_active_subscribers: fn() -> bool,

    #[cfg(feature = "desktop-shell")]
    pub(crate) new_power_watch: fn() -> Box<dyn PowerWatcher>,

    pub(crate) instance_start_dbus: fn(bool),

    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    pub(crate) instance_on_relaunch: fn(RelaunchCallback),

    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    pub(crate) instance_launches_waiting: fn() -> bool,

    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    pub(crate) instance_served: fn(),

    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    pub(crate) instance_exited: fn(),

    #[cfg(target_os = "linux")]
    pub(crate) instance_reopen_done: fn(),

    #[cfg(target_os = "linux")]
    pub(crate) instance_token_waiting: fn() -> bool,

    #[cfg(target_os = "windows")]
    pub(crate) instance_raise_front: fn(),

    pub(crate) instance_handed_token: fn(Option<String>) -> Option<String>,

    pub(crate) incoming_prepare: fn(),

    pub(crate) incoming_settle: fn(),

    pub(crate) session_lock_connect: fn(Arc<dyn Fn() + Send + Sync>),

    pub(crate) session_lock_set_supported: fn(bool),

    pub(crate) session_lock_drain: fn() -> Vec<HubCommand>,

    pub(crate) session_lock_disconnect: fn(),

    #[cfg(all(
        feature = "desktop-shell",
        any(target_os = "windows", target_os = "macos", target_os = "linux")
    ))]
    pub(crate) taskbar_apply_to_window: fn(&winit::window::Window, Taskbar),

    #[cfg(all(
        feature = "desktop-shell",
        any(target_os = "macos", target_os = "linux")
    ))]
    pub(crate) taskbar_remove_window: fn(&winit::window::Window),

    #[cfg(all(feature = "desktop-shell", target_os = "linux"))]
    pub(crate) taskbar_register_window_app_id: fn(u64, &str),

    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    pub(crate) system_material_set_policy_waker: fn(crate::Waker),

    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    pub(crate) system_material_windows_current_policy: fn() -> EffectsPolicy,

    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    pub(crate) system_material_windows_update: fn(
        &mut WindowsMaterials,
        Option<isize>,
        WindowsMaterialFrame,
        bool,
        Option<&mut Handover>,
    ) -> bool,

    #[cfg(target_os = "macos")]
    pub(crate) system_material_present_draws: fn(&RuntimeCore) -> (&[MaterialDraw], f32),

    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    pub(crate) system_material_windows_present_draws: fn(&RuntimeCore) -> &[MaterialDraw],

    pub(crate) native_view_present_draws: fn(&RuntimeCore) -> (&[NativeViewDraw], f32),
}

static HOOKS: OnceLock<WindowShellHooks> = OnceLock::new();

/// Registers the window shell callback table. The first registration wins.
pub(crate) fn register(hooks: WindowShellHooks) {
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
    crate::open_url::instance::ensure_window_shell_hooks();
    HOOKS.get()
}

#[inline]
pub(crate) fn tray_remove_all() {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        (hooks.tray_remove_all)();
    }
}

#[inline]
pub(crate) fn handoff_drain_prev_pid_asn() {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        (hooks.handoff_drain_prev_pid_asn)();
    }
}

#[inline]
pub(crate) fn desktop_pointer_enter_running(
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
pub(crate) fn desktop_pointer_drain() {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        (hooks.desktop_pointer_drain)();
    }
}

#[inline]
pub(crate) fn desktop_pointer_shutdown() {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        (hooks.desktop_pointer_shutdown)();
    }
}

#[cfg(all(target_os = "linux", feature = "x11"))]
#[inline]
pub(crate) fn desktop_pointer_has_active_subscribers() -> bool {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        return (hooks.desktop_pointer_has_active_subscribers)();
    }
    false
}

#[inline]
pub(crate) fn instance_start_dbus(enabled: bool) {
    if let Some(hooks) = get() {
        (hooks.instance_start_dbus)(enabled);
    }
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[inline]
pub(crate) fn instance_on_relaunch(relaunch: impl Fn() -> bool + Send + 'static) {
    if let Some(hooks) = get() {
        (hooks.instance_on_relaunch)(Box::new(relaunch));
    }
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[inline]
pub(crate) fn instance_launches_waiting() -> bool {
    get().is_some_and(|hooks| (hooks.instance_launches_waiting)())
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[inline]
pub(crate) fn instance_served() {
    if let Some(hooks) = get() {
        (hooks.instance_served)();
    }
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[inline]
pub(crate) fn instance_exited() {
    if let Some(hooks) = get() {
        (hooks.instance_exited)();
    }
}

#[cfg(target_os = "linux")]
#[inline]
pub(crate) fn instance_reopen_done() {
    if let Some(hooks) = get() {
        (hooks.instance_reopen_done)();
    }
}

#[cfg(target_os = "linux")]
#[inline]
pub(crate) fn instance_token_waiting() -> bool {
    get().is_some_and(|hooks| (hooks.instance_token_waiting)())
}

#[cfg(target_os = "windows")]
#[inline]
pub(crate) fn instance_raise_front() {
    if let Some(hooks) = get() {
        (hooks.instance_raise_front)();
    }
}

#[inline]
pub(crate) fn instance_handed_token(own: Option<String>) -> Option<String> {
    if let Some(hooks) = get() {
        return (hooks.instance_handed_token)(own);
    }
    own
}

#[inline]
pub(crate) fn incoming_prepare() {
    if let Some(hooks) = get() {
        (hooks.incoming_prepare)();
    }
}

#[inline]
pub(crate) fn incoming_settle() {
    if let Some(hooks) = get() {
        (hooks.incoming_settle)();
    }
}

#[inline]
pub(crate) fn session_lock_connect(wake: Arc<dyn Fn() + Send + Sync>) {
    if let Some(hooks) = get() {
        (hooks.session_lock_connect)(wake);
    }
}

#[inline]
pub(crate) fn session_lock_set_supported(supported: bool) {
    if let Some(hooks) = get() {
        (hooks.session_lock_set_supported)(supported);
    }
}

#[inline]
pub(crate) fn session_lock_drain() -> Vec<HubCommand> {
    if let Some(hooks) = get() {
        return (hooks.session_lock_drain)();
    }
    Vec::new()
}

#[inline]
pub(crate) fn session_lock_disconnect() {
    if let Some(hooks) = get() {
        (hooks.session_lock_disconnect)();
    }
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
#[inline]
pub(crate) fn taskbar_apply_to_window(window: &winit::window::Window, state: Taskbar) {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        (hooks.taskbar_apply_to_window)(window, state);
    }
    #[cfg(not(feature = "desktop-shell"))]
    let _ = (window, state);
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[inline]
pub(crate) fn taskbar_remove_window(window: &winit::window::Window) {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        (hooks.taskbar_remove_window)(window);
    }
    #[cfg(not(feature = "desktop-shell"))]
    let _ = window;
}

#[cfg(target_os = "linux")]
#[inline]
pub(crate) fn taskbar_register_window_app_id(window_id: u64, app_id: &str) {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        (hooks.taskbar_register_window_app_id)(window_id, app_id);
    }
    #[cfg(not(feature = "desktop-shell"))]
    let _ = (window_id, app_id);
}

#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[inline]
pub(crate) fn system_material_set_policy_waker(waker: crate::Waker) {
    if let Some(hooks) = get() {
        (hooks.system_material_set_policy_waker)(waker);
    }
}

#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[inline]
pub(crate) fn system_material_windows_current_policy() -> EffectsPolicy {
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
pub(crate) fn system_material_present_draws(rt: &RuntimeCore) -> (&[MaterialDraw], f32) {
    if let Some(hooks) = get() {
        return (hooks.system_material_present_draws)(rt);
    }
    (&[], rt.window_scale())
}

#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[inline]
pub(crate) fn system_material_windows_update(
    materials: &mut WindowsMaterials,
    hwnd: Option<isize>,
    frame: WindowsMaterialFrame,
    found: bool,
    handover: Option<&mut Handover>,
) -> bool {
    get().is_some_and(|hooks| {
        (hooks.system_material_windows_update)(materials, hwnd, frame, found, handover)
    })
}

#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[inline]
pub(crate) fn system_material_windows_present_draws(rt: &RuntimeCore) -> &[MaterialDraw] {
    if let Some(hooks) = get() {
        return (hooks.system_material_windows_present_draws)(rt);
    }
    &[]
}

#[inline]
pub(crate) fn native_view_present_draws(rt: &RuntimeCore) -> (&[NativeViewDraw], f32) {
    if let Some(hooks) = get() {
        return (hooks.native_view_present_draws)(rt);
    }
    (&[], rt.window_scale())
}
