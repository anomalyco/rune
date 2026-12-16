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
//!   automatically sized to the container's bounds. On Windows, same-process child `HWND`s resize
//!   synchronously while cross-process `SetParent` children pass `SWP_ASYNCWINDOWPOS` so resizes
//!   post asynchronously when the foreign thread runs on a separate unattached input queue
//!   (preventing synchronous cross-process `SendMessage` stalls during `WM_SIZE` /
//!   `WM_PARENTNOTIFY`, though Win32 input-queue attachment—explicit `AttachThreadInput` or
//!   implicit cross-process parent/child input attachment—can still synchronize the two threads;
//!   reparent or close cross-process children before dropping the host slot). Unmounting the
//!   [`El`](crate::El) only hides the container (preserving web view / GPU state and
//!   [`NativeView::in_window`]); dropping the last clone detaches the container from its window
//!   and releases it. Closing a window detaches containers from that window without destroying
//!   live [`NativeView`] slots.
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

#[cfg(all(feature = "desktop-shell", any(target_os = "macos", target_os = "ios")))]
pub(crate) mod apple_mask;
pub(crate) mod cutout;
mod draw;
pub(crate) mod focus;
#[cfg(all(feature = "desktop-shell", target_os = "ios"))]
pub(crate) mod ios;
#[cfg(all(feature = "desktop-shell", any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
pub(crate) mod linux;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
pub(crate) mod macos;
#[cfg(any(not(feature = "desktop-shell"), not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))))]
mod stub;
#[cfg(not(feature = "desktop-shell"))]
#[path = "../desktop_shell_stubs/native_view.rs"]
mod stubs;
#[cfg(all(not(feature = "desktop-shell"), target_os = "ios"))]
pub(crate) use stubs::ios;
#[cfg(all(not(feature = "desktop-shell"), unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) use stubs::linux;
#[cfg(all(not(feature = "desktop-shell"), target_os = "macos"))]
pub(crate) use stubs::macos;
#[cfg(all(not(feature = "desktop-shell"), target_arch = "wasm32"))]
pub(crate) use stubs::web;
#[cfg(all(not(feature = "desktop-shell"), target_os = "windows"))]
pub(crate) use stubs::windows;
#[cfg(all(feature = "desktop-shell", any(test, target_arch = "wasm32")))]
pub(crate) mod web;
#[cfg(all(feature = "desktop-shell", any(test, target_os = "windows")))]
pub(crate) mod windows;

#[cfg(test)]
mod focus_tests;
#[cfg(all(feature = "desktop-shell", test, target_os = "macos"))]
mod macos_occlusion_tests;
#[cfg(all(feature = "desktop-shell", test, target_os = "macos"))]
mod macos_tests;
#[cfg(all(feature = "desktop-shell", test))]
mod occlusion_tests;
#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

pub use self::draw::NativeViewDraw;
#[allow(unused_imports)]
pub(crate) use self::draw::{
    AppliedState, NativeViewStamp, clip_and_inner_frames, dedup_last_indices, present_draws,
    shown_matches_draws,
};
use self::focus::{FocusDir, FocusInbox, PlatformFocusEvent};

use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle};

#[cfg(all(feature = "desktop-shell", target_os = "ios"))]
use self::ios::Backend;
#[cfg(all(feature = "desktop-shell", unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
use self::linux::Backend;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
use self::macos::Backend;
#[cfg(all(feature = "desktop-shell", target_arch = "wasm32"))]
use self::web::Backend;
#[cfg(all(feature = "desktop-shell", target_os = "windows"))]
use self::windows::Backend;
#[cfg(any(not(feature = "desktop-shell"), not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))))]
use self::stub::Backend;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Registers the native-view paint and host coordinator hooks on first [`NativeView`],
/// [`El::native_view`](crate::El::native_view), or [`El::native_view_under`](crate::El::native_view_under)
/// use.
#[inline]
pub(crate) fn register_native_view() {
    crate::runtime::hooks::register_native_view_paint();
    #[cfg(target_os = "macos")]
    macos::register_native_views();
    #[cfg(target_os = "windows")]
    windows::register_native_views();
    #[cfg(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ))]
    linux::register_native_views();
    #[cfg(target_arch = "wasm32")]
    web::register_native_views();
}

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
        register_native_view();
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
        cfg!(all(
            feature = "desktop-shell",
            any(
                target_os = "macos",
                target_os = "ios",
                target_os = "windows",
                target_arch = "wasm32",
                all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
            )
        ))
    }

    /// Whether the current target supports hosting a native view beneath Rune's canvas via
    /// [`El::native_view_under`](crate::El::native_view_under) (`true` on macOS and Windows).
    #[inline]
    pub const fn under_supported() -> bool {
        cfg!(all(feature = "desktop-shell", any(target_os = "macos", target_os = "windows")))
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

    /// Whether this slot currently hosts a Win32 child `HWND` inside its container window.
    ///
    /// Classic child `HWND`s always composite above DirectComposition targets (`topmost = false`),
    /// so [`El::native_view_under`](crate::El::native_view_under) falls back to
    /// [`NativeViewPlacement::Above`] when a child `HWND` is attached instead of punching a black
    /// hole through Rune's canvas.
    #[inline]
    pub(crate) fn has_windows_hwnd_child(&self) -> bool {
        #[cfg(target_os = "windows")]
        {
            self.inner.backend.has_subviews()
        }
        #[cfg(not(target_os = "windows"))]
        {
            false
        }
    }

    /// Returns this slot's non-owning DirectComposition container `IDCompositionVisual*` on
    /// Windows when hosted via [`El::native_view_under`](crate::El::native_view_under) on a live
    /// DirectComposition window, or `None` before presentation, off the UI thread, or after device
    /// loss/window close.
    ///
    /// Embedders such as WebView2 (`ICoreWebView2CompositionController::put_RootVisualTarget`) or
    /// custom DXGI/DirectComposition visual trees attach their visual content to this container
    /// visual and re-bind whenever [`Self::dcomp_generation`] changes.
    #[cfg(target_os = "windows")]
    #[inline]
    pub fn dcomp_visual(&self) -> Option<*mut std::ffi::c_void> {
        self.inner.backend.dcomp_visual()
    }

    /// Returns the non-owning `IDCompositionDevice*` that created [`Self::dcomp_visual`] on
    /// Windows, or `None` when no DirectComposition under-visual is bound.
    #[cfg(target_os = "windows")]
    #[inline]
    pub fn dcomp_device(&self) -> Option<*mut std::ffi::c_void> {
        self.inner.backend.dcomp_device()
    }

    /// Monotonic non-zero generation of the active DirectComposition device/visual binding on
    /// Windows, or `0` when unbound or queried off the UI thread.
    ///
    /// Changes across GPU device loss or window reparenting so embedders know when to re-attach
    /// their composition visuals to [`Self::dcomp_visual`].
    #[cfg(target_os = "windows")]
    #[inline]
    pub fn dcomp_generation(&self) -> u64 {
        self.inner.backend.dcomp_generation()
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

impl crate::El {
    /// Hosts an app-owned platform view (`NSView` on macOS, `UIView` on iOS, `HWND` on Windows,
    /// X11/Wayland child on Linux, DOM `<div>` on web) at this element's laid-out box using a
    /// cloneable [`NativeView`] slot.
    ///
    /// The slot's container is positioned, clipped to enclosing rectangular clips and the window,
    /// rounded to this element's corner radius, faded to its effective opacity, stacked above
    /// Rune's GPU content in paint order, hidden while unmounted or behind an active
    /// [`El::modal`](Self::modal), and made non-hit-testable inside [`El::inert`](Self::inert).
    ///
    /// On Windows, direct child `HWND`s auto-resize to fill the container: same-process children
    /// resize synchronously, while cross-process `SetParent` children pass `SWP_ASYNCWINDOWPOS` so
    /// resizes post asynchronously when the foreign thread runs on an unattached input queue
    /// (Win32 input-queue attachment—explicit `AttachThreadInput` or implicit cross-process
    /// parent/child input attachment—can still synchronize the two threads).
    ///
    /// Occupied hosts participate in Rune's Tab order: entering via `Tab`, `Shift+Tab`, or
    /// programmatic focus hands platform first responder to the hosted subview tree after the
    /// frame (first key view forward, last key view backward on macOS; `becomeFirstResponder`
    /// on iOS), leaving restores first responder to Rune's view, and tabbing past the hosted
    /// view's first/last key view advances back into Rune's Tab order.
    ///
    /// On unsupported targets (such as Android) and in headless runs, the element lays out
    /// normally, draws its own fill and border, and reports its placement through
    /// [`Runtime::native_views`](crate::Runtime::native_views).
    ///
    /// ```
    /// use rune::{NativeView, el};
    ///
    /// let slot = NativeView::new();
    /// let _host = el().size(320.0, 200.0).radius(8.0).native_view(&slot);
    /// ```
    pub fn native_view(mut self, view: &NativeView) -> Self {
        register_native_view();
        rune_render::layers::register_layer_effects();
        self.cold_mut().native_view = Some(view.with_placement(NativeViewPlacement::Above));
        self
    }

    /// Hosts an app-owned platform view beneath Rune's canvas so Rune's UI, borders, overlays,
    /// and glass draw over it on targets where [`NativeView::under_supported`] is `true` (macOS
    /// and Windows).
    ///
    /// Punches a transparent hole through Rune's canvas at this element's paint position (after
    /// ancestor backgrounds and outer shadows, before borders, outlines, and children). While
    /// inside an isolated layer (rotated, cached, or group-isolated), the under-host hides rather
    /// than flipping above. Behind an active [`El::modal`](Self::modal), the under-host stays
    /// visible with hit-testing and assistive focus disabled so the modal renders over it.
    ///
    /// On Windows, Rune hosts a DirectComposition visual beneath its swap chain and exposes its
    /// container via `NativeView::dcomp_visual`, `NativeView::dcomp_device`, and
    /// `NativeView::dcomp_generation` (suitable for WebView2 visual hosting and custom DXGI
    /// visuals). If a classic Win32 child `HWND` is attached via `HasWindowHandle`, Rune
    /// automatically degrades to [`NativeViewPlacement::Above`] so child `HWND`s never show a
    /// punched black hole.
    ///
    /// On targets where [`NativeView::under_supported`] is `false`, records
    /// [`NativeViewPlacement::Above`] gracefully.
    pub fn native_view_under(mut self, view: &NativeView) -> Self {
        register_native_view();
        rune_render::layers::register_layer_effects();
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
        register_native_view();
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
