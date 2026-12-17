//! What a window holds per OS: on macOS its display link, present hook, panel and native
//! views; on Linux desktops its activation helper; on Windows its first-frame cloak; elsewhere
//! nothing.

#[cfg(target_os = "macos")]
use std::sync::Arc;

/// Dropped before the surface and the window, so its AppKit observers and views go while both
/// still exist.
#[cfg(target_os = "macos")]
pub(in crate::window) struct Native {
    pub(in crate::window) pacing: Option<crate::platform::display_link::DisplayLink>,
    /// Reports when each drawable reached the screen, while tracing or for `shadow`.
    pub(in crate::window) present: Option<crate::frame::present_time::metal::LayerHook>,
    /// The log `present` and `shadow` report to (traced, or an untraced one that only re-samples
    /// the shadow), kept for the window's life: a surface replaced after a device loss attaches
    /// the new hook to the same log, so the shadow keeps re-sampling.
    pub(in crate::window) present_log: Option<Arc<crate::frame::present_time::metal::Log>>,
    /// Re-samples a transparent window's system shadow once its new pixels land.
    pub(in crate::window) shadow: Option<crate::platform::macos::window_shape::Shadow>,
    /// Holds `NSWindow.contentAspectRatio` across AppKit live-resize notifications.
    pub(in crate::window) aspect_ratio: crate::platform::macos::AspectRatio,
    /// Active AppKit `NSApplication` user-attention request ID, cancelled on replacement,
    /// `request_attention(None)` / `flash(false)`, hide, or drop.
    pub(in crate::window) attention: crate::platform::macos::attention::UserAttention,
    /// Last opaque `NSWindow.backgroundColor` synced from `RuntimeCore::clear_color()`.
    pub(in crate::window) background_color: crate::platform::macos::background::WindowBackgroundSync,
    pub(in crate::window) panel: Option<crate::platform::macos::Panel>,
    /// `El::system_material` views behind the Metal layer.
    pub(in crate::window) materials: crate::window::shell_hooks::MacosMaterials,
    /// Hosted `El::native_view` containers above the Metal layer.
    pub(in crate::window) native_views: crate::window::shell_hooks::MacosNativeViews,
    /// Core Animation `El::dot_cycle` layers above the Metal layer and below `native_views`.
    pub(in crate::window) dot_cycles: crate::platform::macos::dot_cycle::DotCycleLayers,
    pub(in crate::window) help: crate::platform::macos::help::NativeHelp,
    /// Tracks whether a macOS cursor sync was deferred during `-[NSWindow inLiveResize]`.
    pub(in crate::window) cursor_sync: crate::window::chrome::platform_sync::MacosCursorSync,
    /// Redraws on full screen changes.
    pub(in crate::window) full_screen: crate::window::chrome::mac::FullScreenWatch,
    /// Coalesced observer for screen-parameter and window-screen EDR headroom shifts.
    pub(in crate::window) edr_observer: Option<crate::platform::macos::edr::EdrObserver>,
    /// Fn presses, which winit doesn't send, while the app wants modifier keys.
    pub(in crate::window) fn_key: Option<crate::input::fn_key::FnKey>,
    /// Hardware media keys (`NSEventTypeSystemDefined`), while the app opts into `App::media_keys`.
    pub(in crate::window) media_keys: Option<crate::input::media_keys::MediaKeys>,
    /// The new window's first frames, which may draw before AppKit reports it on screen.
    pub(in crate::window) prime: Prime,
    /// Tracks whether the launch window's first drawable has reached the display, triggering one
    /// immediate uncover redraw if a pre-order-in drawable was skipped or has not displayed yet.
    pub(in crate::window) launch_display: super::LaunchDisplay,
    pub(in crate::window) launch_drawables: super::LaunchDrawables,
    /// Time-bounded 1-shot window suppressing CoreAnimation's self-triggered post-demote expose.
    pub(in crate::window) demote_expose: super::launch_drawables::DemoteExpose,
    /// Whether the layer's `drawableSize` was shrunk to `1×1` while hidden.
    pub(in crate::window) hidden_drawable: super::HiddenDrawable,
    /// Lazy `COPY_SRC` upgrade state preserving `CAMetalLayer.framebufferOnly` (AFBC) at rest.
    pub(in crate::window) copy_src: super::MetalCopySrc,
    /// Dynamic `CompositeAlphaMode::PostMultiplied` state for `El::native_view_under` on opaque windows.
    pub(in crate::window) metal_alpha: super::MetalAlpha,
    /// Coalesced, generation-scoped completion wake for native Metal GPU-slot backpressure.
    pub(in crate::window) slot_wake: super::MetalSlotWake,
    /// Whether the GPU or the CPU renderer draws this window's frames (`window::macos`).
    pub(in crate::window) mode: crate::window::macos::SurfaceMode,
    /// Whether its accessibility adapter waits past Frame 1 flush (`finish_macos_post_frame_setup`).
    pub(in crate::window) a11y_start: A11yStart,
    /// Forgets the window's traffic-light spot.
    pub(in crate::window) _spot: crate::platform::macos::traffic_lights::Spot,
    /// Forgets the window's drag-destination state.
    pub(in crate::window) _drop: Option<crate::platform::macos::drop::DropTarget>,
    /// Keeps `NativeWindow::minimized` synchronized via AppKit miniaturize notifications.
    pub(in crate::window) _miniaturize: Option<crate::platform::macos::MiniaturizeObserver>,
}

/// Whether a frame may presume the window on screen before AppKit says so: `Host::try_create`'s
/// frame, a panel ordered in (`Win::show`, an overlay's show), and one follow-up do, since the
/// window reaches the screen with that turn's Core Animation commit. Once AppKit answers, or the
/// window leaves the screen, none does.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Prime {
    Launching { left: u8 },
    Steady,
}

#[cfg(target_os = "macos")]
impl Prime {
    pub(in crate::window) fn launching() -> Self { Prime::Launching { left: 2 } }

    /// Presumes the window shown for the next two frames (used when ordering a panel in).
    pub(crate) fn arm(&mut self) { *self = Self::launching(); }

    pub(crate) fn presumes(self) -> bool { matches!(self, Prime::Launching { .. }) }

    /// A frame drew presuming it shown.
    pub(crate) fn spend(&mut self) {
        if let Prime::Launching { left } = *self {
            *self = if left > 1 { Prime::Launching { left: left - 1 } } else { Prime::Steady };
        }
    }

    pub(crate) fn stop(&mut self) { *self = Prime::Steady; }
}

#[cfg(all(test, target_os = "macos"))]
#[path = "native_tests.rs"]
mod tests;

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[derive(Default)]
pub(in crate::window) struct Native {
    pub(in crate::window) activator: crate::platform::activation::ActivatorSlot,
    /// Unwatched Wayland seat input serial listener guard kept after frame 1 for self-activation.
    pub(in crate::window) wayland_serial: Option<crate::platform::wayland::serial::wire::SerialGuard>,
    /// Whether the CPU renderer or the GPU draws its frames (`linux::cpu_frame`).
    #[cfg(target_os = "linux")]
    pub(in crate::window) mode: crate::window::linux::handover::SurfaceMode,
    /// Whether its accessibility adapter waits for the first frame (`Host::a11y_after_frame`).
    #[cfg(target_os = "linux")]
    pub(in crate::window) a11y_start: A11yStart,
    /// Lazy `wl_data_device` binding state machine (pre-first-frame, bound, teardown grace, unavailable).
    pub(in crate::window) drop_binding: crate::platform::wayland::drop::binding::State,
    pub(in crate::window) drop_seq: crate::machine::Seq,
    /// Unregisters the window's Wayland drop target before the window's `wl_surface` drops.
    pub(in crate::window) drop_target: Option<crate::platform::wayland::drop::DropTarget>,
    /// The display's `wl_data_device` held for the clipboard where it has no data-control (GNOME).
    pub(in crate::window) clipboard_hold: Option<crate::platform::wayland::drop::ClipboardHold>,
    /// Unwatched Wayland press/touch serial listener guard kept while `drag_out` is mounted or active.
    pub(in crate::window) drag_serial: Option<crate::platform::wayland::serial::wire::SerialGuard>,
    /// Registers an X11 window for `DragItem::within_app` muting and origin-close drag cancel.
    /// Held for its `Drop` implementation.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[allow(dead_code)]
    pub(in crate::window) x11_drag_window: Option<crate::platform::x11::drag_source::WindowGuard>,
    /// Hosted `El::native_view` containers (X11 child windows or Wayland subsurfaces), dropped
    /// strictly before `window` and its `wl_surface`.
    pub(in crate::window) native_views: crate::window::shell_hooks::LinuxNativeViews,
    /// Per-surface Wayland behind-window blur controller, dropped strictly before `wl_surface`.
    pub(in crate::window) wayland_backdrop: Option<crate::platform::wayland::backdrop::SurfaceBlur>,
    /// Per-surface Wayland `wp_presentation` feedback handle, dropped strictly before `wl_surface`.
    pub(in crate::window) wayland_present: Option<crate::platform::wayland::presentation::SurfacePresentation>,
    pub(in crate::window) wayland_present_probed: bool,
    /// Per-window Wayland `zxdg_imported_v2` / `xdg_dialog_v1` proxies, dropped strictly before
    /// the window's `xdg_toplevel` and `wl_surface`. Held for its `Drop` implementation.
    #[allow(dead_code)]
    pub(in crate::window) wayland_transient: Option<crate::platform::wayland::transient::TransientGuard>,
    /// Paces sub-frame `poll` wakes onto the display's refresh grid (`poll_pace`).
    pub(in crate::window) poll_pace: crate::window::poll_pace::PollPace,
    /// Enforces opt-in `App::ambient_fps` and `App::unfocused_fps` redraw caps (`frame_cap`).
    pub(in crate::window) frame_cap: std::cell::Cell<crate::window::frame_cap::FrameCap>,
    /// Bounds feedbackless non-idle presentation onto one validated refresh deadline (`settle_pace`).
    pub(in crate::window) settle_pace: std::cell::Cell<crate::window::surface::UnpacedPresent>,
    /// `App::float_on_open`: holds fixed size limits until the first paint after the first
    /// frame's compositor callback (`chrome::float_on_open`).
    pub(in crate::window) float_on_open: crate::window::chrome::float_on_open::State,
    /// Whether this window opened without native decorations so Rune draws its caption buttons
    /// and interior resize bands (`titlebar::linux::choose`), decided once at window creation.
    pub(in crate::window) own_frame: bool,
    /// Last `titlebar::linux::desktop_layout_generation()` synced into this window's caption.
    pub(in crate::window) desktop_layout_gen: std::cell::Cell<u64>,
    /// X11: keeps a replacement window created for runtime transparency switching unmapped until
    /// its first frame lands (or `deadline` passes) so no blank frame flashes on screen.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    pub(in crate::window) x11_pending_show: std::cell::Cell<Option<X11PendingShow>>,
    /// X11: latest validated resize extent waiting to configure the swap chain inside
    /// `WindowFrame::acquire` instead of synchronously inside every `WindowEvent::Resized`.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    pub(in crate::window) x11_pending_resize: super::configure::PendingSurfaceResize,
}

/// Deferred X11 map state applied once a recreated window's first frame presents.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[derive(Clone, Copy)]
pub(in crate::window) struct X11PendingShow {
    pub(in crate::window) open_as: crate::windows::OpenAs,
    pub(in crate::window) window_level: winit::window::WindowLevel,
    pub(in crate::window) focus: bool,
    pub(in crate::window) deadline: crate::time::Instant,
}

#[cfg(target_os = "windows")]
#[derive(Default)]
pub(in crate::window) struct Native {
    /// Holds a window that's just been shown off screen until its frame lands.
    pub(in crate::window) cloak: crate::platform::win32::Cloak,
    /// The frame without a title bar a window with `App::titlebar` has.
    pub(in crate::window) frame: Option<crate::platform::win32::CustomFrame>,
    /// `WM_SIZING` subclass enforcing a requested content aspect ratio during user drags.
    pub(in crate::window) aspect_ratio: Option<crate::platform::win32::AspectRatio>,
    /// Lightweight `WM_NCHITTEST` subclass for windows without `frame` that have `.window_drag()`.
    pub(in crate::window) drag_regions: Option<crate::platform::win32::DragRegions>,
    /// Tracks the last commit/zoom/fullscreen/motion state synced into Win32 drag hit-testing so
    /// idle and non-committing frames do zero work.
    pub(in crate::window) drag_sync: crate::platform::win32::DragHitSync,
    /// Whether other windows cover it whole, as the last frame that looked found (`look`).
    pub(in crate::window) look: crate::window::win32::look::Look,
    /// Opt-in Win11 `DCompositionWaitForCompositorClock` pacer and `FlipSequentialGuard`.
    pub(in crate::window) compositor_pace: crate::window::win32::compositor_pace::CompositorPace,
    /// Whether its swap chain can take the next frame (`slot`).
    pub(in crate::window) slot: crate::window::win32::slot::Slot,
    /// DXGI swap-chain presentation timestamp tracker for `App::on_frame_presented`.
    pub(in crate::window) dxgi_present: crate::window::win32::present_time::DxgiPresentTracker,
    /// Paces sub-frame `poll` wakes onto the display's vblank grid (`poll_pace`).
    pub(in crate::window) poll_pace: crate::window::poll_pace::PollPace,
    /// Enforces opt-in `App::ambient_fps` and `App::unfocused_fps` redraw caps (`frame_cap`).
    pub(in crate::window) frame_cap: std::cell::Cell<crate::window::frame_cap::FrameCap>,
    /// Bounds feedbackless non-idle presentation onto one validated refresh deadline (`settle_pace`).
    pub(in crate::window) settle_pace: std::cell::Cell<crate::window::surface::UnpacedPresent>,
    /// Opt-in Windows 11 `El::system_material` visuals behind the swap chain. Declared before
    /// `mode` so `DesktopWindowTarget` closes before `Handover` drops.
    #[cfg(feature = "windows-system-material")]
    pub(in crate::window) materials: crate::window::shell_hooks::WindowsMaterials,
    /// Hosted `El::native_view` child `HWND` containers and DirectComposition under-visuals.
    /// Declared before `mode` so child `IDCompositionVisual` handles drop before `Handover` drops.
    pub(in crate::window) native_views: crate::window::shell_hooks::WindowsNativeViews,
    /// `Handover::generation()` that still owes a deferred DirectComposition `native_view_under`
    /// commit when an earlier GPU submission wait suppressed `handover.commit()`.
    pub(in crate::window) under_dcomp_pending_commit: Option<u64>,
    /// Dynamic `CompositeAlphaMode::PreMultiplied` state for `El::native_view_under` on opaque
    /// DirectComposition windows.
    pub(in crate::window) under_alpha: crate::window::win32::alpha::WinUnderAlpha,
    /// Playing clips shown on their own layer under the UI (`video_layer`). Declared before
    /// `mode` so child `IDCompositionVisual` handles drop before `Handover` drops.
    #[cfg(feature = "media")]
    pub(in crate::window) video_layers: crate::window::win32::video_layer::VideoLayers,
    /// Whether the CPU renderer or the GPU draws its frames (`cpu_frame`).
    pub(in crate::window) mode: crate::window::win32::handover::SurfaceMode,
    /// Remembered DirectComposition target slot (`topmost`) while an old-generation `Handover`
    /// awaits reconstruction across bounded retries or `0x0` suspension.
    pub(in crate::window) lost_handover_topmost: Option<bool>,
    /// Whether its accessibility adapter waits for the first frame (`Host::a11y_after_frame`).
    pub(in crate::window) a11y_start: A11yStart,
    /// Opt-in synchronized drag resize state and D3D11 copy-model resources (`resize_sync`).
    pub(in crate::window) resize_sync: crate::window::win32::resize_sync::DragResizeSync,
    /// Revokes the window's OLE drop target and prunes its registry entry when the window goes.
    pub(in crate::window) drop_target: Option<crate::platform::win32::drop_target::DropTarget>,
    /// Per-window `IDirectManipulation` controller for Precision Touchpad scroll inertia and pinch.
    pub(in crate::window) direct_manipulation: Option<crate::platform::win32::direct_manipulation::DirectManipulation>,
    /// Per-window `IFrameworkInputPane` observer and `ITipInvocation` touch-keyboard bridge.
    pub(in crate::window) input_pane: crate::platform::win32::input_pane::InputPaneSlot,
    /// Cached DWM system backdrop state for this live `HWND` (`platform::win32::backdrop`).
    pub(in crate::window) backdrop: crate::platform::win32::backdrop::BackdropTracker,
    /// Last observed maximized state, so maximize/unmaximize transitions re-apply an active DWM
    /// backdrop without touching plain drag-resizes.
    pub(in crate::window) last_maximized: bool,
    /// Windows: latest validated resize extent waiting to configure the swap chain inside
    /// `WindowFrame::acquire` instead of synchronously inside every `WindowEvent::Resized`.
    pub(in crate::window) win32_pending_resize: super::configure::PendingSurfaceResize,
}

/// When a window's accessibility adapter is made: with the window (Windows / macOS when an
/// assistive client is active), or after the first frame (Windows/Linux on the next turn; macOS
/// right after `flush_launch_transaction()` in the same startup turn).
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::window) enum A11yStart {
    #[default]
    Made,
    AfterFirstFrame,
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
impl A11yStart {
    /// Whether the adapter is still owed, given whether the first frame is up.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(in crate::window) fn owed(self, first_frame_ready: bool) -> bool {
        self == Self::AfterFirstFrame && first_frame_ready
    }

    /// The state once the owed adapter is made: never owed again.
    pub(in crate::window) fn made(self) -> Self {
        Self::Made
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))))]
#[derive(Default)]
pub(in crate::window) struct Native;
