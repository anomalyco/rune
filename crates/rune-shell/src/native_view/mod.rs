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
//!   (GTK/WebKitGTK opens its own `wl_display` and requires X11/XWayland rather than raw
//!   `wl_subsurface`), avoids attaching a conflicting `wp_viewport`, hides whenever occluded or
//!   partially clipped (unless opted into [`NativeView::set_self_clipped`]),
//!   and opts out of programmatic Tab entry in v1 (declare content via [`NativeView::set_occupied`]
//!   and use [`NativeView::tabbed_out`] when forwarding input).
//! - **Cross-platform:** On unsupported targets (such as Android) or when created off the main
//!   thread in headless tests on Apple platforms, [`NativeView`] stays a lightweight cloneable
//!   token whose [`HasWindowHandle::window_handle`] and [`HasDisplayHandle::display_handle`]
//!   return `Err(HandleError::Unavailable)` and whose [`NativeView::in_window`] returns `false`,
//!   while layout, clipping, and [`Runtime::native_views`] remain identical so apps compile
//!   without `#[cfg]` clutter.

#[cfg(all(feature = "desktop-shell", any(target_os = "macos", target_os = "ios")))]
#[doc(hidden)] pub mod apple_mask;
#[doc(hidden)] pub mod cutout;
#[doc(hidden)] pub mod draw;
#[doc(hidden)] pub mod focus;
mod options;
#[cfg(all(feature = "desktop-shell", target_os = "ios"))]
#[doc(hidden)] pub mod ios;
#[cfg(all(feature = "desktop-shell", any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
#[doc(hidden)] pub mod linux;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
#[doc(hidden)] pub mod macos;
#[cfg(any(not(feature = "desktop-shell"), not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))))]
#[doc(hidden)] pub mod stub;
#[cfg(not(feature = "desktop-shell"))]
#[path = "../desktop_shell_stubs/native_view.rs"]
#[doc(hidden)] pub mod stubs;
#[cfg(all(not(feature = "desktop-shell"), target_os = "ios"))]
#[doc(hidden)] pub use stubs::ios;
#[cfg(all(not(feature = "desktop-shell"), unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub use stubs::linux;
#[cfg(all(not(feature = "desktop-shell"), target_os = "macos"))]
#[doc(hidden)] pub use stubs::macos;
#[cfg(all(not(feature = "desktop-shell"), target_arch = "wasm32"))]
#[doc(hidden)] pub use stubs::web;
#[cfg(all(not(feature = "desktop-shell"), target_os = "windows"))]
#[doc(hidden)] pub use stubs::windows;
#[cfg(all(feature = "desktop-shell", any(test, feature = "test-hooks", target_arch = "wasm32")))]
#[doc(hidden)] pub mod web;
#[cfg(all(feature = "desktop-shell", any(test, feature = "test-hooks", target_os = "windows")))]
#[doc(hidden)] pub mod windows;


use std::cell::{Cell, RefCell};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::{Rc, Weak};

pub use self::draw::NativeViewDraw;
#[allow(unused_imports)]
#[doc(hidden)] pub use self::draw::{
    AppliedState, clip_and_inner_frames, dedup_last_indices, present_draws,
    shown_matches_draws, upgrade_inner,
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

/// Registers the native-view paint and host coordinator hooks on first [`NativeView`],
/// [`El::native_view`](crate::El::native_view), or [`El::native_view_under`](crate::El::native_view_under)
/// use.
#[inline]
#[doc(hidden)] pub fn register_native_view() {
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

pub use rune_el::runtime_pods::native_view::{
    NativeViewId, NativeViewPlacement, NativeViewRoundedClip,
};

#[doc(hidden)] pub struct NativeViewInner {
    #[doc(hidden)] pub id: NativeViewId,
    #[doc(hidden)] pub backend: Backend,
    #[doc(hidden)] pub inbox: RefCell<Option<Weak<FocusInbox>>>,
    #[doc(hidden)] pub occupied: Cell<bool>,
    #[doc(hidden)] pub self_clipped: Cell<bool>,
    #[doc(hidden)] pub passes_scroll: Cell<bool>,
    #[doc(hidden)] pub forwards_keys: Cell<bool>,
    #[doc(hidden)] pub name: Option<Box<str>>,
}

impl crate::el::HostedNativeViewSlot for NativeViewInner {
    #[inline]
    fn takes_tab_focus(&self) -> bool {
        self.backend.supports_tab_focus() && (self.occupied.get() || self.backend.has_subviews())
    }

    #[inline]
    fn has_windows_hwnd_child(&self) -> bool {
        #[cfg(target_os = "windows")]
        {
            self.backend.has_subviews()
        }
        #[cfg(not(target_os = "windows"))]
        {
            false
        }
    }

    #[inline]
    fn under_supported(&self) -> bool {
        NativeView::under_supported() || NativeView::under_runtime_gated()
    }

    #[inline]
    fn under_runtime_gated(&self) -> bool {
        NativeView::under_runtime_gated()
    }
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
    #[doc(hidden)] pub inner: Rc<NativeViewInner>,
    #[doc(hidden)] pub placement: NativeViewPlacement,
}

impl NativeView {
    /// Creates a new empty native view container slot.
    ///
    /// On macOS and iOS, calling this on the main thread allocates an empty host container
    /// (`NSView` or `UIView`) that automatically resizes its direct subviews to its bounds.
    /// Off the main thread or on platforms without native view hosting yet, returns an unbacked
    /// slot whose [`HasWindowHandle::window_handle`] returns `Err(HandleError::Unavailable)`.
    pub fn new() -> Self {
        Self::new_with_name(None)
    }

    pub(super) fn new_with_name(name: Option<Box<str>>) -> Self {
        register_native_view();
        let id = NativeViewId::next();
        let backend = Backend::new(id);
        #[cfg(all(feature = "desktop-shell", target_arch = "wasm32"))]
        if let Some(ref slot_name) = name {
            backend.set_slot_name(slot_name);
        }
        Self {
            inner: Rc::new(NativeViewInner {
                id,
                backend,
                inbox: RefCell::new(None),
                occupied: Cell::new(false),
                self_clipped: Cell::new(false),
                passes_scroll: Cell::new(false),
                forwards_keys: Cell::new(false),
                name,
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
    /// [`El::native_view_under`](crate::El::native_view_under) (`true` on macOS, Windows, and web).
    ///
    /// On web (`wasm32`), opaque WebGPU canvases dynamically promote to premultiplied alpha while an
    /// under-host is active, whereas opaque 2D/WebGL2 fallback canvases degrade to
    /// [`NativeViewPlacement::Above`] and suppress the hole punch. On Linux and desktop Unix, this
    /// compile-time check remains `false` because support depends on the active display backend:
    /// Wayland `xdg_toplevel` windows with `wl_subcompositor` and a translucent-capable surface
    /// support `El::native_view_under` at runtime, while X11 and layer-shell overlays remain
    /// [`NativeViewPlacement::Above`]-only. Query
    /// [`Cx::native_view_under_supported`](crate::Cx::native_view_under_supported) for the live
    /// window capability.
    #[inline]
    pub const fn under_supported() -> bool {
        cfg!(all(
            feature = "desktop-shell",
            any(target_os = "macos", target_os = "windows", target_arch = "wasm32")
        ))
    }

    #[inline]
    const fn under_runtime_gated() -> bool {
        cfg!(all(
            feature = "desktop-shell",
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android"),
        ))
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

    /// Declares whether the embedder crops its own surface to [`NativeViewDraw::clip`] when
    /// partially clipped by a scroll view, clipping ancestor, or window edge.
    ///
    /// Core Wayland `wl_subsurface` cannot clip child surfaces, and Rune never attaches
    /// `wp_viewport` to an embedder-owned `wl_surface`. By default (`false`), Wayland hides a
    /// partially clipped slot rather than bleeding pixels outside its clip rect. When set to
    /// `true`, Wayland keeps the `wl_subsurface` mapped at the visible clip's logical origin
    /// `(clip.x, clip.y)` and restricts its `wl_surface` input region to `(0, 0, w, h)` (or empty
    /// under `El::inert`), while the embedder crops its own buffer or `wp_viewport` from
    /// [`NativeViewDraw::rect`] and [`NativeViewDraw::clip`]. Non-modal occluders intersecting
    /// the visible portion and active modals still hide the slot while open. Takes effect on the
    /// next synced frame; other platforms already clip the host container natively.
    #[inline]
    pub fn set_self_clipped(&self, self_clipped: bool) {
        self.inner.self_clipped.set(self_clipped);
    }

    /// Whether the app declared this slot self-clipped via [`Self::set_self_clipped`].
    #[inline]
    pub fn is_self_clipped(&self) -> bool {
        self.inner.self_clipped.get()
    }

    /// Controls whether wheel and trackpad scroll events over this slot pass through to Rune
    /// instead of being handled by the hosted view (default `false`).
    ///
    /// Useful for content-sized hosted views inside a Rune `scroll` (such as a full-height
    /// `WKWebView` with `overflow: hidden`) that would otherwise swallow wheel and trackpad
    /// scrolls without scrolling themselves. Clicks, hovers, gestures, and keyboard events still
    /// reach the hosted view, and the setting is shared across clones without rebuilding the tree.
    ///
    /// - **macOS:** skips the hosted view in `hitTest:` strictly while `-[NSApplication sendEvent:]`
    ///   is dispatching a `ScrollWheel` event, so cursor and tracking-area hit-tests between events
    ///   still reach the hosted view.
    /// - **Web (`wasm32`):** forwards `wheel` events from same-origin DOM children directly to
    ///   Rune's canvas even when an ancestor inside the slot is scrollable (cross-origin
    ///   `<iframe>` elements cannot be intercepted).
    /// - **Other platforms:** records the flag and leaves scrolling to the hosted view where
    ///   windowing cannot filter wheel-only hit-testing (Windows child `HWND`, Linux X11/Wayland,
    ///   iOS). On Windows, [`El::native_view_under`](crate::El::native_view_under) already delivers
    ///   wheel events to Rune.
    #[inline]
    pub fn set_passes_scroll(&self, passes_scroll: bool) {
        self.inner.passes_scroll.set(passes_scroll);
        #[cfg(all(feature = "desktop-shell", any(target_os = "macos", target_arch = "wasm32")))]
        self.inner.backend.set_passes_scroll(passes_scroll);
    }

    /// Whether scroll events over this slot pass through to Rune (see [`Self::set_passes_scroll`]).
    #[inline]
    pub fn passes_scroll(&self) -> bool {
        self.inner.passes_scroll.get()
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
    #[cfg(all(any(test, feature = "test-hooks"), target_os = "windows", feature = "desktop-shell"))]
    #[inline]
    #[doc(hidden)] pub fn has_windows_hwnd_child(&self) -> bool {
        self.inner.backend.has_subviews()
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
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn set_inbox(&self, inbox: Option<Weak<FocusInbox>>) {
        *self.inner.inbox.borrow_mut() = inbox;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn set_test_occupied(&self, occupied: bool) {
        self.set_occupied(occupied);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub fn downgrade(&self) -> Weak<NativeViewInner> {
        Rc::downgrade(&self.inner)
    }

    #[cfg(any(test, feature = "test-hooks", target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[inline]
    #[allow(dead_code)]
    #[doc(hidden)] pub fn strong_count(&self) -> usize {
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
            .field("id", &self.inner.id.get())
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

impl crate::el::AsHostedNativeView for NativeView {
    #[inline]
    fn to_hosted_native_view(&self, under: bool) -> crate::el::HostedNativeView {
        register_native_view();
        let slot: Rc<dyn crate::el::HostedNativeViewSlot> = self.inner.clone();
        let runtime_gated = under && NativeView::under_runtime_gated();
        crate::el::HostedNativeView::from_slot_runtime_gated(
            slot,
            self.inner.id.get(),
            under && (NativeView::under_supported() || runtime_gated),
            runtime_gated,
        )
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub trait NativeViewTestExt {
    fn native_view_with_placement(self, view: &NativeView, placement: NativeViewPlacement) -> Self;
}
#[cfg(any(test, feature = "test-hooks"))]
impl NativeViewTestExt for crate::El {
    fn native_view_with_placement(mut self, view: &NativeView, placement: NativeViewPlacement) -> Self {
        crate::native_view::register_native_view();
        crate::el::used::mark_native_view();
        let slot: Rc<dyn crate::el::HostedNativeViewSlot> = view.inner.clone();
        self.cold_mut().native_view = Some(crate::el::HostedNativeView::from_slot(
            slot,
            view.id().get(),
            matches!(placement, NativeViewPlacement::Under),
        ));
        self
    }
}

#[cfg(target_os = "macos")]
impl crate::window::shell_hooks::NativeViewsHost for macos::NativeViews {
    fn set_wake(&self, wake: Rc<dyn Fn()>) {
        macos::NativeViews::set_wake(self, wake);
    }

    fn schedule_focus(&self, cmd: rune_el::runtime_pods::native_view::ResponderCommand) {
        macos::NativeViews::schedule_focus(self, cmd);
    }

    fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
        macos::NativeViews::take_focus_events(self)
    }

    fn has_hosted_first_responder(&self) -> bool {
        macos::NativeViews::has_hosted_first_responder(self)
    }

    fn schedule_reclaim_on_rune_press(&self) {
        macos::NativeViews::schedule_reclaim_on_rune_press(self);
    }

    fn requires_sync(&self) -> bool {
        macos::NativeViews::requires_sync(self)
    }

    fn requires_quiet_sync(
        &self,
        draws: &[NativeViewDraw],
        scale: f32,
        ignore_live_resize: bool,
    ) -> bool {
        macos::NativeViews::requires_quiet_sync(self, draws, scale, ignore_live_resize)
    }

    fn presents_plainly(&self) -> bool {
        macos::NativeViews::presents_plainly(self)
    }

    fn update_draws(
        &mut self,
        draws: &[NativeViewDraw],
        scale: f32,
        window: &winit::window::Window,
        surface: &rune_gpu::Surface<'_>,
    ) -> bool {
        macos::NativeViews::update_draws(self, draws, scale, window, surface)
    }

    fn present(&mut self, draws: &[NativeViewDraw], scale: f32, present: &mut dyn FnMut()) {
        macos::NativeViews::present(self, draws, scale, present);
    }

    fn present_cpu(
        &mut self,
        window: &winit::window::Window,
        draws: &[NativeViewDraw],
        scale: f32,
        present: &mut dyn FnMut(),
    ) {
        macos::NativeViews::present_cpu(self, window, draws, scale, present);
    }
}

#[cfg(target_os = "windows")]
impl crate::window::shell_hooks::NativeViewsHost for windows::NativeViews {
    fn set_wake(&self, wake: Rc<dyn Fn()>) {
        windows::NativeViews::set_wake(self, wake);
    }

    fn schedule_focus(&self, cmd: rune_el::runtime_pods::native_view::ResponderCommand) {
        windows::NativeViews::schedule_focus(self, cmd);
    }

    fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
        windows::NativeViews::take_focus_events(self)
    }

    fn has_hosted_first_responder(&self) -> bool {
        windows::NativeViews::has_hosted_first_responder(self)
    }

    fn schedule_reclaim_on_rune_press(&self) {
        windows::NativeViews::schedule_reclaim_on_rune_press(self);
    }

    fn has_active_under_visuals(&self) -> bool {
        windows::NativeViews::has_active_under_visuals(self)
    }

    fn clear_under_visuals(
        &mut self,
        handover: Option<&crate::platform::win32::dcomp_handover::Handover>,
    ) {
        windows::NativeViews::clear_under_visuals(self, handover);
    }

    fn sync(&mut self, parent: rune_win32::Win32::Foundation::HWND, draws: &[NativeViewDraw]) {
        windows::NativeViews::sync(self, parent, draws);
    }

    fn sync_with_handover(
        &mut self,
        parent: rune_win32::Win32::Foundation::HWND,
        draws: &[NativeViewDraw],
        handover: Option<&crate::platform::win32::dcomp_handover::Handover>,
        defer_dcomp_commit: bool,
    ) -> bool {
        windows::NativeViews::sync_with_handover(
            self,
            parent,
            draws,
            handover,
            defer_dcomp_commit,
        )
    }

    fn detach_all(&mut self) {
        windows::NativeViews::detach_all(self);
    }
}

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
impl crate::window::shell_hooks::NativeViewsHost for linux::NativeViews {
    fn set_owned_display(&mut self, display: winit::event_loop::OwnedDisplayHandle) {
        linux::NativeViews::set_owned_display(self, display);
    }

    fn set_wake(&self, wake: Rc<dyn Fn()>) {
        linux::NativeViews::set_wake(self, wake);
    }

    fn schedule_focus(&self, cmd: rune_el::runtime_pods::native_view::ResponderCommand) {
        linux::NativeViews::schedule_focus(self, cmd);
    }

    fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
        linux::NativeViews::take_focus_events(self)
    }

    fn has_hosted_first_responder(&self) -> bool {
        linux::NativeViews::has_hosted_first_responder(self)
    }

    fn schedule_reclaim_on_rune_press(&self) {
        linux::NativeViews::schedule_reclaim_on_rune_press(self);
    }

    fn on_host_focus_change(&mut self, focused: bool) {
        linux::NativeViews::on_host_focus_change(self, focused);
    }

    fn poll(&mut self) {
        linux::NativeViews::poll(self);
    }

    fn sync(&mut self, window: &winit::window::Window, draws: &[NativeViewDraw], scale: f32) {
        linux::NativeViews::sync(self, window, draws, scale);
    }

    fn sync_wayland(
        &mut self,
        display: winit::raw_window_handle::WaylandDisplayHandle,
        handle: winit::raw_window_handle::WaylandWindowHandle,
        draws: &[NativeViewDraw],
        scale: f32,
    ) {
        linux::NativeViews::sync_wayland(self, display, handle, draws, scale);
    }

    fn after_present(&mut self) {
        linux::NativeViews::after_present(self);
    }

    fn detach_all(&mut self) {
        linux::NativeViews::detach_all(self);
    }

    fn detach_destroyed(&mut self) {
        linux::NativeViews::detach_destroyed(self);
    }
}
