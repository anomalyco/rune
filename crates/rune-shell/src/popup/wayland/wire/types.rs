//! Shared Wayland popup wire state types, `PopupProxies` strict-teardown container, and
//! `xdg_positioner` enum translation helpers.

use rune_core::fx::{FxHashMap, FxHashSet};
use rune_wayland::backend::Backend;
use rune_wayland::globals::GlobalList;
use rune_wayland::protocol::wl_callback::WlCallback;
use rune_wayland::protocol::wl_keyboard::WlKeyboard;
use rune_wayland::protocol::wl_pointer::WlPointer;
use rune_wayland::protocol::wl_seat::WlSeat;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::protocol::wl_touch::WlTouch;
use rune_wayland::{Proxy, QueueHandle};
use rune_wayland::wp::fractional_scale::v1::client::wp_fractional_scale_v1::WpFractionalScaleV1;
use rune_wayland::wp::viewporter::client::wp_viewport::WpViewport;
use rune_wayland::xdg::shell::client::xdg_popup::XdgPopup;
use rune_wayland::xdg::shell::client::xdg_positioner::{self, XdgPositioner};
use rune_wayland::xdg::shell::client::xdg_surface::XdgSurface;
use rune_wayland::xdg::shell::client::xdg_wm_base::XdgWmBase;

use super::super::positioner::{
    ParentGeometry, PopupBufferLayout, XDG_SHELL_V3, XdgPositionerParams,
};
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use super::super::surface::PopupSurfaceFactory;
use super::super::surface::PopupSurfaceOps;
use super::dispatch::QueueState;
use super::input::SeatInputState;
use crate::input::host_events::WheelInput;
use crate::platform::layer_shell_machine::frame_callback;
use crate::popup::{
    PopupAnchorEdge, PopupConstraintAdjustment, PopupFallbackReason, PopupGravity, PopupId,
};
use crate::runtime::TouchPhase;
use crate::{Key, KeyEvent, KeyModifierState, Modifier, Mods, PhysicalKeyCode, PointerButton};

/// Upper bound on queued wire events per host instance to keep memory strictly bounded.
#[doc(hidden)] pub const MAX_PENDING_EVENTS_PER_HOST: usize = 256;

/// How `DisplayPopups::open_popup` creates the popup's owned GPU surface.
#[doc(hidden)] pub enum SurfaceMode {
    /// Production path: attaches a real Rune-owned `PopupSurface` (`wgpu::Surface<'static>`).
    Wgpu,
    /// Test-only path injecting a spy [`PopupSurfaceOps`] implementation.
    #[cfg(any(test, feature = "test-hooks"))]
    Factory(PopupSurfaceFactory),
    /// Test-only raw wire path without a GPU surface (for socket-only protocol unit tests).
    #[cfg(any(test, feature = "test-hooks"))]
    NoneForWireTest,
}

/// Unique key identifying a popup across multiple `PopupHost` instances on one `wl_display`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct WirePopupKey {
    pub host_id: u64,
    pub popup_id: PopupId,
}

/// Optional grab parameters passed to [`super::open_for_window`] / test raw open helpers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct WireGrabRequest {
    pub seat: u32,
    pub serial: u32,
    pub required: bool,
}

/// Result returned when creating a native Wayland `xdg_popup`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct OpenWireResult {
    pub display_ptr: usize,
    pub grab_attached: bool,
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub protocol_version: u32,
}

/// Non-blocking events drained from a display's popup event queue for one owning `PopupHost`.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum WirePopupEvent {
    Configured {
        id: PopupId,
        serial: u32,
        /// Content-local logical X relative to the immediate parent surface (CSD offset applied).
        x: i32,
        /// Content-local logical Y relative to the immediate parent surface (CSD offset applied).
        y: i32,
        width: i32,
        height: i32,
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
    /// Legacy integer `wl_surface.preferred_buffer_scale` hint (ignored when
    /// `wp_fractional_scale_v1` is active on the surface).
    PreferredScale {
        id: PopupId,
        scale_factor: f32,
    },
    /// Authoritative per-surface scale reported by `wp_fractional_scale_v1.preferred_scale`.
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
    /// Pointer capability or seat was lost while `id` held wire-side capture; clears runtime
    /// press/drag capture without synthesizing a button-activating release.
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
        seat: u32,
        serial: u32,
        touch_id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
    },
    /// Pointer button or touch pressed on a surface not owned by the receiving host while popups
    /// are open.
    OutsidePointerPress,
    KeyboardFocus {
        id: PopupId,
        focused: bool,
    },
    KeyboardModifiers {
        id: PopupId,
        mods: Mods,
        modifier_state: KeyModifierState,
    },
    KeyboardKey(Box<WireKeyEvent>),
    SeatRemoved {
        seat: u32,
    },
    DisplayLost,
}

/// Boxed payload for [`WirePopupEvent::KeyboardKey`] so high-rate pointer and frame events in
/// the Wayland popup mailbox stay `<= 56 B`.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct WireKeyEvent {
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
const _: () = assert!(std::mem::size_of::<WirePopupEvent>() <= 56);

impl WirePopupEvent {
    /// Coalesces consecutive high-rate motion samples (`PointerMotion` or `Touch(Moved)`) in
    /// place, returning `true` when `incoming` was merged into `self`.
    #[doc(hidden)] pub fn coalesce_from(&mut self, incoming: &Self) -> bool {
        match (self, incoming) {
            (
                Self::PointerMotion { id, x, y },
                Self::PointerMotion {
                    id: nid,
                    x: nx,
                    y: ny,
                },
            ) if *id == *nid => {
                *x = *nx;
                *y = *ny;
                true
            }
            (
                Self::Touch {
                    id,
                    seat,
                    touch_id,
                    phase: TouchPhase::Moved,
                    x,
                    y,
                    ..
                },
                Self::Touch {
                    id: nid,
                    seat: nseat,
                    touch_id: ntid,
                    phase: TouchPhase::Moved,
                    x: nx,
                    y: ny,
                    ..
                },
            ) if *id == *nid && *seat == *nseat && *touch_id == *ntid => {
                *x = *nx;
                *y = *ny;
                true
            }
            _ => false,
        }
    }

    /// Explicit mailbox eviction tier when a host queue reaches [`MAX_PENDING_EVENTS_PER_HOST`].
    ///
    /// - [`EvictionTier::Noisy`]: high-rate / coalescable events evicted first.
    /// - [`EvictionTier::EnterOrPress`]: pointer/keyboard enter and non-Escape presses evicted
    ///   only when no `Noisy` event exists; never displaces [`EvictionTier::Critical`].
    /// - [`EvictionTier::Critical`]: lifecycle signals, `Configured`, leaves/blurs, button/key
    ///   releases, and initial `Escape` presses — never dropped for noisy floods so buttons/keys
    ///   cannot stick down and un-acked configures are never lost.
    #[doc(hidden)] pub fn eviction_tier(&self) -> EvictionTier {
        match self {
            Self::PointerMotion { .. }
            | Self::PointerWheel { .. }
            | Self::Touch {
                phase: TouchPhase::Moved,
                ..
            }
            | Self::FrameReady { .. }
            | Self::PreferredScale { .. }
            | Self::PreferredFractionalScale { .. }
            | Self::KeyboardModifiers { .. } => EvictionTier::Noisy,
            Self::PointerEnter { .. }
            | Self::PointerButton { pressed: true, .. }
            | Self::Touch {
                phase: TouchPhase::Started,
                ..
            }
            | Self::KeyboardFocus { focused: true, .. } => EvictionTier::EnterOrPress,
            Self::KeyboardKey(key) => {
                if !key.pressed
                    || (!key.repeat
                        && matches!(
                            key.logical,
                            Some(KeyEvent {
                                key: Key::Escape,
                                ..
                            })
                        ))
                {
                    EvictionTier::Critical
                } else {
                    EvictionTier::EnterOrPress
                }
            }
            Self::Configured { .. }
            | Self::Repositioned { .. }
            | Self::PopupDone { .. }
            | Self::PointerLeave { .. }
            | Self::PointerCancel { .. }
            | Self::PointerButton { pressed: false, .. }
            | Self::Touch {
                phase: TouchPhase::Ended | TouchPhase::Cancelled,
                ..
            }
            | Self::OutsidePointerPress
            | Self::KeyboardFocus { focused: false, .. }
            | Self::SeatRemoved { .. }
            | Self::DisplayLost => EvictionTier::Critical,
        }
    }
}

/// Ordered eviction priority tier for bounded per-host Wayland popup event mailboxes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[doc(hidden)] pub enum EvictionTier {
    /// High-rate coalescable updates (`PointerMotion`, `PointerWheel`, `FrameReady`, scale hints,
    /// `KeyboardModifiers`), evicted first.
    Noisy = 0,
    /// Enter and non-Escape press edges, evicted only after all `Noisy` events are gone.
    EnterOrPress = 1,
    /// Critical lifecycle, `Configured`, release, leave, blur, and initial `Escape` events.
    Critical = 2,
}

/// Explicit staged `xdg_popup.configure` payload awaiting `xdg_surface.configure`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum StagedGeometry {
    #[default]
    None,
    Pending {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    },
}

/// Explicit wire-level lifecycle phase for one `xdg_popup`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WirePopupPhase {
    /// Initial empty commit sent; awaiting the compositor's first `xdg_surface.configure`.
    PendingConfigure,
    /// Received `xdg_surface.configure`, awaiting `ack_configure` + initial buffer commit.
    Configured { width: i32, height: i32 },
    /// Acknowledged configure and committed its initial buffer; valid parent for nested popups.
    Mapped { width: i32, height: i32 },
    /// Compositor delivered `xdg_popup.popup_done`; refuses further presents or child opens.
    Done,
}

impl WirePopupPhase {
    #[doc(hidden)] pub const fn mapped_size(self) -> Option<(i32, i32)> {
        match self {
            Self::Mapped { width, height } => Some((width, height)),
            Self::PendingConfigure | Self::Configured { .. } | Self::Done => None,
        }
    }

    #[doc(hidden)] pub const fn latest_size(self) -> Option<(i32, i32)> {
        match self {
            Self::Configured { width, height } | Self::Mapped { width, height } => {
                Some((width, height))
            }
            Self::PendingConfigure | Self::Done => None,
        }
    }
}

/// Source of fractional scale values when `wp_viewport` is attached to a popup surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FractionalSource {
    /// Only `wp_viewporter` is bound; use the host/parent window scale factor.
    ParentScaleOnly,
    /// `wp_fractional_scale_v1` is bound and is the sole authority for preferred scale.
    Protocol { preferred_120: Option<u32> },
}

/// Explicit per-popup Wayland scaling protocol state (no boolean mode flags).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WireScaleState {
    /// No `wp_viewport` attached; relies strictly on integer `wl_surface.set_buffer_scale`.
    Integer { sent_buffer_scale: Option<i32> },
    /// `wp_viewport` attached (`wl_surface.set_buffer_scale` stays `1` and
    /// `wp_viewport.set_destination` maps the buffer to logical window geometry).
    Viewport {
        fractional_source: FractionalSource,
        sent_buffer_scale: Option<i32>,
        sent_destination: Option<(i32, i32)>,
    },
}

impl WireScaleState {
    #[doc(hidden)] pub const fn preferred_fractional_120(&self) -> Option<u32> {
        match *self {
            Self::Viewport {
                fractional_source: FractionalSource::Protocol { preferred_120 },
                ..
            } => preferred_120,
            Self::Integer { .. }
            | Self::Viewport {
                fractional_source: FractionalSource::ParentScaleOnly,
                ..
            } => None,
        }
    }

    #[doc(hidden)] pub const fn uses_protocol_fractional(&self) -> bool {
        matches!(
            self,
            Self::Viewport {
                fractional_source: FractionalSource::Protocol { .. },
                ..
            }
        )
    }
}

#[doc(hidden)] pub struct SeatEntry {
    #[doc(hidden)] pub seat: WlSeat,
    #[doc(hidden)] pub has_pointer: bool,
    #[doc(hidden)] pub has_keyboard: bool,
    #[doc(hidden)] pub has_touch: bool,
    #[doc(hidden)] pub pointer: Option<WlPointer>,
    #[doc(hidden)] pub keyboard: Option<WlKeyboard>,
    #[doc(hidden)] pub touch: Option<WlTouch>,
    #[doc(hidden)] pub input: SeatInputState,
}

/// One active grabbing popup in display-wide topmost order (bottom-to-top).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct GrabEntry {
    #[doc(hidden)] pub key: WirePopupKey,
    #[doc(hidden)] pub seat: u32,
    #[doc(hidden)] pub root_surface_id: Option<u32>,
}

#[doc(hidden)] pub struct StagedConfigure {
    #[doc(hidden)] pub parent_popup: Option<PopupId>,
    #[doc(hidden)] pub parent_geometry: Option<ParentGeometry>,
    /// Root toplevel `wl_surface` protocol ID (inherited by nested popups) for parent-surface
    /// grab keyboard routing on compositors such as Hyprland.
    #[doc(hidden)] pub root_surface_id: Option<u32>,
    /// `wl_seat` registry global name that holds this popup's grab, if any.
    #[doc(hidden)] pub grab_seat: Option<u32>,
    #[doc(hidden)] pub requested_width: i32,
    #[doc(hidden)] pub requested_height: i32,
    #[doc(hidden)] pub shadow_insets: i32,
    #[doc(hidden)] pub phase: WirePopupPhase,
    #[doc(hidden)] pub pending: StagedGeometry,
    #[doc(hidden)] pub scale_state: WireScaleState,
    #[doc(hidden)] pub frame_state: frame_callback::State,
}

/// Owns a single popup's GPU surface and Wayland protocol proxies.
///
/// Field declaration order enforces that `gpu_surface` drops strictly before `fractional_scale`,
/// `viewport`, `xdg_popup`, `xdg_surface`, and `wl_surface` even during an unexpected unwind.
/// Normal teardown uses [`Self::destroy`] to run protocol `.destroy()` requests strictly after
/// `gpu_surface.teardown(display_dead)` returns.
#[doc(hidden)] pub struct PopupProxies {
    #[doc(hidden)] pub gpu_surface: Option<Box<dyn PopupSurfaceOps>>,
    #[doc(hidden)] pub fractional_scale: Option<WpFractionalScaleV1>,
    #[doc(hidden)] pub viewport: Option<WpViewport>,
    #[doc(hidden)] pub xdg_popup: XdgPopup,
    #[doc(hidden)] pub xdg_surface: XdgSurface,
    #[doc(hidden)] pub wl_surface: WlSurface,
    #[doc(hidden)] pub surface_protocol_id: u32,
}

impl PopupProxies {
    /// Drops or abandons `gpu_surface` strictly BEFORE sending `wp_fractional_scale_v1.destroy`,
    /// `wp_viewport.destroy`, `xdg_popup.destroy`, `xdg_surface.destroy`, and `wl_surface.destroy`.
    /// When `display_dead` is `true`, skips every `libwayland-client` destroy request.
    #[doc(hidden)] pub fn destroy(
        mut self,
        display_dead: bool,
        backend: &Backend,
        pending_frame_cb: Option<WlCallback>,
    ) {
        if let Some(surface) = self.gpu_surface.take() {
            surface.teardown(display_dead);
        }
        if display_dead {
            std::mem::forget(pending_frame_cb);
            return;
        }
        if let Some(cb) = pending_frame_cb {
            backend.destroy_object(&cb.id()).ok();
        }
        if let Some(fs) = self.fractional_scale.take() {
            fs.destroy();
        }
        if let Some(vp) = self.viewport.take() {
            vp.destroy();
        }
        self.xdg_popup.destroy();
        self.xdg_surface.destroy();
        self.wl_surface.destroy();
    }
}

#[doc(hidden)] pub fn find_singleton_global(globals: &GlobalList, iface: &str) -> Option<(u32, u32)> {
    globals.contents().with_list(|list| {
        list.iter()
            .find(|g| g.interface == iface && g.version >= 1)
            .map(|g| (g.name, g.version))
    })
}

#[doc(hidden)] pub fn apply_wire_scale_state(
    wl_surface: &WlSurface,
    viewport: Option<&WpViewport>,
    scale_state: &mut WireScaleState,
    layout: PopupBufferLayout,
) {
    match scale_state {
        WireScaleState::Integer { sent_buffer_scale } => {
            if *sent_buffer_scale != Some(layout.buffer_scale) {
                if wl_surface.version() >= 3 {
                    wl_surface.set_buffer_scale(layout.buffer_scale);
                }
                *sent_buffer_scale = Some(layout.buffer_scale);
            }
        }
        WireScaleState::Viewport {
            sent_buffer_scale,
            sent_destination,
            ..
        } => {
            if *sent_buffer_scale != Some(1) {
                if wl_surface.version() >= 3 {
                    wl_surface.set_buffer_scale(1);
                }
                *sent_buffer_scale = Some(1);
            }
            if let Some(dst) = layout.viewport_destination
                && *sent_destination != Some(dst)
            {
                if let Some(vp) = viewport {
                    vp.set_destination(dst.0, dst.1);
                }
                *sent_destination = Some(dst);
            }
        }
    }
}

#[doc(hidden)] pub fn to_wl_anchor(edge: PopupAnchorEdge) -> xdg_positioner::Anchor {
    match edge {
        PopupAnchorEdge::None => xdg_positioner::Anchor::None,
        PopupAnchorEdge::Top => xdg_positioner::Anchor::Top,
        PopupAnchorEdge::Bottom => xdg_positioner::Anchor::Bottom,
        PopupAnchorEdge::Left => xdg_positioner::Anchor::Left,
        PopupAnchorEdge::Right => xdg_positioner::Anchor::Right,
        PopupAnchorEdge::TopLeft => xdg_positioner::Anchor::TopLeft,
        PopupAnchorEdge::BottomLeft => xdg_positioner::Anchor::BottomLeft,
        PopupAnchorEdge::TopRight => xdg_positioner::Anchor::TopRight,
        PopupAnchorEdge::BottomRight => xdg_positioner::Anchor::BottomRight,
    }
}

#[doc(hidden)] pub fn to_wl_gravity(gravity: PopupGravity) -> xdg_positioner::Gravity {
    match gravity {
        PopupGravity::None => xdg_positioner::Gravity::None,
        PopupGravity::Top => xdg_positioner::Gravity::Top,
        PopupGravity::Bottom => xdg_positioner::Gravity::Bottom,
        PopupGravity::Left => xdg_positioner::Gravity::Left,
        PopupGravity::Right => xdg_positioner::Gravity::Right,
        PopupGravity::TopLeft => xdg_positioner::Gravity::TopLeft,
        PopupGravity::BottomLeft => xdg_positioner::Gravity::BottomLeft,
        PopupGravity::TopRight => xdg_positioner::Gravity::TopRight,
        PopupGravity::BottomRight => xdg_positioner::Gravity::BottomRight,
    }
}

#[doc(hidden)] pub fn to_wl_constraints(
    adj: PopupConstraintAdjustment,
) -> xdg_positioner::ConstraintAdjustment {
    let mut out = xdg_positioner::ConstraintAdjustment::empty();
    if adj.contains(PopupConstraintAdjustment::SLIDE_X) {
        out |= xdg_positioner::ConstraintAdjustment::SlideX;
    }
    if adj.contains(PopupConstraintAdjustment::SLIDE_Y) {
        out |= xdg_positioner::ConstraintAdjustment::SlideY;
    }
    if adj.contains(PopupConstraintAdjustment::FLIP_X) {
        out |= xdg_positioner::ConstraintAdjustment::FlipX;
    }
    if adj.contains(PopupConstraintAdjustment::FLIP_Y) {
        out |= xdg_positioner::ConstraintAdjustment::FlipY;
    }
    if adj.contains(PopupConstraintAdjustment::RESIZE_X) {
        out |= xdg_positioner::ConstraintAdjustment::ResizeX;
    }
    if adj.contains(PopupConstraintAdjustment::RESIZE_Y) {
        out |= xdg_positioner::ConstraintAdjustment::ResizeY;
    }
    out
}

#[doc(hidden)] pub fn build_positioner(
    wm_base: &XdgWmBase,
    qh: &QueueHandle<QueueState>,
    params: &XdgPositionerParams,
) -> XdgPositioner {
    let pos = wm_base.create_positioner(qh, ());
    pos.set_size(params.width, params.height);
    pos.set_anchor_rect(
        params.anchor_x,
        params.anchor_y,
        params.anchor_width,
        params.anchor_height,
    );
    pos.set_anchor(to_wl_anchor(params.anchor));
    pos.set_gravity(to_wl_gravity(params.gravity));
    pos.set_constraint_adjustment(to_wl_constraints(params.constraints));
    pos.set_offset(params.offset_x, params.offset_y);
    if pos.version() >= XDG_SHELL_V3 {
        if params.reactive {
            pos.set_reactive();
        }
        if let Some((pw, ph)) = params.parent_size {
            pos.set_parent_size(pw, ph);
        }
        if let Some(serial) = params.parent_configure_serial {
            pos.set_parent_configure(serial);
        }
    }
    pos
}

/// Collects every popup that must be destroyed strictly before `key` (upper `grab_stack`
/// entries and all transitive descendants) in strict reverse `creation_order`.
#[doc(hidden)] pub fn collect_unwind_extras(
    key: WirePopupKey,
    creation_order: &[WirePopupKey],
    grab_stack: &[GrabEntry],
    staged: &FxHashMap<WirePopupKey, StagedConfigure>,
) -> Vec<WirePopupKey> {
    if creation_order.len() <= 1 {
        return Vec::new();
    }
    let mut to_unwind = FxHashSet::default();
    to_unwind.insert(key);
    if let Some(pos) = grab_stack.iter().position(|e| e.key == key) {
        for upper in &grab_stack[(pos + 1)..] {
            to_unwind.insert(upper.key);
        }
    }
    // Single forward pass suffices because every child appears strictly after its parent.
    for &candidate in creation_order {
        if let Some(pid) = staged.get(&candidate).and_then(|s| s.parent_popup) {
            let pkey = WirePopupKey {
                host_id: candidate.host_id,
                popup_id: pid,
            };
            if to_unwind.contains(&pkey) {
                to_unwind.insert(candidate);
            }
        }
    }
    let mut out = Vec::with_capacity(to_unwind.len().saturating_sub(1));
    for &k in creation_order.iter().rev() {
        if k != key && to_unwind.contains(&k) {
            out.push(k);
        }
    }
    out
}

#[doc(hidden)] pub fn resolve_seat_grab(
    grab_stack: &[GrabEntry],
    seats: &FxHashMap<u32, SeatEntry>,
    key: WirePopupKey,
    parent_popup: Option<PopupId>,
    grab: Option<WireGrabRequest>,
) -> Result<Option<(u32, WlSeat, u32)>, PopupFallbackReason> {
    let Some(req) = grab else {
        return Ok(None);
    };
    let topmost_ok = match (grab_stack.last().map(|e| e.key), parent_popup) {
        (None, None) => true,
        (Some(top), Some(pid)) => {
            top == WirePopupKey {
                host_id: key.host_id,
                popup_id: pid,
            }
        }
        (None, Some(_)) | (Some(_), None) => false,
    };
    if !topmost_ok {
        return if req.required {
            let reason = if parent_popup.is_some() && grab_stack.is_empty() {
                PopupFallbackReason::ParentNotGrabbed
            } else {
                PopupFallbackReason::GrabNotTopmost
            };
            Err(reason)
        } else {
            Ok(None)
        };
    }
    match seats.get(&req.seat) {
        Some(entry) => Ok(Some((req.seat, entry.seat.clone(), req.serial))),
        None if req.required => Err(PopupFallbackReason::StaleSerial),
        None => Ok(None),
    }
}

#[doc(hidden)] pub fn request_frame_callback(
    key: WirePopupKey,
    wl_surface: &WlSurface,
    qh: &QueueHandle<QueueState>,
    backend: &Backend,
    frame_state: &mut frame_callback::State,
    frame_callbacks: &mut FxHashMap<WirePopupKey, (u64, WlCallback)>,
) -> Option<u64> {
    let mut requested = None;
    for effect in frame_callback::step(frame_state, frame_callback::Event::Request) {
        let frame_callback::Effect::Request(cb_id) = effect;
        if let Some((_, prev)) = frame_callbacks.remove(&key) {
            backend.destroy_object(&prev.id()).ok();
        }
        let cb = wl_surface.frame(qh, (key, cb_id));
        frame_callbacks.insert(key, (cb_id, cb));
        requested = Some(cb_id);
    }
    requested
}

#[doc(hidden)] pub fn cancel_frame_callback(
    key: WirePopupKey,
    cb_id: u64,
    display_dead: bool,
    backend: &Backend,
    frame_state: &mut frame_callback::State,
    frame_callbacks: &mut FxHashMap<WirePopupKey, (u64, WlCallback)>,
) {
    let _ = frame_callback::step(frame_state, frame_callback::Event::Reset);
    if frame_callbacks
        .get(&key)
        .is_some_and(|(id, _)| *id == cb_id)
        && let Some((_, cb)) = frame_callbacks.remove(&key)
    {
        if display_dead {
            std::mem::forget(cb);
        } else {
            backend.destroy_object(&cb.id()).ok();
        }
    }
}

/// Resolves authoritative parent geometry for `xdg_popup.reposition`: nested popups clamp
/// against their parent popup's zero-origin configured geometry, never the root toplevel's CSD.
#[doc(hidden)] pub fn reposition_parent_geometry(
    key: WirePopupKey,
    staged: &FxHashMap<WirePopupKey, StagedConfigure>,
    root_window_geometry: Option<ParentGeometry>,
) -> Option<ParentGeometry> {
    match staged.get(&key).and_then(|s| s.parent_popup) {
        Some(parent_id) => {
            let pkey = WirePopupKey {
                host_id: key.host_id,
                popup_id: parent_id,
            };
            staged
                .get(&pkey)
                .and_then(|p| p.phase.latest_size())
                .map(|(w, h)| ParentGeometry::zero_origin(w, h))
                .or_else(|| staged.get(&key).and_then(|s| s.parent_geometry))
        }
        None => root_window_geometry.or_else(|| staged.get(&key).and_then(|s| s.parent_geometry)),
    }
}
