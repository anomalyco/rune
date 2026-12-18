//! Placement and input policy for native overlays. Coordinates inside a display are points.

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::window::shell_hooks::OnMaterials;
use crate::{Align, Cx, El, ScreenEdge};
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[doc(hidden)] pub type OnMaterials = Box<dyn FnMut(crate::app::shell_hooks::MaterialFrame<'_>)>;

#[path = "configured.rs"]
mod configured;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[doc(hidden)] pub enum DisplayIdInner {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    Monitor {
        handle: winit::monitor::MonitorHandle,
        native: Option<NativeDisplayId>,
    },
    Synthetic(u64),
}

/// An opaque display identity, valid for this event-loop session. Obtain it from `Display::id`,
/// or construct deterministic synthetic identities for tests with [`DisplayId::from_raw`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DisplayId(#[doc(hidden)] pub DisplayIdInner);

/// Native display identity. Windows handles retain their full pointer width.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NativeDisplayId {
    MacOS(u32), Windows(isize),
    /// winit identifies X11 monitors by RandR CRTC. Output IDs can also be targeted below.
    X11Crtc(u32), X11Output(u32),
    /// Registry-global wl_output name, not a client-local protocol object ID.
    Wayland(u32),
}

impl NativeDisplayId {
    #[inline]
    const fn raw_u64(self) -> u64 {
        match self {
            Self::MacOS(n) | Self::X11Crtc(n) | Self::X11Output(n) | Self::Wayland(n) => n as u64,
            Self::Windows(n) => n as u64,
        }
    }

    #[inline]
    #[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
    #[doc(hidden)] pub const fn virtual_id(self) -> i64 {
        match self {
            Self::MacOS(n) | Self::X11Crtc(n) | Self::X11Output(n) | Self::Wayland(n) => n as i64,
            Self::Windows(n) => n as i64,
        }
    }
}

impl DisplayId {
    /// Constructs a synthetic [`DisplayId`] from a caller-chosen raw integer, for unit tests and
    /// headless virtual displays.
    ///
    /// Synthetic IDs compare equal when built with the same `raw` value, never compare equal to
    /// a live OS monitor's [`DisplayId`], and resolve by numeric ID against headless virtual
    /// displays when wrapped in [`DisplayTarget::Id`]. Passing a synthetic ID to a live native
    /// event loop matches no connected monitor (falling back to primary or reporting the output
    /// gone, just like a disconnected display).
    #[inline]
    pub const fn from_raw(raw: u64) -> Self {
        Self(DisplayIdInner::Synthetic(raw))
    }

    /// Underlying numeric identifier, when present: the raw value for [`DisplayId::from_raw`],
    /// or the platform native identifier's raw integer on desktop platforms (`None` on platforms
    /// without a numeric native display ID).
    #[inline]
    pub const fn raw(&self) -> Option<u64> {
        match &self.0 {
            DisplayIdInner::Synthetic(id) => Some(*id),
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            DisplayIdInner::Monitor { native: Some(native), .. } => Some((*native).raw_u64()),
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            DisplayIdInner::Monitor { native: None, .. } => None,
        }
    }

    /// The underlying OS native display identity, when this [`DisplayId`] comes from a live
    /// desktop monitor. Synthetic IDs from [`DisplayId::from_raw`] return `None`.
    #[inline]
    pub const fn native_id(&self) -> Option<NativeDisplayId> {
        match &self.0 {
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            DisplayIdInner::Monitor { native, .. } => *native,
            DisplayIdInner::Synthetic(_) => None,
        }
    }

    /// The live winit monitor handle, when this [`DisplayId`] came from an OS monitor.
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn monitor(&self) -> Option<&winit::monitor::MonitorHandle> {
        match &self.0 {
            DisplayIdInner::Monitor { handle, .. } => Some(handle),
            DisplayIdInner::Synthetic(_) => None,
        }
    }

    /// The raw identifier when this [`DisplayId`] was constructed via [`DisplayId::from_raw`].
    #[inline]
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub const fn synthetic_id(&self) -> Option<u64> {
        match &self.0 {
            DisplayIdInner::Synthetic(id) => Some(*id),
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            DisplayIdInner::Monitor { .. } => None,
        }
    }

    /// Numeric display ID for headless virtual-desktop matching (`VirtualDisplay::id`): matches
    /// either a synthetic ID or a live monitor's native ID.
    #[inline]
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android", not(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
    #[doc(hidden)] pub fn virtual_id(&self) -> Option<i64> {
        match &self.0 {
            DisplayIdInner::Synthetic(id) => i64::try_from(*id).ok(),
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            DisplayIdInner::Monitor { native, .. } => (*native).map(NativeDisplayId::virtual_id),
        }
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn from_monitor(monitor: winit::monitor::MonitorHandle, _wayland: bool) -> Self {
        #[cfg(target_os = "macos")]
        let native = { use winit::platform::macos::MonitorHandleExtMacOS; Some(NativeDisplayId::MacOS(monitor.native_id())) };
        #[cfg(target_os = "windows")]
        let native = { use winit::platform::windows::MonitorHandleExtWindows; Some(NativeDisplayId::Windows(monitor.hmonitor())) };
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        let native = Some(if _wayland {
            use winit::platform::wayland::MonitorHandleExtWayland;
            NativeDisplayId::Wayland(monitor.native_id())
        } else {
            use winit::platform::x11::MonitorHandleExtX11;
            NativeDisplayId::X11Crtc(monitor.native_id())
        });
        // Without the `x11` feature every Linux/BSD monitor is a Wayland output.
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), not(feature = "x11")))]
        let native = { use winit::platform::wayland::MonitorHandleExtWayland; Some(NativeDisplayId::Wayland(monitor.native_id())) };
        #[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32"))]
        let native = None;
        Self(DisplayIdInner::Monitor { handle: monitor, native })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DisplayTarget {
    #[default]
    Primary,
    /// The display currently under the pointer. On Wayland, uses the last output where a Rune
    /// window or layer-shell surface observed pointer or touch input, falling back to the focused
    /// Rune window's output and then the primary/compositor display.
    UnderPointer,
    Id(DisplayId),
    /// Resolve a native capture/display ID; disconnected IDs fall back to primary.
    Native(NativeDisplayId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OverlayPlacement {
    /// Anchored to `edge` (`margin` points inward) and aligned along it (`inset` points from
    /// start or end). On Windows, all four sides measure from [`crate::Display::work_area`]
    /// (excluding the taskbar and docked app bars), matching `OverlaySpec`'s default edge
    /// placement; other platforms measure from the full display bounds.
    Edge { edge: ScreenEdge, margin: f32, align: Align, inset: f32 },
    /// Points from the selected display's top-left, not desktop pixels. The rect isn't kept
    /// on that display, so on [`DisplayTarget::Primary`] it's a global rect that may sit on
    /// any display: the space [`El::on_screen_layout`] reports in, so an overlay can open
    /// exactly over an element of a window. On macOS one point space spans displays of any
    /// scale, and the overlay draws at the backing scale of the display it lands on.
    /// Elsewhere a rect off the primary display is exact only where displays share a scale.
    ///
    /// On Windows, `Rect` stays in full display coordinates for both placement and
    /// [`ContentSizing`](crate::ContentSizing) (unlike `Edge`, it does not clamp to
    /// [`crate::Display::work_area`]); pass [`OverlaySpec::max_size`] if a
    /// content-sized `Rect` overlay should stay within the work area.
    Rect { x: f32, y: f32, width: f32, height: f32 },
    /// Covers the entire selected display (including taskbar/menu-bar areas).
    FullScreen,
    /// Anchored to the pointer's logical position on the selected display, shifted by `offset`
    /// (`(dx, dy)` in logical points) and clamped inside the display's logical bounds (or work
    /// area on Windows). Uses the overlay's resolved logical size. On Wayland, uses the last
    /// pointer position observed on any Rune window or layer-shell surface on that output; when
    /// no pointer position is known on the selected display, centers on the display.
    AtPointer { offset: (f32, f32) },
    /// Continuously tracks the pointer's logical position on the resolved display while shown,
    /// shifted by `offset` (`(dx, dy)` in logical points) and clamped inside the display's
    /// logical bounds (or work area on Windows).
    ///
    /// Unlike [`Self::AtPointer`], which places the overlay once when shown or re-placed,
    /// `FollowPointer` repositions the overlay on every pointer movement without rebuilding or
    /// redrawing the view, including when [`OverlayInput::None`] is active. Pairing it with
    /// [`DisplayTarget::UnderPointer`] and `OverlayOptions::follow_pointer == true` also migrates
    /// and rescales the overlay onto the new display when the cursor crosses monitors; otherwise,
    /// moving onto another monitor pins the overlay smoothly against the nearest edge of its
    /// display instead of centering (centering occurs only when no pointer position is known).
    ///
    /// On platforms without global pointer tracking (Wayland, web), degrades to [`Self::AtPointer`]
    /// placement semantics; headless runs re-resolve against the virtual desktop pointer while
    /// visible. One-shot `WindowHandle::place` / `AppHandle::place` treats `FollowPointer` like
    /// `AtPointer`.
    FollowPointer { offset: (f32, f32) },
}

impl OverlayPlacement {
    /// Whether this placement continuously tracks the pointer while the overlay is shown.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub const fn is_follow_pointer(self) -> bool {
        matches!(self, Self::FollowPointer { .. })
    }

    /// Pointer offset `(dx, dy)` for pointer-anchored placements (`AtPointer` or `FollowPointer`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub const fn pointer_offset(self) -> Option<(f32, f32)> {
        match self {
            Self::AtPointer { offset } | Self::FollowPointer { offset } => Some(offset),
            Self::Edge { .. } | Self::Rect { .. } | Self::FullScreen => None,
        }
    }
}

/// How a pointer-anchored overlay ([`OverlayPlacement::FollowPointer`] or
/// [`OverlayPlacement::AtPointer`]) behaves when its preferred offset position crosses a display
/// edge.
///
/// Configured via [`OverlaySpec::pointer_edge`] and updated live via
/// [`OverlayHandle::set_pointer_edge`](crate::OverlayHandle::set_pointer_edge). Ignored by
/// non-pointer placements (`Edge`, `Rect`, `FullScreen`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PointerEdgePolicy {
    /// Keep the entire overlay inside the display's usable bounds (work area on Windows), sliding
    /// it inward along any overflowing axis (the default).
    #[default]
    Clamp,
    /// Try the preferred side (`pointer + offset`) on each axis independently; if that overflows
    /// the display's usable bounds (work area on Windows), mirror that axis to the opposite side
    /// (`pointer - offset - size`), falling back to clamping when neither side fits.
    Flip,
    /// Preserve exact 1:1 `pointer + offset` alignment right up to all four display edges
    /// (including over the Windows taskbar) so the overlay may partially extend past the monitor
    /// boundary. Clamps the pointer coordinate itself to the display's bounds so overlays pinned
    /// to a fixed display do not drift onto adjacent monitors.
    AllowOverflow,
}

impl PointerEdgePolicy {
    #[inline]
    #[doc(hidden)] pub const fn to_u8(self) -> u8 {
        match self {
            Self::Clamp => 0,
            Self::Flip => 1,
            Self::AllowOverflow => 2,
        }
    }

    #[inline]
    #[doc(hidden)] pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Flip,
            2 => Self::AllowOverflow,
            _ => Self::Clamp,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OverlayLevel {
    #[default]
    Status,
    AboveStatus,
    /// Above Rune's status and picker overlays (macOS level 27).
    AboveOverlays,
}

/// Whether an overlay may take keyboard focus. `OverlayCapabilities::nonactivating_keys` says
/// whether the backend it got can.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyPolicy {
    /// Never takes keys; a click neither focuses nor activates it.
    #[default]
    None,
    /// Permit `OverlayHandle::request_keys`, and a click on the overlay takes the keys too;
    /// showing alone never requests focus. macOS: the panel becomes key without activating the
    /// app. Wayland: layer-shell v4's on-demand keyboard interactivity; XWayland can't. X11: the
    /// override-redirect window sets the input focus itself; when it hides, focus reverts to the
    /// root window for the window manager to hand on. Windows: the window is made without
    /// `WS_EX_NOACTIVATE`, and `request_keys` takes the foreground only when Windows lets this
    /// process (it just had the user's input, or was given the right); a click always does.
    OnDemand,
    /// As `OnDemand`, except on Wayland layer-shell: `request_keys` sets exclusive keyboard
    /// interactivity, so the overlay keeps the keys wherever the pointer goes until
    /// `OverlayHandle::release_keys` or a hide. Works on every layer-shell version. While it
    /// holds them no other surface gets keys, so release them as soon as input ends. As a
    /// safety net (controlled by [`OverlayOptions::release_keys_on_stall`], on by default), if
    /// unread input waits for about 2 s without an event-loop turn while holding exclusive keys
    /// and no secure field holds focus, Rune releases keyboard interactivity back to the
    /// compositor and delivers a blur once the loop resumes. Other hosts treat it as `OnDemand`.
    Exclusive,
}

impl KeyPolicy {
    /// Whether an overlay with this policy may take keyboard focus (`OnDemand` or `Exclusive`).
    #[inline]
    pub fn takes_keys(self) -> bool { !matches!(self, KeyPolicy::None) }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OverlayInput {
    /// Preserve `OverlaySpec::interactive` (whole surface or complete pass-through).
    #[default]
    Legacy,
    /// Pass every click through, and hear no hover. Following remains available when enabled;
    /// use Regions without `.hit()` elements for a hover-only canvas.
    None,
    /// Only elements marked `El::hit()` intercept the pointer.
    Regions,
    All,
}

impl OverlayInput {
    #[doc(hidden)] pub fn resolved(self, interactive: bool) -> Self {
        match self { Self::Legacy => if interactive { Self::All } else { Self::None }, other => other }
    }
}

/// An overlay shows its elements' [`Cursor`](crate::Cursor)s while the pointer is over a hit
/// area (with [`OverlayInput::Regions`], a hit region). On macOS that works for a non-key
/// overlay only while its app is frontmost, unless `rune` is built with the
/// `macos-background-cursor` feature, which uses private API (an App Store review risk).
#[derive(Clone, Debug)]
pub struct OverlayOptions {
    /// None preserves the spec's edge, margin, alignment and inset.
    pub placement: Option<OverlayPlacement>,
    pub display: DisplayTarget,
    /// Re-resolve UnderPointer while visible. Unsupported on Wayland.
    pub follow_pointer: bool,
    pub level: OverlayLevel,
    /// Native best effort, not a security boundary. Use the window number in capture filters.
    /// Applies only while shown, including the exit fade. On macOS, hidden panels order out
    /// before restoring sharing, even when prewarmed: alpha zero and a sharing reset alone
    /// must not leave an excluded window on every Space. Exclusion resumes before ordering in.
    /// `OverlayHandle::set_exclude_from_capture` changes it later.
    pub exclude_from_capture: bool,
    pub keys: KeyPolicy,
    pub input: OverlayInput,
    /// Create and warm a hidden native host on the event thread at startup. Desktop hosts
    /// retain their window and GPU surface across hide/show (unless
    /// `OverlaySpec::release_gpu_when_hidden`); Wayland must recreate on hide.
    /// macOS orders the panel in at alpha zero only for a scoped prewarm, then orders it out.
    /// Initial preparation settles the view, and a prewarmed overlay keeps its CPU glyph and icon
    /// masks across hides even with `release_gpu_when_hidden` or `release_gpu_after`. Later
    /// reveals refresh content, geometry and live values while preserving motion elapsed since
    /// each hidden commit. Hidden motion catches up on poll/reveal without driving a frame loop.
    pub prewarm: bool,
    /// Wayland without layer-shell (GNOME): lets an overlay that takes pointer input show on
    /// XWayland, as an override-redirect window that takes clicks in its input shape and never
    /// keyboard focus. Off by default: connecting starts XWayland on GNOME, so a host opts in
    /// explicitly, having checked that it already runs. `KeyPolicy::OnDemand` overlays still
    /// can't use it. Read when the surface is made, at each show on Wayland;
    /// `OverlayHandle::set_xwayland_input` changes it.
    pub xwayland_input: bool,
    /// Wayland layer-shell: ask the compositor not to idle while shown (`zwp_idle_inhibit_manager_v1`).
    /// Off by default; `OverlayHandle::set_inhibit_idle` changes it later.
    pub inhibit_idle: bool,
    /// Wayland layer-shell: ask the compositor to forward its own keyboard shortcuts to this
    /// overlay while it holds keyboard focus (`zwp_keyboard_shortcuts_inhibit_manager_v1`).
    /// Requires a key-taking [`KeyPolicy`]; off by default. `OverlayHandle::set_inhibit_shortcuts`
    /// changes it later.
    pub inhibit_shortcuts: bool,
    /// Wayland layer-shell with [`KeyPolicy::Exclusive`]: release exclusive keyboard interactivity
    /// if unread input waits for about 2 s without an event-loop turn (never while a secure field
    /// holds keyboard focus). On by default (`true`). Set to `false` for prompts that must never
    /// hand keyboard focus back to another client while shown; when `false`, no watchdog thread is
    /// spawned.
    pub release_keys_on_stall: bool,
}

impl Default for OverlayOptions {
    fn default() -> Self {
        Self {
            placement: None,
            display: DisplayTarget::default(),
            follow_pointer: false,
            level: OverlayLevel::default(),
            exclude_from_capture: false,
            keys: KeyPolicy::default(),
            input: OverlayInput::default(),
            prewarm: false,
            xwayland_input: false,
            inhibit_idle: false,
            inhibit_shortcuts: false,
            release_keys_on_stall: true,
        }
    }
}

/// Wayland surface role requested by an overlay (`OverlaySpec::wayland`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum WaylandSurface {
    /// Default `zwlr_layer_shell_v1` overlay surface (falling back to XWayland or a toplevel when
    /// layer-shell is unavailable).
    #[default]
    Layer,
    /// `ext_session_lock_surface_v1` bound to the app's active
    /// [`AppHandle::lock_session`](crate::AppHandle::lock_session) lock on the targeted output.
    /// Never falls back to XWayland, a toplevel, or an ordinary window.
    SessionLock,
}

/// Description and configuration for a standalone transparent overlay surface.
///
/// Construct with [`OverlaySpec::new`] and customize with chainable builder methods.
#[non_exhaustive]
pub struct OverlaySpec<T: 'static> {
    /// The window title, or the layer-shell namespace on Wayland.
    pub name: &'static str,
    /// In points.
    pub size: (f32, f32),
    pub edge: ScreenEdge,
    /// Distance from the edge, in points.
    pub margin: f32,
    /// Along the edge: centred, or at the start (left) or end (right) `inset` points in.
    pub align: Align,
    pub inset: f32,
    /// Clicks reach the view (meeting capsule buttons); otherwise they pass through.
    pub interactive: bool,
    /// The overlay's view. Its root should have no fill: whatever it leaves clear stays
    /// transparent.
    pub view: fn(&T, &mut Cx<T>) -> El,
    pub options: OverlayOptions,
    pub on_key: Option<fn(&mut T, &crate::KeyEvent, &mut crate::Tx) -> bool>,
    pub on_created: Option<Box<dyn FnMut(OverlayCreated)>>,
    #[doc(hidden)] pub on_availability: Option<fn(&mut T, crate::Availability, &mut crate::Tx)>,
    #[doc(hidden)] pub poll: Option<fn(&mut T, f64, &mut crate::Tx) -> bool>,
    #[doc(hidden)] pub compositor: Option<Box<dyn crate::compose::Compositor<T>>>,
    #[doc(hidden)] pub setup: Option<fn(&mut T, crate::Waker)>,
    #[doc(hidden)] pub runtime: crate::app::RuntimeConfig<T>,
    #[doc(hidden)] pub font_smoothing: Option<crate::FontSmoothing>,
    #[doc(hidden)] pub wheel_glide: Option<bool>,
    #[doc(hidden)] pub wheel_curve: Option<crate::WheelCurve>,
    #[doc(hidden)] pub wheel_line: Option<Option<f32>>,
    #[doc(hidden)] pub trackpad_momentum: Option<bool>,
    #[doc(hidden)] pub in_window_popup_menus: Option<bool>,
    #[doc(hidden)] pub macos_level: Option<isize>,
    #[doc(hidden)] pub macos_color_space: crate::MacColorSpace,
    #[doc(hidden)] pub window_backdrop: crate::WindowBackdrop,
    #[doc(hidden)] pub frame_latency: Option<u32>,
    #[doc(hidden)] pub wide_color: bool,
    #[doc(hidden)] pub wide_color_blend: crate::WideColorBlend,
    #[doc(hidden)] pub wide_color_depth: crate::WideColorDepth,
    #[doc(hidden)] pub vsync: bool,
    #[doc(hidden)] pub present_mode: Option<rune_gpu::PresentMode>,
    #[doc(hidden)] pub retain_large_damage: bool,
    #[doc(hidden)] pub keyboard_dispatch: crate::KeyboardDispatch,
    #[doc(hidden)] pub pointer_dispatch: crate::PointerDispatch,
    #[doc(hidden)] pub on_materials: Option<OnMaterials>,
    #[doc(hidden)] pub animate_reveal: bool,
    #[doc(hidden)] pub suspend_during_file_dialog: bool,
    #[doc(hidden)] pub release_after: Option<std::time::Duration>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub rest_after: std::time::Duration,
    #[doc(hidden)] pub renderer: crate::RendererKind,
    #[doc(hidden)] pub pointer_edge: PointerEdgePolicy,
    #[doc(hidden)] pub sizing: crate::ContentSizing,
    #[doc(hidden)] pub min_size: Option<(f32, f32)>,
    #[doc(hidden)] pub max_size: Option<(f32, f32)>,
    #[doc(hidden)] pub outside_namespace: Option<String>,
    #[doc(hidden)] pub outside_all_outputs: bool,
    #[doc(hidden)] pub outside_layer: Option<crate::WaylandLayer>,
    #[doc(hidden)] pub outside_hole_frame: OutsideHoleFrame,
    #[doc(hidden)] pub on_outside_press: Option<fn(&mut T, crate::PointerButton, &mut crate::Tx)>,
    #[doc(hidden)] pub on_displays: Option<fn(&mut T, &crate::DisplayEvent, &[crate::Display], &mut crate::Tx)>,
    #[doc(hidden)] pub on_active_space: Option<fn(&mut T, &mut crate::Tx)>,
    #[doc(hidden)] pub wayland_layer: crate::overlay::wayland_layer::WaylandLayerConfig,
    #[doc(hidden)] pub wayland_surface: WaylandSurface,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub prewarm_shaders: Option<Vec<crate::ShaderSpec>>,
    #[doc(hidden)] pub scenes: &'static [(&'static str, fn(&mut T))],
}

/// Coordinate frame for [`OutsideArea::holes`] on a Wayland layer-shell outside-press catcher.
///
/// Set via [`OverlaySpec::outside_hole_frame`] (default [`Self::Catcher`]).
/// [`OutsideArea::bands`] always stay in the catcher surface's own frame either way, and
/// [`OutsideArea::holes`] still apply only to the overlay's own output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OutsideHoleFrame {
    /// Holes are measured from the catcher surface's top-left corner in compositor logical
    /// output/window points (the default).
    #[default]
    Catcher,
    /// Holes are measured from the overlay surface's own top-left corner in compositor logical
    /// points and translated into the catcher's frame whenever both share the same layout box
    /// (`exclusive_zone` `0` or `-1`: [`ExclusiveZone::Auto`](crate::ExclusiveZone::Auto),
    /// [`ExclusiveZone::None`](crate::ExclusiveZone::None),
    /// [`ExclusiveZone::Ignore`](crate::ExclusiveZone::Ignore), or
    /// [`OverlayPlacement::FullScreen`]).
    ///
    /// Translated holes are clipped only to the catcher's bounds (not the overlay's own box), so
    /// negative or extended rectangles can exclude adjacent controls beside a bottom- or
    /// right-anchored card. Holes recompute automatically when the catcher resizes or the
    /// overlay's placement, anchors, margins, or size change.
    ///
    /// Under [`ExclusiveZone::Reserve`](crate::ExclusiveZone::Reserve) (positive exclusive zone),
    /// overlay-local holes are ignored while [`OutsideArea::bands`] still apply (logging once in
    /// debug builds when non-empty holes are supplied).
    Overlay,
}

/// Click-through areas left out of a Wayland layer-shell overlay's outside-press catcher.
///
/// By default both [`Self::holes`] and [`Self::bands`] are expressed in the **catcher surface's
/// own frame** in compositor logical (output/window) points — not view points scaled by
/// [`Cx::zoom`](crate::Cx::zoom). Use [`OverlaySpec::outside_hole_frame`] with
/// [`OutsideHoleFrame::Overlay`] to supply [`Self::holes`] relative to the overlay surface's own
/// top-left corner instead; [`Self::bands`] always stay in the catcher's frame. If you derive a
/// hole or band from layout inside a zoomed view, multiply by that view's zoom factor first.
///
/// The catcher's exclusive zone follows the owning overlay's resolved
/// [`ExclusiveZone`](crate::ExclusiveZone):
/// - **Clear area (`exclusive_zone = 0`):** when the overlay resolves to `>= 0`
///   ([`ExclusiveZone::Auto`](crate::ExclusiveZone::Auto) on non-fullscreen placements,
///   [`ExclusiveZone::None`](crate::ExclusiveZone::None), and
///   [`ExclusiveZone::Reserve`](crate::ExclusiveZone::Reserve)). The catcher spans the area left
///   once every positive exclusive zone (including the overlay itself when it reserves space) is
///   taken, matching [`OverlayPlacement::Rect`] margin coordinates; zone-holding bars lie outside
///   the catcher and need no holes.
/// - **Whole output (`exclusive_zone = -1`):** when the overlay resolves to `< 0`
///   ([`ExclusiveZone::Ignore`](crate::ExclusiveZone::Ignore), or
///   [`ExclusiveZone::Auto`](crate::ExclusiveZone::Auto) on [`OverlayPlacement::FullScreen`]).
///
/// Changing the overlay's exclusive zone or placement live updates the catcher's exclusive zone in
/// place without recreating the surface.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutsideArea {
    /// Rectangles (`[x, y, width, height]` in logical output/window points, relative to the
    /// catcher surface by default or the overlay surface under [`OutsideHoleFrame::Overlay`]) left
    /// click-through on the overlay's own output catcher (for example the overlay card). When
    /// [`OverlaySpec::outside_all_outputs`] is `true`, holes apply only to the overlay's own
    /// output. Each positive-area rectangle is grown outward to whole points and clipped to the
    /// catcher's bounds; non-finite or non-positive ones are ignored.
    pub holes: Vec<[f32; 4]>,
    /// Edge strips in CSS `[top, right, bottom, left]` order (matching
    /// [`Cx::safe_area`](crate::Cx::safe_area) and [`El::border_sides`](crate::El::border_sides)),
    /// measured inward from each edge of the catcher's configured size in logical output/window
    /// points (for example an auto-hiding bar's reveal strip along the bottom or right edge of the
    /// clear area). When [`OverlaySpec::outside_all_outputs`] is `true`, bands apply to
    /// every output's catcher. Each positive finite band is grown inward to whole points via
    /// `ceil` and clamped to the catcher's configured size; non-finite or non-positive values are
    /// ignored.
    pub bands: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
pub struct OverlayCreated {
    /// The actual macOS panel CGWindowID, available before its first show.
    pub window_number: Option<u32>,
    pub capabilities: OverlayCapabilities,
}

/// Native capability, distinct from whether an overlay could be created.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OverlaySupport {
    #[default]
    Unknown,
    Supported,
    /// The OS accepted a capture-exclusion request; capture clients may still need a filter.
    Requested,
    Unsupported,
    Failed,
}

/// What the overlay's backend can do. `Unsupported` in `placement`, `always_on_top` or
/// `click_through` marks a degraded backing, such as the plain Wayland toplevel an overlay
/// falls back to without layer-shell or XWayland (GNOME), so an app can adapt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OverlayCapabilities {
    pub capture_exclusion: OverlaySupport,
    pub nonactivating_keys: OverlaySupport,
    pub global_pointer: OverlaySupport,
    /// The overlay goes where its edge, rect or display target says. A Wayland toplevel can't
    /// position itself: the compositor places it.
    pub placement: OverlaySupport,
    /// The overlay stays above other windows. A Wayland toplevel stacks like any window.
    pub always_on_top: OverlaySupport,
    /// Clicks outside `OverlayInput::Regions` hit regions reach what's under the overlay. A
    /// Wayland toplevel takes no input at all under `OverlayInput::None`, but under `Regions`
    /// its whole surface takes clicks.
    pub click_through: OverlaySupport,
    /// Whether the overlay can inhibit idle while shown (`zwp_idle_inhibit_manager_v1` on Wayland
    /// layer-shell). `Unknown` until a surface exists; reading it binds nothing.
    pub idle_inhibit: OverlaySupport,
    /// Whether the overlay can inhibit compositor keyboard shortcuts while it holds keyboard focus
    /// (`zwp_keyboard_shortcuts_inhibit_manager_v1` on Wayland layer-shell for a key-taking
    /// [`KeyPolicy`]). `Unknown` until a surface exists; reading it binds nothing.
    pub shortcuts_inhibit: OverlaySupport,
    /// Whether this overlay can host a Wayland layer-shell outside-press catcher
    /// (`OverlaySpec::outside` + `OverlayHandle::set_outside`). `Supported` only for a
    /// Wayland layer-shell overlay built with `outside` when the compositor advertises
    /// `wp_viewporter` and either `wp_single_pixel_buffer_manager_v1` or `wl_shm` (probed on
    /// connect without binding); `Unsupported` elsewhere.
    pub outside: OverlaySupport,
}

impl OverlayCapabilities {
    /// A backend that places, stacks and passes clicks through as asked (every one but the
    /// Wayland toplevel fallback), with what else it reports.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub const fn placed(capture_exclusion: OverlaySupport, nonactivating_keys: OverlaySupport, global_pointer: OverlaySupport) -> Self {
        let s = OverlaySupport::Supported;
        OverlayCapabilities { capture_exclusion, nonactivating_keys, global_pointer, placement: s, always_on_top: s, click_through: s, idle_inhibit: OverlaySupport::Unsupported, shortcuts_inhibit: OverlaySupport::Unsupported, outside: OverlaySupport::Unsupported }
    }
}

#[inline]
#[doc(hidden)] pub fn sanitize_dim(v: f32) -> f32 {
    if v.is_finite() { v.max(1.0) } else { 1.0 }
}

#[inline]
#[doc(hidden)] pub fn sanitize_coord(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

#[inline]
#[doc(hidden)] pub fn clamp_f32(v: f64) -> f32 {
    if v.is_finite() { v.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32 } else { 0.0 }
}

#[inline]
fn place_axis(p: f32, d: f32, len: f32, area_len: f32, max_pos: f32, policy: PointerEdgePolicy) -> f32 {
    let hi = f64::from(sanitize_coord(max_pos).max(0.0));
    let area = f64::from(sanitize_coord(area_len).max(0.0));
    let len = f64::from(sanitize_dim(len));
    let (p, d) = (f64::from(sanitize_coord(p)), f64::from(sanitize_coord(d)));
    match policy {
        PointerEdgePolicy::Clamp => (p + d).clamp(0.0, hi) as f32,
        PointerEdgePolicy::Flip => {
            let primary = p + d;
            if primary >= 0.0 && primary + len <= area {
                primary as f32
            } else {
                let flipped = p - d - len;
                if flipped >= 0.0 && flipped + len <= area {
                    flipped as f32
                } else {
                    primary.clamp(0.0, hi) as f32
                }
            }
        }
        PointerEdgePolicy::AllowOverflow => clamp_f32(p.clamp(0.0, area) + d),
    }
}

/// Places an overlay of logical `size` anchored at `pointer` + `offset` inside logical `area`
/// according to `policy`. Falls back to centering inside `area` when `pointer` is absent or
/// non-finite.
#[doc(hidden)] pub fn place_at_pointer(
    size: (f32, f32),
    offset: (f32, f32),
    pointer: Option<(f32, f32)>,
    area: (f32, f32),
    policy: PointerEdgePolicy,
) -> (f32, f32) {
    let (w, h) = (sanitize_dim(size.0), sanitize_dim(size.1));
    let (aw, ah) = (sanitize_coord(area.0).max(0.0), sanitize_coord(area.1).max(0.0));
    let max_x = (aw - w).max(0.0);
    let max_y = (ah - h).max(0.0);
    match pointer {
        Some((px, py)) if px.is_finite() && py.is_finite() => {
            let (dx, dy) = (sanitize_coord(offset.0), sanitize_coord(offset.1));
            (
                place_axis(px, dx, w, aw, max_x, policy),
                place_axis(py, dy, h, ah, max_y, policy),
            )
        }
        _ => (max_x / 2.0, max_y / 2.0),
    }
}

/// Bounds in logical points, local to a display, using `pointer` (in the same local logical space)
/// and `policy` for `OverlayPlacement::AtPointer` / `OverlayPlacement::FollowPointer`.
#[doc(hidden)] pub fn local_rect_with_pointer_policy(
    at: crate::overlay::Placement,
    placement: Option<OverlayPlacement>,
    area: (f32, f32),
    pointer: Option<(f32, f32)>,
    policy: PointerEdgePolicy,
) -> [f32; 4] {
    let area = (sanitize_coord(area.0).max(0.0), sanitize_coord(area.1).max(0.0));
    let (w, h) = (sanitize_dim(at.size.0), sanitize_dim(at.size.1));
    let (edge, margin, align, inset) = match placement {
        Some(OverlayPlacement::FullScreen) => return [0.0, 0.0, area.0.max(1.0), area.1.max(1.0)],
        Some(OverlayPlacement::Rect { x, y, width, height }) => {
            return [sanitize_coord(x), sanitize_coord(y), sanitize_dim(width), sanitize_dim(height)];
        }
        Some(OverlayPlacement::AtPointer { offset } | OverlayPlacement::FollowPointer { offset }) => {
            let (x, y) = place_at_pointer((w, h), offset, pointer, area, policy);
            return [x, y, w, h];
        }
        Some(OverlayPlacement::Edge { edge, margin, align, inset }) => (edge, margin, align, inset),
        None => (at.edge, at.margin, at.align, at.inset),
    };
    let (margin, inset) = (f64::from(sanitize_coord(margin)), f64::from(sanitize_coord(inset)));
    let (aw, ah, wf, hf) = (f64::from(area.0), f64::from(area.1), f64::from(w), f64::from(h));
    let axis = |span: f64, len: f64| match align {
        Align::Start => inset,
        Align::Center => (span - len) / 2.0,
        Align::End => span - len - inset,
    };
    let (x, y) = match edge {
        ScreenEdge::Top => (axis(aw, wf), margin),
        ScreenEdge::Bottom => (axis(aw, wf), ah - hf - margin),
        ScreenEdge::Left => (margin, axis(ah, hf)),
        ScreenEdge::Right => (aw - wf - margin, axis(ah, hf)),
    };
    [clamp_f32(x), clamp_f32(y), w, h]
}

/// Bounds in logical points, local to a display, using `pointer` (in the same local logical space)
/// for `OverlayPlacement::AtPointer` / `OverlayPlacement::FollowPointer` with `PointerEdgePolicy::Clamp`.
#[doc(hidden)] pub fn local_rect_with_pointer(at: crate::overlay::Placement, placement: Option<OverlayPlacement>, area: (f32, f32), pointer: Option<(f32, f32)>) -> [f32; 4] {
    local_rect_with_pointer_policy(at, placement, area, pointer, PointerEdgePolicy::Clamp)
}

/// Bounds in logical points, local to a display. Also shared by native placement tests.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn local_rect(at: crate::overlay::Placement, placement: Option<OverlayPlacement>, area: (f32, f32)) -> [f32; 4] {
    local_rect_with_pointer(at, placement, area, None)
}

#[doc(hidden)] pub use rune_el::runtime_pods::overlay::contains;

/// Bounds and pointer share one native coordinate space. Never rescale desktop origins.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn choose_display(bounds: &[[f64; 4]], primary: Option<usize>, requested: Option<usize>, pointer: Option<(f64, f64)>) -> Option<usize> {
    requested.filter(|i| *i < bounds.len()).or_else(|| pointer.and_then(|(x, y)| {
        bounds.iter().position(|r| x >= r[0] && y >= r[1] && x < r[2] && y < r[3])
    })).or(primary.filter(|i| *i < bounds.len())).or_else(|| (!bounds.is_empty()).then_some(0))
}

/// The scale of the display holding most of `frame` (`[x, y, w, h]`), as AppKit picks a
/// window's backing scale; `None` when it's on none. `displays` are `(frame, scale)` in the
/// same space.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[doc(hidden)] pub fn scale_under(frame: [f64; 4], displays: &[([f64; 4], f64)]) -> Option<f64> {
    let valid = |r: [f64; 4]| r.into_iter().all(f64::is_finite) && r[2] > 0.0 && r[3] > 0.0;
    if !valid(frame) {
        return None;
    }
    // Dekker's FastTwoSum on opposite-sign finite f64 inputs (cannot overflow) avoids both
    // `a0 + aw` overflow near `f64::MAX` and catastrophic cancellation like `[-1e20, 1e20]`.
    let fast_two_sum = |a: f64, b: f64| {
        let (x, y) = if a.abs() >= b.abs() { (a, b) } else { (b, a) };
        let s = x + y;
        (s, y - (s - x))
    };
    let span = |a0: f64, aw: f64, b0: f64, bw: f64| {
        let (lo, lw, hi, hw) = if a0 <= b0 { (a0, aw, b0, bw) } else { (b0, bw, a0, aw) };
        let rem = if lo >= 0.0 {
            let (d, e) = fast_two_sum(hi, -lo);
            (lw - d) - e
        } else {
            let (s, e) = fast_two_sum(lo, lw);
            (s - hi) + e
        };
        rem.clamp(0.0, hw)
    };
    displays
        .iter()
        .filter(|&&(d, scale)| valid(d) && scale.is_finite() && scale > 0.0)
        .filter_map(|&(d, scale)| {
            let (w, h) = (span(frame[0], frame[2], d[0], d[2]), span(frame[1], frame[3], d[1], d[3]));
            if !(w > 0.0 && h > 0.0) {
                return None;
            }
            let area = w * h;
            let key = if area <= 0.0 { (0u8, w.ln() + h.ln()) } else if area.is_finite() { (1, area) } else { (2, w.ln() + h.ln()) };
            Some((key, scale))
        })
        .max_by(|a, b| a.0.0.cmp(&b.0.0).then_with(|| a.0.1.total_cmp(&b.0.1)))
        .map(|(_, scale)| scale)
}
