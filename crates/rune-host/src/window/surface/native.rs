//! What a window holds per OS: on macOS its display link, present hook, panel and native
//! views; on Linux desktops its activation helper; on Windows its first-frame cloak; elsewhere
//! nothing.

#[cfg(target_os = "macos")]
use std::sync::Arc;

/// Per-report wheel metadata carried alongside buffered macOS momentum deltas.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct MomentumWheelMeta {
    #[doc(hidden)] pub source: winit::event::MouseScrollSource,
    #[doc(hidden)] pub inverted: Option<bool>,
    #[doc(hidden)] pub mods: winit::keyboard::ModifiersState,
}

/// Dropped before the surface and the window, so its AppKit observers and views go while both
/// still exist.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub struct Native {
    #[doc(hidden)] pub pacing: Option<crate::platform::display_link::DisplayLink>,
    /// Display-aligned resampling queue for post-lift AppKit trackpad momentum reports.
    #[doc(hidden)] pub momentum_pace: crate::input::momentum_pace::MomentumPacer<MomentumWheelMeta>,
    /// Reports when each drawable reached the screen, while tracing or for `shadow`.
    #[doc(hidden)] pub present: Option<crate::frame::present_time::metal::LayerHook>,
    /// The log `present` and `shadow` report to (traced, or an untraced one that only re-samples
    /// the shadow), kept for the window's life: a surface replaced after a device loss attaches
    /// the new hook to the same log, so the shadow keeps re-sampling.
    #[doc(hidden)] pub present_log: Option<Arc<crate::frame::present_time::metal::Log>>,
    /// Re-samples a transparent window's system shadow once its new pixels land.
    #[doc(hidden)] pub shadow: Option<crate::platform::macos::window_shape::Shadow>,
    /// Holds `NSWindow.contentAspectRatio` across AppKit live-resize notifications.
    #[doc(hidden)] pub aspect_ratio: crate::platform::macos::AspectRatio,
    /// Active AppKit `NSApplication` user-attention request ID, cancelled on replacement,
    /// `request_attention(None)` / `flash(false)`, hide, or drop.
    #[doc(hidden)] pub attention: crate::platform::macos::attention::UserAttention,
    /// Last opaque `NSWindow.backgroundColor` synced from `RuntimeCore::clear_color()`.
    #[doc(hidden)] pub background_color: crate::platform::macos::background::WindowBackgroundSync,
    #[doc(hidden)] pub panel: Option<crate::platform::macos::Panel>,
    /// Configured in-process `transient_for` parent, attached on show and detached on hide/drop.
    #[doc(hidden)] pub transient_parent: std::sync::Weak<crate::window::handle::NativeWindow>,
    /// `El::system_material` views behind the Metal layer.
    #[doc(hidden)] pub materials: crate::window::shell_hooks::MacosMaterials,
    /// Hosted `El::native_view` containers above the Metal layer.
    #[doc(hidden)] pub native_views: crate::window::shell_hooks::MacosNativeViews,
    /// Core Animation `El::dot_cycle` layers above the Metal layer and below `native_views`.
    #[doc(hidden)] pub dot_cycles: crate::platform::macos::dot_cycle::DotCycleLayers,
    /// Core Animation hard-blinking caret layers above the Metal layer and below `native_views`.
    #[doc(hidden)] pub carets: crate::platform::macos::caret::CaretLayers,
    #[doc(hidden)] pub help: crate::platform::macos::help::NativeHelp,
    /// Tracks whether a macOS cursor sync was deferred during `-[NSWindow inLiveResize]`.
    #[doc(hidden)] pub cursor_sync: crate::window::chrome::platform_sync::MacosCursorSync,
    /// Preserves hover and any started press across same-app key-window blur until deactivation.
    #[doc(hidden)] pub same_app_blur: crate::platform::macos::app_active::SameAppBlur,
    /// Redraws on full screen changes.
    #[doc(hidden)] pub full_screen: crate::window::chrome::mac::FullScreenWatch,
    /// Coalesced observer for screen-parameter and window-screen EDR headroom shifts.
    #[doc(hidden)] pub edr_observer: Option<crate::platform::macos::edr::EdrObserver>,
    /// Fn presses, which winit doesn't send, while the app wants modifier keys.
    #[doc(hidden)] pub fn_key: Option<crate::input::fn_key::FnKey>,
    /// Hardware media keys (`NSEventTypeSystemDefined`), while the app opts into `App::media_keys`.
    #[doc(hidden)] pub media_keys: Option<crate::input::media_keys::MediaKeys>,
    /// The new window's first frames, which may draw before AppKit reports it on screen.
    #[doc(hidden)] pub prime: Prime,
    /// Tracks whether the launch window's first drawable has reached the display, triggering one
    /// immediate uncover redraw if a pre-order-in drawable was skipped or has not displayed yet.
    #[doc(hidden)] pub launch_display: super::LaunchDisplay,
    #[doc(hidden)] pub launch_drawables: super::LaunchDrawables,
    /// Time-bounded 1-shot window suppressing CoreAnimation's self-triggered post-demote expose.
    #[doc(hidden)] pub demote_expose: super::launch_drawables::DemoteExpose,
    /// Whether the layer's `drawableSize` was shrunk to `1×1` while hidden.
    #[doc(hidden)] pub hidden_drawable: super::HiddenDrawable,
    pub(crate) hidden_drawable_drain: super::hidden_drawable::HiddenDrawableDrain,
    /// Deferred `1×1` shrink deadline for a shown, non-minimized window under transient `Cover::System`.
    pub(crate) system_cover_shrink_at: Option<crate::time::Instant>,
    /// Lazy `COPY_SRC` upgrade state preserving `CAMetalLayer.framebufferOnly` (AFBC) at rest.
    #[doc(hidden)] pub copy_src: super::MetalCopySrc,
    /// Dynamic `CompositeAlphaMode::PostMultiplied` state for `El::native_view_under` on opaque windows.
    #[doc(hidden)] pub metal_alpha: super::MetalAlpha,
    /// Coalesced, generation-scoped completion wake for native Metal GPU-slot backpressure.
    #[doc(hidden)] pub slot_wake: super::MetalSlotWake,
    /// Whether the GPU or the CPU renderer draws this window's frames (`window::macos`).
    #[doc(hidden)] pub mode: crate::window::macos::SurfaceMode,
    /// Whether its accessibility adapter waits past Frame 1 flush (`finish_macos_post_frame_setup`).
    #[doc(hidden)] pub a11y_start: A11yStart,
    /// Forgets the window's traffic-light spot.
    #[doc(hidden)] pub _spot: crate::platform::macos::traffic_lights::Spot,
    /// Forgets the window's drag-destination state.
    #[doc(hidden)] pub _drop: Option<crate::platform::macos::drop::DropTarget>,
    /// Keeps `NativeWindow::minimized` synchronized via AppKit miniaturize notifications.
    #[doc(hidden)] pub _miniaturize: Option<crate::platform::macos::MiniaturizeObserver>,
}

/// Upper bound on how long a revealed standard macOS window presumes itself shown while awaiting
/// AppKit's first occlusion callback after order-in (#9708).
#[cfg(any(target_os = "macos", test))]
#[doc(hidden)] pub const REVEAL_PRIME_LIMIT: std::time::Duration = std::time::Duration::from_millis(250);

/// Whether a frame may presume the window on screen before AppKit says so:
/// - `PanelFrames`: two drawn frames for panels/launchers (which drop native AppKit occlusion
///   events) and newly created windows, spent per drawn frame via [`Self::spend`].
/// - `AwaitingOcclusion`: standard non-panel windows revealed via `Win::show`, held across any
///   number of frames until AppKit answers (`stop`) or `REVEAL_PRIME_LIMIT` (250 ms) elapses.
/// - `Steady`: AppKit's occlusion state is authoritative.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Prime {
    PanelFrames { left: u8 },
    AwaitingOcclusion { until: crate::time::Instant },
    Steady,
}

#[cfg(any(target_os = "macos", test))]
impl Prime {
    #[doc(hidden)] pub fn launching() -> Self { Self::panel() }

    /// Presumes a panel/launcher shown for the next two drawn frames.
    #[doc(hidden)] pub fn panel() -> Self { Prime::PanelFrames { left: 2 } }

    /// Presumes the window shown for the next two frames (used when ordering a panel in).
    #[doc(hidden)] pub fn arm(&mut self) { self.arm_panel(); }

    /// Presumes a panel/launcher shown for the next two drawn frames.
    #[doc(hidden)] pub fn arm_panel(&mut self) { *self = Self::panel(); }

    /// Presumes a standard non-panel window shown until AppKit reports occlusion or
    /// `REVEAL_PRIME_LIMIT` elapses.
    #[doc(hidden)] pub fn arm_window(&mut self, now: crate::time::Instant) {
        *self = Prime::AwaitingOcclusion { until: now + REVEAL_PRIME_LIMIT };
    }

    /// Whether the window is presumed shown against `crate::time::now()`.
    #[doc(hidden)] pub fn presumes(self) -> bool {
        match self {
            Prime::PanelFrames { left } => left > 0,
            Prime::AwaitingOcclusion { until } => crate::time::now() < until,
            Prime::Steady => false,
        }
    }

    /// Whether the window is presumed shown at `now`.
    #[doc(hidden)] pub fn presumes_at(self, now: crate::time::Instant) -> bool {
        match self {
            Prime::PanelFrames { left } => left > 0,
            Prime::AwaitingOcclusion { until } => now < until,
            Prime::Steady => false,
        }
    }

    /// A frame drew presuming it shown.
    #[doc(hidden)] pub fn spend(&mut self) {
        if let Prime::PanelFrames { left } = *self {
            *self = if left > 1 { Prime::PanelFrames { left: left - 1 } } else { Prime::Steady };
        }
    }

    #[doc(hidden)] pub fn stop(&mut self) { *self = Prime::Steady; }
}


#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[derive(Default)]
#[doc(hidden)] pub struct Native {
    #[doc(hidden)] pub activator: crate::platform::activation::ActivatorSlot,
    /// Unwatched Wayland seat input serial listener guard kept after frame 1 for self-activation.
    #[doc(hidden)] pub wayland_serial: Option<crate::platform::wayland::serial::wire::SerialGuard>,
    /// Whether the CPU renderer or the GPU draws its frames (`linux::cpu_frame`).
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub mode: crate::window::linux::handover::SurfaceMode,
    /// Whether its accessibility adapter waits for the first frame (`Host::a11y_after_frame`).
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub a11y_start: A11yStart,
    /// Lazy `wl_data_device` binding state machine (pre-first-frame, bound, teardown grace, unavailable).
    #[doc(hidden)] pub drop_binding: crate::platform::wayland::drop::binding::State,
    #[doc(hidden)] pub drop_seq: crate::machine::Seq,
    /// Unregisters the window's Wayland drop target before the window's `wl_surface` drops.
    #[doc(hidden)] pub drop_target: Option<crate::platform::wayland::drop::DropTarget>,
    /// The display's `wl_data_device` held for the clipboard where it has no data-control (GNOME).
    #[doc(hidden)] pub clipboard_hold: Option<crate::platform::wayland::drop::ClipboardHold>,
    /// Unwatched Wayland press/touch serial listener guard kept while `drag_out` is mounted or active.
    #[doc(hidden)] pub drag_serial: Option<crate::platform::wayland::serial::wire::SerialGuard>,
    /// Registers an X11 window for `DragItem::within_app` muting and origin-close drag cancel.
    /// Held for its `Drop` implementation.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[allow(dead_code)]
    #[doc(hidden)] pub x11_drag_window: Option<crate::platform::x11::drag_source::WindowGuard>,
    /// Latest X11 XDND position generation dispatched into the runtime for this window.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[doc(hidden)] pub x11_dnd_gen: std::cell::Cell<u64>,
    /// Last `(commit_generation, active_modal)` synced to `set_x11_dnd_offer_interest`.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[doc(hidden)] pub x11_dnd_interest_key: std::cell::Cell<Option<(u64, Option<usize>)>>,
    /// Hosted `El::native_view` containers (X11 child windows or Wayland subsurfaces), dropped
    /// strictly before `window` and its `wl_surface`.
    #[doc(hidden)] pub native_views: crate::window::shell_hooks::LinuxNativeViews,
    /// Per-surface Wayland behind-window blur controller, dropped strictly before `wl_surface`.
    #[doc(hidden)] pub wayland_backdrop: Option<crate::platform::wayland::backdrop::SurfaceBlur>,
    /// Last `wp_color_management_v1` generation synced into `EdrWatch` for this window.
    #[doc(hidden)] pub wayland_color_gen: u64,
    /// Opt-in Wayland same-window SDR <-> HDR10 state and boxed offscreen PQ encode pass.
    #[cfg(feature = "wayland-hdr10")]
    #[doc(hidden)] pub wayland_hdr10: super::wayland_hdr10::WaylandHdr10,
    /// Per-surface Wayland `wp_presentation` feedback handle, dropped strictly before `wl_surface`.
    #[doc(hidden)] pub wayland_present: Option<crate::platform::wayland::presentation::SurfacePresentation>,
    #[doc(hidden)] pub wayland_present_probed: bool,
    /// Wayland: defers clearing the `wl_surface` opaque region (`set_transparent(true)`) until after
    /// the first alpha-format buffer is presented so wlroots recomputes visibility against the new
    /// translucent buffer instead of the previous opaque one (#12140).
    #[doc(hidden)] pub wayland_pending_transparent: bool,
    /// Dynamic translucent alpha and cleared opaque region for `El::native_view_under` on opaque
    /// Wayland `xdg_toplevel` windows.
    #[doc(hidden)] pub wayland_under_alpha: super::under_alpha::WaylandUnderAlpha,
    /// Per-window Wayland `zxdg_imported_v2` / `xdg_dialog_v1` proxies, dropped strictly before
    /// the window's `xdg_toplevel` and `wl_surface`. Held for its `Drop` implementation.
    #[allow(dead_code)]
    #[doc(hidden)] pub wayland_transient: Option<crate::platform::wayland::transient::TransientGuard>,
    /// Paces sub-frame `poll` wakes onto the display's refresh grid (`poll_pace`).
    #[doc(hidden)] pub poll_pace: crate::window::poll_pace::PollPace,
    /// Enforces opt-in `App::ambient_fps` and `App::unfocused_fps` redraw caps (`frame_cap`).
    #[doc(hidden)] pub frame_cap: std::cell::Cell<crate::window::frame_cap::FrameCap>,
    /// Bounds feedbackless non-idle presentation onto one validated refresh deadline (`settle_pace`).
    #[doc(hidden)] pub settle_pace: std::cell::Cell<crate::window::surface::UnpacedPresent>,
    /// `App::float_on_open`: holds fixed size limits until the first paint after the first
    /// frame's compositor callback (`chrome::float_on_open`).
    #[doc(hidden)] pub float_on_open: crate::window::chrome::float_on_open::State,
    /// Whether this window opened without native decorations so Rune draws its caption buttons
    /// and interior resize bands (`titlebar::linux::choose`), decided once at window creation.
    #[doc(hidden)] pub own_frame: bool,
    /// Whether `RUNE_LINUX_FRAME=0` explicitly forced native decorations at window creation,
    /// suppressing the Wayland fallback to Rune's own frame on `DecorationMode::Client`.
    #[doc(hidden)] pub forced_native_frame: bool,
    /// Last `titlebar::linux::desktop_layout_generation()` synced into this window's caption.
    #[doc(hidden)] pub desktop_layout_gen: std::cell::Cell<u64>,
    /// X11: keeps a replacement window created for runtime transparency switching unmapped until
    /// its first frame lands (or `deadline` passes) so no blank frame flashes on screen.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[doc(hidden)] pub x11_pending_show: std::cell::Cell<Option<X11PendingShow>>,
    /// X11: latest validated resize extent waiting to configure the swap chain inside
    /// `WindowFrame::acquire` instead of synchronously inside every `WindowEvent::Resized`.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[doc(hidden)] pub x11_pending_resize: super::configure::PendingSurfaceResize,
}

/// Deferred X11 map state applied once a recreated window's first frame presents.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct X11PendingShow {
    #[doc(hidden)] pub open_as: crate::windows::OpenAs,
    #[doc(hidden)] pub window_level: winit::window::WindowLevel,
    #[doc(hidden)] pub focus: bool,
    #[doc(hidden)] pub deadline: crate::time::Instant,
}

#[cfg(target_os = "windows")]
#[derive(Default)]
#[doc(hidden)] pub struct Native {
    /// Holds a window that's just been shown off screen until its frame lands.
    #[doc(hidden)] pub cloak: crate::platform::win32::Cloak,
    /// The frame without a title bar a window with `App::titlebar` has.
    #[doc(hidden)] pub frame: Option<crate::platform::win32::CustomFrame>,
    /// `WM_SIZING` subclass enforcing a requested content aspect ratio during user drags.
    #[doc(hidden)] pub aspect_ratio: Option<crate::platform::win32::AspectRatio>,
    /// Lightweight `WM_NCHITTEST` subclass for windows without `frame` that have `.window_drag()`.
    #[doc(hidden)] pub drag_regions: Option<crate::platform::win32::DragRegions>,
    /// Tracks the last commit/zoom/fullscreen/motion state synced into Win32 drag hit-testing so
    /// idle and non-committing frames do zero work.
    #[doc(hidden)] pub drag_sync: crate::platform::win32::DragHitSync,
    /// Whether other windows cover it whole, as the last frame that looked found (`look`).
    #[doc(hidden)] pub look: crate::window::win32::look::Look,
    /// Opt-in Win11 `DCompositionWaitForCompositorClock` pacer and `FlipSequentialGuard`.
    #[doc(hidden)] pub compositor_pace: crate::window::win32::compositor_pace::CompositorPace,
    /// Whether its swap chain can take the next frame (`slot`).
    #[doc(hidden)] pub slot: crate::window::win32::slot::Slot,
    /// Per-window off-thread DX12 present worker, lazily spawned on steady-state frames.
    #[doc(hidden)] pub present: crate::frame::present_worker::LazyPresentWorker,
    /// DXGI swap-chain presentation timestamp tracker for `App::on_frame_presented`.
    #[doc(hidden)] pub dxgi_present: crate::window::win32::present_time::DxgiPresentTracker,
    /// Paces sub-frame `poll` wakes onto the display's vblank grid (`poll_pace`).
    #[doc(hidden)] pub poll_pace: crate::window::poll_pace::PollPace,
    /// Enforces opt-in `App::ambient_fps` and `App::unfocused_fps` redraw caps (`frame_cap`).
    #[doc(hidden)] pub frame_cap: std::cell::Cell<crate::window::frame_cap::FrameCap>,
    /// Bounds feedbackless non-idle presentation onto one validated refresh deadline (`settle_pace`).
    #[doc(hidden)] pub settle_pace: std::cell::Cell<crate::window::surface::UnpacedPresent>,
    /// Opt-in Windows 11 `El::system_material` visuals behind the swap chain. Declared before
    /// `mode` so `DesktopWindowTarget` closes before `Handover` drops.
    #[cfg(feature = "windows-system-material")]
    #[doc(hidden)] pub materials: crate::window::shell_hooks::WindowsMaterials,
    /// Hosted `El::native_view` child `HWND` containers and DirectComposition under-visuals.
    /// Declared before `mode` so child `IDCompositionVisual` handles drop before `Handover` drops.
    #[doc(hidden)] pub native_views: crate::window::shell_hooks::WindowsNativeViews,
    /// Lazy owned layered popup `HWND` keeping `El::help` tooltips above native child `HWND`s.
    #[doc(hidden)] pub tooltip: crate::platform::win32::tooltip::HelpTooltip,
    /// `Handover::generation()` that still owes a deferred DirectComposition `native_view_under`
    /// commit when an earlier GPU submission wait suppressed `handover.commit()`.
    #[doc(hidden)] pub under_dcomp_pending_commit: Option<u64>,
    /// Dynamic `CompositeAlphaMode::PreMultiplied` state for `El::native_view_under` on opaque
    /// DirectComposition windows.
    #[doc(hidden)] pub under_alpha: crate::window::win32::alpha::WinUnderAlpha,
    /// Playing clips shown on their own layer under the UI (`video_layer`). Declared before
    /// `mode` so child `IDCompositionVisual` handles drop before `Handover` drops.
    #[cfg(feature = "media")]
    #[doc(hidden)] pub video_layers: crate::window::win32::video_layer::VideoLayers,
    /// Whether the CPU renderer or the GPU draws its frames (`cpu_frame`).
    #[doc(hidden)] pub mode: crate::window::win32::handover::SurfaceMode,
    /// Whether `follow_font_families()` drained a font update during `SurfaceMode::HandingOver`
    /// whose full CPU relayout/repaint is still owed before handing over.
    #[doc(hidden)] pub font_redraw_pending: bool,
    /// Remembered DirectComposition target slot (`topmost`) while an old-generation `Handover`
    /// awaits reconstruction across bounded retries or `0x0` suspension.
    #[doc(hidden)] pub lost_handover_topmost: Option<bool>,
    /// Whether a plain `HWND` GPU swap chain (`SurfaceMode::Gpu`, outside DirectComposition
    /// `Handover`) has presented on this live `HWND`. DXGI forbids subsequent GDI rendering on an
    /// `HWND` after its first plain flip-model present even after swap-chain destruction, so once
    /// latched `Host::give_up_surface` must tear down instead of demoting to `CpuPainter`.
    #[doc(hidden)] pub hwnd_flip_presented: bool,
    /// Whether its accessibility adapter waits for the first frame (`Host::a11y_after_frame`).
    #[doc(hidden)] pub a11y_start: A11yStart,
    /// Opt-in synchronized drag resize state and D3D11 copy-model resources (`resize_sync`).
    #[doc(hidden)] pub resize_sync: crate::window::win32::resize_sync::DragResizeSync,
    /// Revokes the window's OLE drop target and prunes its registry entry when the window goes.
    #[doc(hidden)] pub drop_target: Option<crate::platform::win32::drop_target::DropTarget>,
    /// Per-window `IDirectManipulation` controller for Precision Touchpad scroll inertia and pinch.
    #[doc(hidden)] pub direct_manipulation: Option<crate::platform::win32::direct_manipulation::DirectManipulation>,
    /// Per-window `IFrameworkInputPane` observer and `ITipInvocation` touch-keyboard bridge.
    #[doc(hidden)] pub input_pane: crate::platform::win32::input_pane::InputPaneSlot,
    /// Cached DWM system backdrop state for this live `HWND` (`platform::win32::backdrop`).
    #[doc(hidden)] pub backdrop: crate::platform::win32::backdrop::BackdropTracker,
    /// Last observed maximized state, so maximize/unmaximize transitions re-apply an active DWM
    /// backdrop without touching plain drag-resizes.
    #[doc(hidden)] pub last_maximized: bool,
    /// Windows: latest validated resize extent waiting to configure the swap chain inside
    /// `WindowFrame::acquire` instead of synchronously inside every `WindowEvent::Resized`.
    #[doc(hidden)] pub win32_pending_resize: super::configure::PendingSurfaceResize,
}

/// Whether dispatching a Windows GPU present targets a plain `HWND` flip-model swap chain
/// (`SurfaceMode::Gpu` without `CreateSwapChainForComposition`).
#[cfg(any(target_os = "windows", test))]
#[doc(hidden)] pub const fn is_plain_hwnd_flip_present(
    is_plain_gpu_mode: bool,
    uses_composition_swapchain: bool,
) -> bool {
    is_plain_gpu_mode && !uses_composition_swapchain
}

#[cfg(target_os = "windows")]
impl Native {
    /// Conservatively latches `hwnd_flip_presented` immediately before dispatching a GPU present
    /// on a plain `HWND` flip-model swap chain (`SurfaceMode::Gpu` and not backed by
    /// `CreateSwapChainForComposition`), so a `Present1` that succeeds right before
    /// `DXGI_ERROR_DEVICE_REMOVED` still blocks demoting back to a blank GDI `HWND`.
    #[doc(hidden)] pub fn note_gpu_present_dispatch(
        &mut self,
        surface: Option<&rune_gpu::Surface<'_>>,
    ) -> bool {
        let is_plain_gpu_mode =
            matches!(self.mode, crate::window::win32::handover::SurfaceMode::Gpu);
        if !is_plain_gpu_mode {
            return false;
        }
        if self.hwnd_flip_presented {
            return true;
        }
        let is_composition = surface.is_some_and(rune_gpu::Surface::uses_composition_swapchain);
        let is_plain = is_plain_hwnd_flip_present(is_plain_gpu_mode, is_composition);
        if is_plain {
            self.hwnd_flip_presented = true;
        }
        is_plain
    }

    /// Updates the waitable swap-chain slot, compositor pacer, and (when `is_plain_hwnd_flip`)
    /// latches `hwnd_flip_presented` after a GPU present.
    #[doc(hidden)] pub fn note_gpu_presented(
        &mut self,
        surface: Option<&rune_gpu::Surface<'_>>,
        is_plain_hwnd_flip: bool,
    ) {
        self.slot.presented_surface(surface);
        self.compositor_pace.note_presented(crate::time::now());
        if is_plain_hwnd_flip {
            self.hwnd_flip_presented = true;
        }
    }
}

/// When a window's accessibility adapter is made: with the window (Windows / macOS when an
/// assistive client is active), or after the first frame (Windows/Linux on the next turn; macOS
/// right after `flush_launch_transaction()` in the same startup turn).
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum A11yStart {
    #[default]
    Made,
    AfterFirstFrame,
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
impl A11yStart {
    /// Whether the adapter is still owed, given whether the first frame is up.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    #[doc(hidden)] pub fn owed(self, first_frame_ready: bool) -> bool {
        self == Self::AfterFirstFrame && first_frame_ready
    }

    /// The state once the owed adapter is made: never owed again.
    #[doc(hidden)] pub fn made(self) -> Self {
        Self::Made
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))))]
#[derive(Default)]
#[doc(hidden)] pub struct Native;

#[cfg(test)]
mod prime_tests {
    use std::time::Duration;

    use super::{Prime, REVEAL_PRIME_LIMIT};

    #[test]
    fn awaiting_occlusion_survives_spend_until_stopped_or_expired() {
        let t0 = crate::time::now();
        let mut prime = Prime::Steady;
        assert!(!prime.presumes_at(t0));

        prime.arm_window(t0);
        assert!(prime.presumes_at(t0));
        for _ in 0..10 {
            prime.spend();
        }
        assert!(prime.presumes_at(t0 + (REVEAL_PRIME_LIMIT - Duration::from_millis(1))));
        assert!(!prime.presumes_at(t0 + REVEAL_PRIME_LIMIT));
        assert!(!prime.presumes_at(t0 + REVEAL_PRIME_LIMIT + Duration::from_millis(1)));

        let mut stopped = Prime::Steady;
        stopped.arm_window(t0);
        stopped.stop();
        assert_eq!(stopped, Prime::Steady);
        assert!(!stopped.presumes_at(t0));
    }

    #[test]
    fn panel_frames_expires_after_two_spends_or_stop() {
        let t0 = crate::time::now();
        let mut prime = Prime::Steady;
        prime.arm_panel();
        assert_eq!(prime, Prime::PanelFrames { left: 2 });
        assert!(prime.presumes_at(t0));
        assert!(prime.presumes());
        prime.spend();
        assert_eq!(prime, Prime::PanelFrames { left: 1 });
        assert!(prime.presumes_at(t0 + Duration::from_secs(60)));
        prime.spend();
        assert_eq!(prime, Prime::Steady);
        assert!(!prime.presumes_at(t0));
        prime.spend();
        assert_eq!(prime, Prime::Steady);

        let mut panel = Prime::launching();
        assert_eq!(panel, Prime::PanelFrames { left: 2 });
        panel.stop();
        assert_eq!(panel, Prime::Steady);
        panel.arm();
        assert_eq!(panel, Prime::PanelFrames { left: 2 });
        panel.stop();
        assert_eq!(panel, Prime::Steady);
    }

    #[test]
    fn give_up_plain_hwnd_flip_latch_distinguishes_composition_swapchains() {
        use super::is_plain_hwnd_flip_present;
        assert!(!is_plain_hwnd_flip_present(false, false));
        assert!(!is_plain_hwnd_flip_present(false, true));
        assert!(!is_plain_hwnd_flip_present(true, true));
        assert!(is_plain_hwnd_flip_present(true, false));

        #[cfg(target_os = "windows")]
        {
            let mut native = super::Native::default();
            assert!(!native.hwnd_flip_presented);
            native.note_gpu_presented(None, false);
            assert!(!native.hwnd_flip_presented);
            native.note_gpu_presented(None, true);
            assert!(native.hwnd_flip_presented);
            native.note_gpu_presented(None, false);
            assert!(native.hwnd_flip_presented);
        }
    }
}
