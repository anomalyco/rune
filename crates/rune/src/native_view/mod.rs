//! Hosted platform views (`El::native_view`, [`NativeView`]): place an app-owned native view
//! (`NSView` on macOS, `UIView` on iOS, `HWND` on Windows, X11 child window or Wayland
//! `wl_subsurface` on Linux, DOM `<div>` on web) inside Rune's layout.
//!
//! Apps create a cloneable [`NativeView`] slot in state with [`NativeView::new`], place it in the
//! view tree with [`El::native_view`](crate::El::native_view), and attach their own platform view
//! (such as a `WKWebView`, `MKMapView`, `NSTextField`, or camera preview) as a subview of the
//! slot's empty container obtained through [`winit::raw_window_handle::HasWindowHandle`].
//!
//! - **Ownership:** Rune owns only the empty host container. Every direct subview added to it is
//!   automatically sized to the container's bounds. Unmounting the [`El`](crate::El) only hides
//!   the container (preserving web view / GPU state and [`NativeView::in_window`]); dropping the
//!   last clone detaches the container from its window and releases it. Closing a window detaches
//!   containers from that window without destroying live [`NativeView`] slots.
//! - **Synchronization:** On macOS, frame, rectangular scroll/ancestor clip, corner radius,
//!   opacity, hit-test gating, paint order, and hide transitions commit inside the same
//!   `CATransaction` as the Metal drawable (sharing `presentsWithTransaction` with
//!   `El::system_material` and dropping it automatically once settled). On iOS, container frames
//!   and clips commit inside an action-disabled `CATransaction` each drawn frame.
//! - **Modals, non-modal overlays, and `El::inert`:** Because native subviews composite above
//!   `CAMetalLayer` / Win32 swap chains, a host behind an active [`El::modal`](crate::El::modal)
//!   is omitted from [`Runtime::native_views`] and hidden until the modal closes (and skipped in
//!   Tab order). Non-modal overlays painted above a host (anchored popovers, popup menu
//!   fallbacks, `El::help` tooltips, toasts, drag previews, and higher `paint_order` elements)
//!   are recorded on [`NativeViewDraw::occluders`] and punched out of the host's visible and
//!   hit-test region (`CAShapeLayer` mask + `hitTest:` cutout on macOS and iOS; subtracted
//!   `HRGN` via `SetWindowRgn` on Windows). A host inside an [`El::inert`](crate::El::inert)
//!   subtree without a modal stays visible with hit-testing disabled (`inert: true`) and is
//!   skipped in Tab order.
//! - **Linux lazy backing and limits:** On Linux, [`NativeView::new`] starts unbacked
//!   (`is_backed() == false`, `in_window() == false`) until attached to a live X11 or Wayland
//!   window, and implements both [`HasWindowHandle`] and [`HasDisplayHandle`]. X11 (behind the
//!   `x11` feature) hosts a two-window child pair via `x11rb` + `shape` (hiding rather than
//!   misclipping when SHAPE is unavailable for occlusion or `El::inert`). Wayland hosts a
//!   synchronized `wl_subsurface` on winit's shared `wl_display` for same-connection renderers
//!   (GTK/WebKitGTK opens its own `wl_display` and is not supported by raw `wl_subsurface` in v1),
//!   avoids attaching a conflicting `wp_viewport`, hides whenever partially clipped or occluded,
//!   and opts out of programmatic Tab entry in v1 (declare content via [`NativeView::set_occupied`]
//!   and use [`NativeView::tabbed_out`] when forwarding input).
//! - **Cross-platform:** On unsupported targets (such as Android) or when created off the main
//!   thread in headless tests on Apple platforms, [`NativeView`] stays a lightweight cloneable
//!   token whose [`HasWindowHandle::window_handle`] and [`HasDisplayHandle::display_handle`]
//!   return `Err(HandleError::Unavailable)` and whose [`NativeView::in_window`] returns `false`,
//!   while layout, clipping, and [`Runtime::native_views`] remain identical so apps compile
//!   without `#[cfg]` clutter.

#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) mod apple_mask;
pub(crate) mod cutout;
pub(crate) mod focus;
#[cfg(target_os = "ios")]
pub(crate) mod ios;
pub(crate) mod linux;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
mod stub;
pub(crate) mod web;
pub(crate) mod windows;

#[cfg(test)]
mod focus_tests;
#[cfg(all(test, target_os = "macos"))]
mod macos_occlusion_tests;
#[cfg(all(test, target_os = "macos"))]
mod macos_tests;
#[cfg(test)]
mod occlusion_tests;
#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::Occluder;

use self::cutout::{ClipCutout, clip_cutouts_from_draw};
use self::focus::{FocusDir, FocusInbox, PlatformFocusEvent};

use rune_motion::NodeId;
use winit::raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle};

#[cfg(target_os = "ios")]
use self::ios::Backend;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
use self::linux::Backend;
#[cfg(target_os = "macos")]
use self::macos::Backend;
#[cfg(target_arch = "wasm32")]
use self::web::Backend;
#[cfg(target_os = "windows")]
use self::windows::Backend;
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
use self::stub::Backend;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Where a hosted [`NativeView`] composites relative to Rune's canvas.
///
/// - [`Self::Above`] (the default, used by [`El::native_view`](crate::El::native_view)) stacks
///   the hosted container above Rune's canvas.
/// - [`Self::Under`] (used by [`El::native_view_under`](crate::El::native_view_under) on targets
///   where [`NativeView::under_supported`] is `true`) stacks the hosted container beneath Rune's
///   canvas and punches a transparent hole at the element's paint position so Rune's UI, overlays,
///   and glass composite cleanly over it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NativeViewPlacement {
    /// Hosted above Rune's canvas (default).
    #[default]
    Above,
    /// Hosted beneath Rune's canvas so Rune's UI and glass draw over it.
    Under,
}

/// Stable process-unique identifier for a [`NativeView`] slot.
///
/// Every clone of a [`NativeView`] shares the same [`NativeViewId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NativeViewId(u64);

impl NativeViewId {
    fn next() -> Self {
        Self(NEXT_ID.fetch_add(1, Ordering::Relaxed))
    }

    /// Raw numeric identifier (always non-zero).
    #[inline]
    pub const fn get(self) -> u64 {
        self.0
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    #[inline]
    pub(crate) const fn from_raw(raw: u64) -> Option<Self> {
        if raw == 0 { None } else { Some(Self(raw)) }
    }
}

pub(crate) struct NativeViewInner {
    pub(crate) id: NativeViewId,
    pub(crate) backend: Backend,
    pub(crate) inbox: RefCell<Option<Weak<FocusInbox>>>,
    pub(crate) occupied: Cell<bool>,
}

/// A cloneable slot that hosts an app-owned platform view (`NSView` on macOS, `UIView` on iOS)
/// inside Rune's layout via [`El::native_view`](crate::El::native_view).
///
/// Build your platform view into the slot's container using
/// [`winit::raw_window_handle::HasWindowHandle`] once [`Self::in_window`] is `true` (or on first
/// frame when embedding a plain `NSView`/`UIView`). Clones share one underlying container view;
/// the handle is single-threaded (`!Send`, `!Sync`) so platform views are never accessed or
/// released off the UI thread.
///
/// ```
/// use rune::{Env, NativeView, Runtime, el};
///
/// let slot = NativeView::new();
/// let same = slot.clone();
/// assert_eq!(slot, same);
/// assert_eq!(slot.id(), same.id());
///
/// let mut rt = Runtime::new(
///     slot,
///     |s, _| el().child(el().size(320.0, 200.0).radius(12.0).native_view(s)),
///     (400.0, 300.0),
///     Env::default(),
/// );
/// rt.frame(0.0);
/// assert_eq!(rt.native_views().len(), 1);
/// assert_eq!(rt.native_views()[0].rect, [0.0, 0.0, 320.0, 200.0]);
/// ```
#[derive(Clone)]
pub struct NativeView {
    inner: Rc<NativeViewInner>,
    placement: NativeViewPlacement,
}

impl NativeView {
    /// Creates a new empty native view container slot.
    ///
    /// On macOS and iOS, calling this on the main thread allocates an empty host container
    /// (`NSView` or `UIView`) that automatically resizes its direct subviews to its bounds.
    /// Off the main thread or on platforms without native view hosting yet, returns an unbacked
    /// slot whose [`HasWindowHandle::window_handle`] returns `Err(HandleError::Unavailable)`.
    pub fn new() -> Self {
        let id = NativeViewId::next();
        Self {
            inner: Rc::new(NativeViewInner {
                id,
                backend: Backend::new(id),
                inbox: RefCell::new(None),
                occupied: Cell::new(false),
            }),
            placement: NativeViewPlacement::Above,
        }
    }

    /// Whether the current target supports native view hosting (`true` on macOS, iOS, Windows,
    /// Linux/desktop Unix, and browser `wasm32`).
    ///
    /// On Linux, X11 backing is compiled behind the `x11` feature and Wayland `wl_subsurface`
    /// backing is always available.
    #[inline]
    pub const fn is_supported() -> bool {
        cfg!(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "windows",
            target_arch = "wasm32",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        ))
    }

    /// Whether the current target supports hosting a native view beneath Rune's canvas via
    /// [`El::native_view_under`](crate::El::native_view_under) (`true` on macOS).
    #[inline]
    pub const fn under_supported() -> bool {
        cfg!(target_os = "macos")
    }

    #[inline]
    pub(crate) const fn placement(&self) -> NativeViewPlacement {
        self.placement
    }

    #[inline]
    fn with_placement(&self, placement: NativeViewPlacement) -> Self {
        Self {
            inner: Rc::clone(&self.inner),
            placement,
        }
    }

    /// Stable process-unique identifier shared across all clones of this slot.
    #[inline]
    pub fn id(&self) -> NativeViewId {
        self.inner.id
    }

    /// Whether this slot currently owns a live platform container view.
    ///
    /// Always `false` on unsupported targets, when created off the main thread, or when queried
    /// off the main thread. On Linux, backing is lazy: `is_backed()` stays `false` until the slot
    /// is attached to a live X11 or Wayland window (`in_window() == true`).
    #[inline]
    pub fn is_backed(&self) -> bool {
        self.inner.backend.is_backed()
    }

    /// Whether the host container is currently attached to a live OS window.
    ///
    /// Useful before constructing child views such as `WKWebView` / `wry` or Linux X11/Wayland
    /// embedders that require a live window and display handle. Stays `true` while an unmounted
    /// element is merely hidden in its window, and becomes `false` when the window closes or
    /// before the first frame presents.
    #[inline]
    pub fn in_window(&self) -> bool {
        self.inner.backend.in_window()
    }

    /// Declares whether the app currently hosts content inside this slot.
    ///
    /// [`Self::has_subviews`] returns `true` whenever either this explicit bit is set or the
    /// platform backend detects an attached child view (macOS, iOS, Windows, Web, X11). Needed on
    /// Wayland (where core `wl_subsurface` cannot query attached subsurfaces or buffers from the
    /// compositor) and for embedders that render directly onto the exposed container surface.
    #[inline]
    pub fn set_occupied(&self, occupied: bool) {
        self.inner.occupied.set(occupied);
    }

    /// Whether the app explicitly declared this slot occupied via [`Self::set_occupied`].
    #[inline]
    pub fn is_occupied(&self) -> bool {
        self.inner.occupied.get()
    }

    /// Whether the app has attached content to this container (either detected from platform child
    /// views or declared via [`Self::set_occupied`]).
    ///
    /// Empty slots are skipped in keyboard Tab navigation. On Linux/Wayland, core
    /// `wl_subsurface` cannot receive programmatic `wl_keyboard` focus handoff, so Wayland-backed
    /// slots opt out of Tab entry in v1 even when occupied.
    #[inline]
    pub fn has_subviews(&self) -> bool {
        self.inner.occupied.get() || self.inner.backend.has_subviews()
    }

    /// Returns this slot's browser host container `<div>` on `wasm32`, if backed by a live DOM
    /// document.
    ///
    /// Apps can append an `<iframe>` (with their own `sandbox` / `allow` attributes) or any
    /// custom DOM subtree directly into this container, or use [`Self::attach_element`]. Direct
    /// children are automatically sized to fill the container bounds.
    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub fn html_element(&self) -> Option<web_sys::HtmlElement> {
        self.inner.backend.html_element()
    }

    /// Attaches `element` (for example an `<iframe>` or custom widget) as a direct child of this
    /// slot's browser host container `<div>` on `wasm32`.
    ///
    /// Returns `true` when attached, or `false` if this slot is unbacked or DOM insertion failed.
    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub fn attach_element(&self, element: &web_sys::Element) -> bool {
        self.inner.backend.attach_element(element)
    }

    /// Detaches `element` from this slot's browser host container `<div>` on `wasm32` if it is
    /// currently a direct child of this container.
    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub fn detach_element(&self, element: &web_sys::Element) -> bool {
        self.inner.backend.detach_element(element)
    }

    /// Reports that the user tabbed past the end (`backward: false`) or before the start
    /// (`backward: true`) of this hosted platform view, asking Rune to advance focus to the next
    /// or previous element in its Tab order and reclaim platform first responder.
    ///
    /// Standard macOS key-view loops (`NSTextField`, `WKWebView`, custom `NSView`s) and
    /// unused iOS hardware-keyboard Tab presses report exit automatically; call this from custom
    /// delegates or platform views that consume Tab themselves.
    pub fn tabbed_out(&self, backward: bool) {
        let inbox = self.inner.inbox.borrow().as_ref().and_then(Weak::upgrade);
        if let Some(inbox) = inbox {
            inbox.push(PlatformFocusEvent::TabbedOut {
                view: self.inner.id,
                dir: FocusDir::from_back(backward),
            });
        }
    }

    /// Attaches this slot to the active window's focus event inbox.
    #[cfg(test)]
    pub(crate) fn set_inbox(&self, inbox: Option<Weak<FocusInbox>>) {
        *self.inner.inbox.borrow_mut() = inbox;
    }

    /// Whether this slot participates in Rune's Tab order (occupied by at least one subview and
    /// backed by a platform that supports programmatic keyboard focus handoff).
    #[inline]
    pub(crate) fn takes_tab_focus(&self) -> bool {
        if !self.inner.backend.supports_tab_focus() {
            return false;
        }
        self.has_subviews()
    }

    #[cfg(test)]
    pub(crate) fn set_test_occupied(&self, occupied: bool) {
        self.set_occupied(occupied);
    }

    #[inline]
    pub(crate) fn downgrade(&self) -> Weak<NativeViewInner> {
        Rc::downgrade(&self.inner)
    }

    #[cfg(any(test, target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[inline]
    #[allow(dead_code)]
    pub(crate) fn strong_count(&self) -> usize {
        Rc::strong_count(&self.inner)
    }
}

impl Default for NativeView {
    fn default() -> Self {
        Self::new()
    }
}

impl PartialEq for NativeView {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.inner, &other.inner) && self.placement == other.placement
    }
}

impl Eq for NativeView {}

impl Hash for NativeView {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.inner.id.hash(state);
        self.placement.hash(state);
    }
}

impl fmt::Debug for NativeView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeView")
            .field("id", &self.inner.id.0)
            .field("backed", &self.is_backed())
            .field("in_window", &self.in_window())
            .finish()
    }
}

impl HasWindowHandle for NativeView {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        self.inner.backend.window_handle()
    }
}

impl HasDisplayHandle for NativeView {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.inner.backend.display_handle()
    }
}

/// One visible [`El::native_view`](crate::El::native_view) element as built this frame, in paint
/// order and in the window's physical pixels (divide by the window scale for points via
/// [`Self::points`]).
///
/// Elements that are unmounted, zero-sized, dimmed out (`opacity <= 0.001`), wholly clipped by a
/// scroll view, clipping ancestor, or window edge, or covered by an active
/// [`El::modal`](crate::El::modal) are omitted so the platform host hides their container.
/// Elements inside an [`El::inert`](crate::El::inert) subtree without a modal remain listed with
/// [`Self::inert`] set to `true` so the container stays visible while ignoring hit tests.
#[derive(Clone)]
#[non_exhaustive]
pub struct NativeViewDraw {
    /// The element's identity, stable across frames while it stays mounted.
    pub id: NodeId,
    /// The hosted [`NativeView`] slot's unique identity.
    pub view_id: NativeViewId,
    /// Full unclipped element frame `[x, y, width, height]` from the window's top left, in
    /// physical pixels.
    pub rect: [f32; 4],
    /// Visible rectangular clip `[x, y, width, height]` from the window's top left, in physical
    /// pixels, when enclosing clips or the window bounds cut into [`Self::rect`], or `None` when
    /// wholly visible.
    pub clip: Option<[f32; 4]>,
    /// Corner radius in physical pixels (largest corner), clamped to half the shorter side of
    /// [`Self::rect`].
    pub radius: f32,
    /// Continuous corners (`El::continuous_corners`).
    pub continuous: bool,
    /// Effective opacity in `0.0..=1.0`, ancestors included.
    pub opacity: f32,
    /// Whether this hosted container composites above or beneath Rune's canvas.
    pub placement: NativeViewPlacement,
    /// Inside an [`El::inert`](crate::El::inert) subtree or behind a modal when hosted under the
    /// canvas: container stays visible, hit-testing is disabled, and Tab skips it.
    pub inert: bool,
    /// Whether this hosted native view is exempted from system Smart Invert
    /// (`UIView.accessibilityIgnoresInvertColors` on iOS; `true` by default unless opted out via
    /// `El::ignores_invert_colors(false)`).
    pub ignores_invert_colors: bool,
    /// Visible Rune surfaces painted strictly above this hosted view that intersect its visible
    /// bounds (anchored popovers, popup menu fallbacks, `El::help` tooltips, toasts, drag
    /// previews, and higher `paint_order` overlays), in back-to-front paint order and physical
    /// pixels (matching [`Self::rect`] and [`Self::clip`]).
    ///
    /// Empty when nothing is drawn above this view. Platform hosts automatically cut these
    /// regions out of the hosted container's visible and hit-test area, and apps with custom
    /// child-view integration can read them directly via [`Self::occluders_points`].
    pub occluders: Vec<Occluder>,
    /// Weak handle to the slot so the frame draw list never extends a dropped [`NativeView`]'s
    /// lifetime.
    #[cfg_attr(
        not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "windows",
            target_arch = "wasm32",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        )),
        allow(dead_code)
    )]
    pub(crate) weak: Weak<NativeViewInner>,
    /// Start index in `RuntimeCore::instances` of the 3-instance `BlendMode::DstOut` hole punch
    /// emitted for a root-pass [`NativeViewPlacement::Under`] draw, used to neutralize earlier
    /// duplicate punches when the same slot mounts again later in the same frame.
    pub(crate) punch_at: Option<usize>,
}

impl NativeViewDraw {
    /// The element's full frame, optional visible clip rect, and corner radius in window points,
    /// given the window backing scale (`Runtime::window_scale`).
    pub fn points(&self, scale: f32) -> ([f64; 4], Option<[f64; 4]>, f64) {
        let s = f64::from(scale.max(1e-3));
        (
            self.rect.map(|v| f64::from(v) / s),
            self.clip.map(|c| c.map(|v| f64::from(v) / s)),
            f64::from(self.radius) / s,
        )
    }

    /// Visible Rune surfaces drawn above this view converted to window points using the window
    /// backing scale (`Runtime::window_scale`).
    pub fn occluders_points(&self, scale: f32) -> Vec<Occluder> {
        let s = scale.max(1e-3);
        self.occluders
            .iter()
            .map(|occ| Occluder {
                rect: occ.rect.map(|v| v / s),
                radii: occ.radii.map(|v| v / s),
                alpha: occ.alpha,
                color: occ.color,
            })
            .collect()
    }

    /// Compact fingerprint for idle-frame comparison (`window::surface::Presented`) without
    /// retaining any reference to the [`NativeView`] allocation.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn stamp(&self) -> NativeViewStamp {
        NativeViewStamp {
            id: self.id,
            view_id: self.view_id,
            rect: self.rect,
            clip: self.clip,
            radius: self.radius,
            continuous: self.continuous,
            opacity: self.opacity,
            placement: self.placement,
            inert: self.inert,
            ignores_invert_colors: self.ignores_invert_colors,
            occluders: self.occluders.clone(),
        }
    }

    /// Upgrades the slot if at least one strong [`NativeView`] clone is still alive.
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_arch = "wasm32",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        test,
    ))]
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn upgrade_inner(&self) -> Option<Rc<NativeViewInner>> {
        self.weak.upgrade()
    }
}

impl PartialEq for NativeViewDraw {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.view_id == other.view_id
            && self.rect == other.rect
            && self.clip == other.clip
            && self.radius == other.radius
            && self.continuous == other.continuous
            && self.opacity == other.opacity
            && self.placement == other.placement
            && self.inert == other.inert
            && self.ignores_invert_colors == other.ignores_invert_colors
            && self.occluders == other.occluders
    }
}

impl fmt::Debug for NativeViewDraw {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeViewDraw")
            .field("id", &self.id)
            .field("view_id", &self.view_id)
            .field("rect", &self.rect)
            .field("clip", &self.clip)
            .field("radius", &self.radius)
            .field("continuous", &self.continuous)
            .field("opacity", &self.opacity)
            .field("placement", &self.placement)
            .field("inert", &self.inert)
            .field("ignores_invert_colors", &self.ignores_invert_colors)
            .field("occluders", &self.occluders)
            .finish()
    }
}

/// Snapshot of a [`NativeViewDraw`] stored by `window::surface::Presented` so resting frames
/// never pin `NativeView` allocations and still detect every geometry, occlusion, or state change.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NativeViewStamp {
    pub(crate) id: NodeId,
    pub(crate) view_id: NativeViewId,
    pub(crate) rect: [f32; 4],
    pub(crate) clip: Option<[f32; 4]>,
    pub(crate) radius: f32,
    pub(crate) continuous: bool,
    pub(crate) opacity: f32,
    pub(crate) placement: NativeViewPlacement,
    pub(crate) inert: bool,
    pub(crate) ignores_invert_colors: bool,
    pub(crate) occluders: Vec<Occluder>,
}

impl crate::El {
    /// Hosts an app-owned platform view (`NSView` on macOS, `UIView` on iOS) at this element's
    /// laid-out box using a cloneable [`NativeView`] slot.
    ///
    /// The slot's container is positioned, clipped to enclosing rectangular clips and the window,
    /// rounded to this element's corner radius, faded to its effective opacity, stacked above
    /// Rune's GPU content in paint order, hidden while unmounted or behind an active
    /// [`El::modal`](Self::modal), and made non-hit-testable inside [`El::inert`](Self::inert).
    ///
    /// Occupied hosts participate in Rune's Tab order: entering via `Tab`, `Shift+Tab`, or
    /// programmatic focus hands platform first responder to the hosted subview tree after the
    /// frame (first key view forward, last key view backward on macOS; `becomeFirstResponder`
    /// on iOS), leaving restores first responder to Rune's view, and tabbing past the hosted
    /// view's first/last key view advances back into Rune's Tab order.
    ///
    /// On targets without native view hosting yet (Linux, Android, web) and in headless
    /// runs, the element lays out normally, draws its own fill and border, and reports its
    /// placement through [`Runtime::native_views`](crate::Runtime::native_views).
    ///
    /// ```
    /// use rune::{NativeView, el};
    ///
    /// let slot = NativeView::new();
    /// let _host = el().size(320.0, 200.0).radius(8.0).native_view(&slot);
    /// ```
    pub fn native_view(mut self, view: &NativeView) -> Self {
        self.cold_mut().native_view = Some(view.with_placement(NativeViewPlacement::Above));
        self
    }

    /// Hosts an app-owned platform view beneath Rune's canvas so Rune's UI, borders, overlays,
    /// and glass draw over it on targets where [`NativeView::under_supported`] is `true` (macOS).
    ///
    /// Punches a transparent hole through Rune's canvas at this element's paint position (after
    /// ancestor backgrounds and outer shadows, before borders, outlines, and children). While
    /// inside an isolated layer (rotated, cached, or group-isolated), the under-host hides rather
    /// than flipping above. Behind an active [`El::modal`](Self::modal), the under-host stays
    /// visible with hit-testing and VoiceOver disabled so the modal renders over it.
    ///
    /// On targets where [`NativeView::under_supported`] is `false`, records
    /// [`NativeViewPlacement::Above`] gracefully.
    pub fn native_view_under(mut self, view: &NativeView) -> Self {
        let placement = if NativeView::under_supported() {
            NativeViewPlacement::Under
        } else {
            NativeViewPlacement::Above
        };
        self.cold_mut().native_view = Some(view.with_placement(placement));
        self
    }

    #[cfg(test)]
    pub(crate) fn native_view_with_placement(
        mut self,
        view: &NativeView,
        placement: NativeViewPlacement,
    ) -> Self {
        self.cold_mut().native_view = Some(view.with_placement(placement));
        self
    }
}

impl<S: 'static> crate::Runtime<S> {
    /// The visible [`El::native_view`](crate::El::native_view) elements of the last built frame,
    /// in paint order and physical pixels ([`NativeViewDraw`]).
    ///
    /// ```
    /// # use rune::{Env, NativeView, Runtime, el};
    /// let slot = NativeView::new();
    /// let mut rt = Runtime::new(
    ///     slot,
    ///     |s, _| el().child(el().size(120.0, 80.0).radius(10.0).native_view(s)),
    ///     (200.0, 200.0),
    ///     Env::default(),
    /// );
    /// rt.frame(0.0);
    /// let draw = &rt.native_views()[0];
    /// assert_eq!(draw.points(rt.window_scale()), ([0.0, 0.0, 120.0, 80.0], None, 10.0));
    /// ```
    pub fn native_views(&self) -> &[NativeViewDraw] {
        self.core().native_views()
    }
}

/// The native view draws and window backing scale to hand to the platform host.
///
/// `NativeViewDraw` rects, clips, and radii are in physical device pixels while `NSView`/`UIView`
/// frames live in window points, so this uses `window_scale()` rather than `env.scale`
/// (`window_scale * zoom`).
#[cfg_attr(
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_arch = "wasm32",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    )),
    allow(dead_code)
)]
#[inline]
pub(crate) fn present_draws(rt: &crate::runtime::RuntimeCore) -> (&[NativeViewDraw], f32) {
    (rt.native_views(), rt.window_scale())
}

/// Splits a draw's window-point full `rect` and optional visible `clip` into:
/// - `clip_frame`: outer clipping container frame in the host view's top-left point coordinates;
/// - `inner_frame`: inner container frame relative to `clip_frame`, preserving the full unclipped
///   width/height so scrolled subviews are clipped rather than resized.
#[inline]
pub(crate) fn clip_and_inner_frames(rect: [f64; 4], clip: Option<[f64; 4]>) -> ([f64; 4], [f64; 4]) {
    match clip {
        Some(c) => (
            [c[0], c[1], c[2].max(0.0), c[3].max(0.0)],
            [rect[0] - c[0], rect[1] - c[1], rect[2].max(0.0), rect[3].max(0.0)],
        ),
        None => (
            [rect[0], rect[1], rect[2].max(0.0), rect[3].max(0.0)],
            [0.0, 0.0, rect[2].max(0.0), rect[3].max(0.0)],
        ),
    }
}

/// Last-applied point-space properties for one visible hosted native view slot.
#[cfg_attr(not(any(target_os = "macos", target_os = "ios", test)), allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AppliedState {
    pub(crate) view_id: NativeViewId,
    pub(crate) clip_frame: [f64; 4],
    pub(crate) inner_frame: [f64; 4],
    pub(crate) radius: f64,
    pub(crate) continuous: bool,
    pub(crate) alpha: f64,
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(crate) placement: NativeViewPlacement,
    pub(crate) hit_enabled: bool,
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) ignores_invert_colors: bool,
    pub(crate) cutouts: Vec<ClipCutout>,
}

impl AppliedState {
    #[cfg_attr(not(any(target_os = "macos", target_os = "ios", test)), allow(dead_code))]
    #[inline]
    pub(crate) fn from_draw(draw: &NativeViewDraw, scale: f32) -> Self {
        let (rect, clip, radius) = draw.points(scale);
        let (clip_frame, inner_frame) = clip_and_inner_frames(rect, clip);
        let cutouts = clip_cutouts_from_draw(clip_frame, &draw.occluders, scale);
        Self {
            view_id: draw.view_id,
            clip_frame,
            inner_frame,
            radius,
            continuous: draw.continuous,
            alpha: f64::from(draw.opacity.clamp(0.0, 1.0)),
            placement: draw.placement,
            hit_enabled: !draw.inert,
            ignores_invert_colors: draw.ignores_invert_colors,
            cutouts,
        }
    }
}

/// Deduplicates `draws` by [`NativeViewId`] in painter's order (last draw wins if the same slot
/// appears twice in one frame), preserving relative z-order of each winner.
pub(crate) fn dedup_last_indices(draws: &[NativeViewDraw]) -> Vec<usize> {
    let mut out = Vec::with_capacity(draws.len());
    for (idx, draw) in draws.iter().enumerate() {
        if !draws[idx + 1..].iter().any(|later| later.view_id == draw.view_id) {
            out.push(idx);
        }
    }
    out
}

/// Whether `shown` (currently visible slots in front-to-back paint order) exactly matches `draws`
/// at `scale`, including order, geometry, clip, corner radius/curve, alpha, and hit-test state.
#[cfg_attr(not(any(target_os = "macos", target_os = "ios", test)), allow(dead_code))]
pub(crate) fn shown_matches_draws(
    shown: &[AppliedState],
    draws: &[NativeViewDraw],
    scale: f32,
) -> bool {
    let winners = dedup_last_indices(draws);
    if shown.len() != winners.len() {
        return false;
    }
    shown
        .iter()
        .zip(winners)
        .all(|(cur, idx)| *cur == AppliedState::from_draw(&draws[idx], scale))
}