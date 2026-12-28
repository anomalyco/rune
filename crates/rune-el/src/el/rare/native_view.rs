//! Type-erased native-view handle and `El::native_view*` builders, keeping `impl El` inside `el`
//! instead of `crate::native_view`.

use std::any::Any;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::{Rc, Weak};

use crate::el::El;

/// Type-erased, single-threaded (`!Send`, `!Sync`) handle to a hosted native view (such as
/// [`NativeView`](crate::NativeView)), carrying its stable numeric identity and placement flag.
#[doc(hidden)]
#[derive(Clone)]
pub struct HostedNativeView {
    inner: Rc<dyn HostedNativeViewSlot>,
    id: u64,
    under: bool,
    runtime_gated: bool,
}

impl HostedNativeView {
    /// Wraps a concrete native-view handle together with its stable `id` and whether it is placed
    /// beneath Rune's canvas (`under`).
    #[inline]
    pub fn new<T: HostedNativeViewSlot + 'static>(view: T, id: u64, under: bool) -> Self {
        Self {
            inner: Rc::new(view),
            id,
            under,
            runtime_gated: false,
        }
    }

    /// Stable process-unique identifier shared across clones of the underlying view slot.
    #[inline]
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Whether the view is placed beneath Rune's canvas.
    #[inline]
    #[must_use]
    pub const fn is_under(&self) -> bool {
        self.under
    }

    /// Borrows the underlying concrete native view if it has type `T`.
    #[inline]
    pub fn downcast_ref<T: Any>(&self) -> Option<&T> {
        self.as_any().downcast_ref::<T>()
    }

    /// Clones the underlying concrete native view if it has type `T`.
    #[inline]
    pub fn downcast_clone<T: Clone + Any>(&self) -> Option<T> {
        self.as_any().downcast_ref::<T>().cloned()
    }
}

impl PartialEq for HostedNativeView {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.under == other.under && self.runtime_gated == other.runtime_gated
    }
}

impl Eq for HostedNativeView {}

impl Hash for HostedNativeView {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
        self.under.hash(state);
        self.runtime_gated.hash(state);
    }
}

impl fmt::Debug for HostedNativeView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostedNativeView")
            .field("id", &self.id)
            .field("under", &self.under)
            .finish()
    }
}

/// Conversion from a concrete native-view handle (such as [`NativeView`](crate::NativeView)) into
/// an opaque hosted native-view handle accepted by [`El::native_view`] and
/// [`El::native_view_under`].
///
/// Implemented by Rune's own hosted native-view handles; its conversion method is hidden and not
/// intended for external implementation.
pub trait AsHostedNativeView {
    /// Returns a `HostedNativeView` configured for placement beneath Rune's canvas when
    /// `under` is `true` and supported by the current target, or above it otherwise.
    #[doc(hidden)]
    fn to_hosted_native_view(&self, under: bool) -> HostedNativeView;
}

impl AsHostedNativeView for HostedNativeView {
    #[inline]
    fn to_hosted_native_view(&self, under: bool) -> HostedNativeView {
        Self {
            inner: Rc::clone(&self.inner),
            id: self.id,
            under: under && self.inner.under_supported(),
            runtime_gated: under && self.inner.under_runtime_gated(),
        }
    }
}

impl El {
    /// Hosts an app-owned platform view (`NSView` on macOS, `UIView` on iOS, `HWND` on Windows,
    /// X11/Wayland child on Linux, DOM `<div>` on web) at this element's laid-out box using a
    /// cloneable [`NativeView`](crate::NativeView) slot.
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
    /// On Linux/Wayland, core `wl_subsurface` cannot clip child surfaces, so partially clipped
    /// hosts unmap by default; embedders that crop their own buffer or `wp_viewport` from
    /// `NativeViewDraw::{rect, clip}` can call `NativeView::set_self_clipped(true)` to stay
    /// mapped at the visible clip origin with a clip-sized input region. Toolkits that open their
    /// own private `wl_display` (such as GTK and WebKitGTK) cannot attach to Rune's shared
    /// Wayland surface and require X11/XWayland.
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
    pub fn native_view(self, view: &(impl AsHostedNativeView + ?Sized)) -> Self {
        self.native_view_inner(view.to_hosted_native_view(false))
    }

    /// Hosts an app-owned platform view beneath Rune's canvas so Rune's UI, borders, overlays,
    /// and glass draw over it on targets where
    /// [`NativeView::under_supported`](crate::NativeView::under_supported) is `true` (macOS,
    /// Windows, and web) or where
    /// [`Cx::native_view_under_supported`](crate::Cx::native_view_under_supported) is `true` at
    /// runtime (Linux/Wayland `xdg_toplevel`).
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
    /// automatically degrades to [`NativeViewPlacement::Above`](crate::NativeViewPlacement::Above)
    /// so child `HWND`s never show a punched black hole.
    ///
    /// On web (`wasm32`), Rune mounts under-hosted DOM containers beneath the canvas inside an
    /// isolated stacking context (`isolation: isolate`) across viewport, embedded, and
    /// `web_document` modes, and routes pointer and wheel events through a transparent
    /// `clip-path` hit-shield above the canvas so Rune overlays stay interactive over cross-origin
    /// `<iframe>`s while uncovered regions remain clickable and scrollable (browsers still do not
    /// deliver parent `pointermove` events while the cursor stays inside an uncovered cross-origin
    /// frame). Opaque WebGPU canvases dynamically promote to `premultiplied` alpha while an
    /// under-host is active; opaque 2D/WebGL2 fallback canvases whose alpha is fixed at context
    /// creation degrade automatically to
    /// [`NativeViewPlacement::Above`](crate::NativeViewPlacement::Above) and suppress the hole
    /// punch (request `WindowOptions::transparent(true)` if under-hosting is needed without WebGPU).
    ///
    /// On Linux and desktop Unix, support depends on the active display backend, so the
    /// compile-time [`NativeView::under_supported`](crate::NativeView::under_supported) check stays
    /// `false`; query [`Cx::native_view_under_supported`](crate::Cx::native_view_under_supported)
    /// at runtime. On a Wayland `xdg_toplevel` with `wl_subcompositor` and a translucent-capable
    /// surface, Rune stacks the child `wl_subsurface` beneath the parent via
    /// `wl_subsurface.place_below`, promotes opaque windows to translucent alpha (clearing the
    /// parent opaque region while active and restoring both once the last under-host leaves), and
    /// settles the child to desynchronized mode after the parent commit so video frames present
    /// without forcing parent commits. Wayland under-hosts are non-interactive: Rune sets an empty
    /// `wl_region` input mask on the child while keeping the parent's input region intact so
    /// pointer and wheel events reach Rune (pass [`El::inert`](Self::inert) for matching behavior
    /// on macOS and web). Rune never attaches `wp_viewport` to the embedder's `wl_surface`, and
    /// under-hosting is rectangular (use `NativeView::set_self_clipped(true)` for partial scroll
    /// clipping; transparent parent edges and rounded corners do not clip the child). On X11,
    /// layer-shell overlays, and opaque-only surfaces, this degrades automatically to
    /// [`NativeViewPlacement::Above`](crate::NativeViewPlacement::Above) without punching a hole.
    pub fn native_view_under(self, view: &(impl AsHostedNativeView + ?Sized)) -> Self {
        self.native_view_inner(view.to_hosted_native_view(true))
    }

    fn native_view_inner(mut self, view: HostedNativeView) -> Self {
        crate::el::used::mark_native_view();
        rune_core::render_used::mark_layer_isolation();
        self.cold_mut().native_view = Some(view);
        self
    }

}

/// Type-erased runtime capabilities of a hosted native-view slot (`NativeViewInner` in `rune`).
#[doc(hidden)]
pub trait HostedNativeViewSlot: Any {
    /// Whether the slot participates in keyboard Tab navigation.
    fn takes_tab_focus(&self) -> bool;

    /// Whether the slot currently hosts a classic Win32 child `HWND` (forces `Above` placement).
    fn has_windows_hwnd_child(&self) -> bool;

    /// Whether the host target supports placing the slot beneath Rune's canvas.
    fn under_supported(&self) -> bool;

    /// Whether `Under` placement must be gated on the live window's
    /// `Cx::native_view_under_supported` capability at paint time (Linux/desktop Unix).
    fn under_runtime_gated(&self) -> bool {
        false
    }
}

impl HostedNativeView {
    /// Wraps a shared native-view slot directly without allocating an extra `Rc` wrapper.
    #[inline]
    pub fn from_slot(inner: Rc<dyn HostedNativeViewSlot>, id: u64, under: bool) -> Self {
        Self { inner, id, under, runtime_gated: false }
    }

    /// Like [`Self::from_slot`], marking `under` as gated on the live window's runtime capability.
    #[inline]
    pub fn from_slot_runtime_gated(
        inner: Rc<dyn HostedNativeViewSlot>,
        id: u64,
        under: bool,
        runtime_gated: bool,
    ) -> Self {
        Self { inner, id, under, runtime_gated }
    }

    /// Whether `Under` placement degrades to `Above` unless the active window reports
    /// `native_view_under_supported`.
    #[inline]
    #[must_use]
    pub const fn requires_runtime_under(&self) -> bool {
        self.under && self.runtime_gated
    }

    #[inline]
    fn as_any(&self) -> &dyn Any {
        &*self.inner
    }

    /// Stable process-unique [`NativeViewId`](crate::runtime_pods::native_view::NativeViewId)
    /// for this hosted slot.
    #[inline]
    #[must_use]
    pub const fn view_id(&self) -> crate::runtime_pods::native_view::NativeViewId {
        crate::runtime_pods::native_view::NativeViewId::from_u64(self.id)
    }

    /// Configured placement relative to Rune's canvas.
    #[inline]
    #[must_use]
    pub const fn placement(&self) -> crate::runtime_pods::native_view::NativeViewPlacement {
        if self.under {
            crate::runtime_pods::native_view::NativeViewPlacement::Under
        } else {
            crate::runtime_pods::native_view::NativeViewPlacement::Above
        }
    }

    /// Whether the underlying slot participates in keyboard Tab navigation.
    #[inline]
    pub fn takes_tab_focus(&self) -> bool {
        self.inner.takes_tab_focus()
    }

    /// Whether the underlying slot currently hosts a classic Win32 child `HWND`.
    #[inline]
    pub fn has_windows_hwnd_child(&self) -> bool {
        self.inner.has_windows_hwnd_child()
    }

    /// Returns a type-erased weak handle pointing at the underlying slot allocation.
    #[inline]
    pub fn downgrade(&self) -> Weak<dyn Any> {
        Rc::downgrade(&self.inner) as Weak<dyn Any>
    }
}
