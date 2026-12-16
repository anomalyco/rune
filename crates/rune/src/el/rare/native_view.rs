//! Type-erased native-view handle and `El::native_view*` builders, keeping `impl El` inside `el`
//! instead of `crate::native_view`.

use std::any::Any;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::el::El;

/// Type-erased, single-threaded (`!Send`, `!Sync`) handle to a hosted native view (such as
/// [`NativeView`](crate::NativeView)), carrying its stable numeric identity and placement flag.
#[doc(hidden)]
#[derive(Clone)]
pub struct HostedNativeView {
    inner: Rc<dyn Any>,
    id: u64,
    under: bool,
}

impl HostedNativeView {
    /// Wraps a concrete native-view handle together with its stable `id` and whether it is placed
    /// beneath Rune's canvas (`under`).
    #[inline]
    pub fn new<T: Any + 'static>(view: T, id: u64, under: bool) -> Self {
        Self {
            inner: Rc::new(view),
            id,
            under,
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
        self.inner.downcast_ref::<T>()
    }

    /// Clones the underlying concrete native view if it has type `T`.
    #[inline]
    pub fn downcast_clone<T: Clone + Any>(&self) -> Option<T> {
        self.inner.downcast_ref::<T>().cloned()
    }
}

impl PartialEq for HostedNativeView {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.under == other.under
    }
}

impl Eq for HostedNativeView {}

impl Hash for HostedNativeView {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
        self.under.hash(state);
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
/// an opaque [`HostedNativeView`] accepted by [`El::native_view`] and [`El::native_view_under`].
#[doc(hidden)]
pub trait AsHostedNativeView {
    /// Returns a [`HostedNativeView`] configured for placement beneath Rune's canvas when
    /// `under` is `true` and supported by the current target, or above it otherwise.
    fn to_hosted_native_view(&self, under: bool) -> HostedNativeView;
}

impl AsHostedNativeView for HostedNativeView {
    #[inline]
    fn to_hosted_native_view(&self, under: bool) -> HostedNativeView {
        Self {
            inner: Rc::clone(&self.inner),
            id: self.id,
            under,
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
    /// [`NativeView::under_supported`](crate::NativeView::under_supported) is `true` (macOS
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
    /// automatically degrades to [`NativeViewPlacement::Above`](crate::NativeViewPlacement::Above)
    /// so child `HWND`s never show a punched black hole.
    ///
    /// On targets where [`NativeView::under_supported`](crate::NativeView::under_supported) is
    /// `false`, records [`NativeViewPlacement::Above`](crate::NativeViewPlacement::Above)
    /// gracefully.
    pub fn native_view_under(self, view: &(impl AsHostedNativeView + ?Sized)) -> Self {
        self.native_view_inner(view.to_hosted_native_view(true))
    }

    fn native_view_inner(mut self, view: HostedNativeView) -> Self {
        crate::el::used::mark_native_view();
        rune_core::render_used::mark_layer_effects();
        if let Some(native) = view.downcast_ref::<crate::NativeView>() {
            let placement = if view.is_under() && crate::NativeView::under_supported() {
                crate::NativeViewPlacement::Under
            } else {
                crate::NativeViewPlacement::Above
            };
            self.cold_mut().native_view = Some(native.with_placement(placement));
        } else {
            debug_assert!(false, "HostedNativeView did not contain crate::NativeView");
        }
        self
    }

    #[cfg(test)]
    pub(crate) fn native_view_with_placement(
        mut self,
        view: &crate::NativeView,
        placement: crate::NativeViewPlacement,
    ) -> Self {
        crate::native_view::register_native_view();
        crate::el::used::mark_native_view();
        self.cold_mut().native_view = Some(view.with_placement(placement));
        self
    }
}
