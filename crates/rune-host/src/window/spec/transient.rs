//! Transient-parent and modal dialog window configuration.

use std::fmt;

/// The parent window a transient window (such as an XDG portal file chooser or an in-process
/// dialog) attaches to before mapping.
///
/// Pass to [`WindowOptions::transient_for`](crate::WindowOptions::transient_for),
/// [`App::transient_for`](crate::App::transient_for), or
/// [`WindowSpec::transient_for`](crate::WindowSpec::transient_for). Pair with `.modal(true)` to
/// mark the window modal to its parent (`xdg_wm_dialog_v1` on Wayland, `_NET_WM_STATE_MODAL` on
/// X11).
///
/// Applied on Linux/BSD desktop backends (Wayland and X11) before the window maps on every native
/// creation, including recreations after hide, close, or GPU release. On macOS,
/// [`Self::Window`] is validated at creation and attached via
/// `addChildWindow:ordered:NSWindowAbove` when shown (detached on hide, close, or release); see
/// [`WindowHandle::place_in_parent`](crate::WindowHandle::place_in_parent) to place and show a
/// child synchronously. Foreign handles on macOS and all variants on other platforms report
/// [`TransientOutcome::Unsupported`].
///
/// ```no_run
/// use rune::{App, AppSpec, TransientParent, WindowOptions, el};
///
/// if let Some(parent) = TransientParent::parse_foreign("wayland:exported-handle") {
///     let options = WindowOptions::default().transient_for(parent).modal(true);
///     App::new(AppSpec::new("Chooser", (640.0, 480.0), || (), |_, _| el()))
///         .window_options(options)
///         .on_window(|window| {
///             let _outcome = window.transient_outcome();
///         })
///         .run();
/// }
/// ```
#[non_exhaustive]
#[derive(Clone)]
pub enum TransientParent {
    /// A foreign Wayland toplevel handle exported by another client via `zxdg_exporter_v2`
    /// (the raw handle string without a `"wayland:"` prefix; use [`Self::parse_foreign`] for
    /// XDG Desktop Portal `"wayland:<handle>"` strings).
    WaylandXdgForeign(String),
    /// A foreign X11 window identifier (XID).
    X11Window(u32),
    /// Another Rune window in the same process.
    Window(crate::WindowHandle),
}

impl fmt::Debug for TransientParent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WaylandXdgForeign(handle) => {
                f.debug_tuple("WaylandXdgForeign").field(handle).finish()
            }
            Self::X11Window(xid) => write!(f, "X11Window({xid:#x})"),
            Self::Window(handle) => f.debug_tuple("Window").field(&handle.key()).finish(),
        }
    }
}

impl From<crate::WindowHandle> for TransientParent {
    fn from(handle: crate::WindowHandle) -> Self {
        Self::Window(handle)
    }
}

impl TransientParent {
    /// Constructs a [`Self::WaylandXdgForeign`] parent from a raw `xdg_foreign_v2` handle string.
    pub fn wayland_xdg_foreign(handle: impl Into<String>) -> Self {
        Self::WaylandXdgForeign(handle.into())
    }

    /// Constructs a [`Self::X11Window`] parent from an X11 window ID (XID).
    pub const fn x11_window(xid: u32) -> Self {
        Self::X11Window(xid)
    }

    /// Constructs a [`Self::Window`] parent from another Rune window's handle.
    pub fn window(handle: crate::WindowHandle) -> Self {
        Self::Window(handle)
    }

    /// Parses an XDG Desktop Portal `parent_window` identifier string:
    ///
    /// - `"wayland:<handle>"` -> [`Self::WaylandXdgForeign`] (non-empty handle with no embedded
    ///   NUL byte).
    /// - `"x11:<hex-xid>"` (optional `0x`/`0X` prefix) -> [`Self::X11Window`] for non-zero XIDs.
    ///
    /// Returns `None` for empty strings, unknown prefixes, malformed values, embedded NUL bytes,
    /// or XID `0`.
    pub fn parse_foreign(identifier: &str) -> Option<Self> {
        if let Some(handle) = identifier.strip_prefix("wayland:") {
            if is_valid_wayland_handle(handle) {
                return Some(Self::WaylandXdgForeign(handle.to_owned()));
            }
            return None;
        }
        if let Some(raw_xid) = identifier.strip_prefix("x11:") {
            let hex = raw_xid
                .strip_prefix("0x")
                .or_else(|| raw_xid.strip_prefix("0X"))
                .unwrap_or(raw_xid);
            if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let xid = u32::from_str_radix(hex, 16).ok()?;
            return (xid != 0).then_some(Self::X11Window(xid));
        }
        None
    }
}

/// Validates a raw `xdg_foreign_v2` handle string before sending it over Wayland.
#[doc(hidden)] pub fn is_valid_wayland_handle(handle: &str) -> bool {
    !handle.is_empty() && !handle.as_bytes().contains(&0)
}

/// Outcome of attaching a window to its configured [`TransientParent`] before it mapped.
///
/// Read from [`WindowHandle::transient_outcome`](crate::WindowHandle::transient_outcome) inside
/// `on_window`, `on_created`, or `on_ready`.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TransientOutcome {
    /// The windowing system accepted the transient parent (on macOS, a live
    /// [`TransientParent::Window`] was validated and attaches when shown).
    Applied,
    /// The requested parent no longer exists, was rejected by the compositor/server, or was
    /// invalid (for example a revoked `xdg_foreign_v2` handle, a closed
    /// [`WindowHandle`](crate::WindowHandle), self-parenting, or a nonexistent X11 XID).
    ParentGone,
    /// Transient parenting is unsupported on this platform, backend, or compositor, or the parent
    /// targets a different windowing backend (for example an X11 XID on Wayland, a compositor
    /// without `zxdg_importer_v2`, a foreign handle on macOS, or an unsupported platform).
    Unsupported,
}

impl TransientOutcome {
    /// Returns `true` when the windowing system accepted the parent relationship.
    pub const fn is_applied(self) -> bool {
        matches!(self, Self::Applied)
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub const fn to_raw(outcome: Option<Self>) -> u8 {
        match outcome {
            None => 0,
            Some(Self::Applied) => 1,
            Some(Self::ParentGone) => 2,
            Some(Self::Unsupported) => 3,
        }
    }

    #[doc(hidden)] pub const fn from_raw(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Applied),
            2 => Some(Self::ParentGone),
            3 => Some(Self::Unsupported),
            _ => None,
        }
    }
}

/// Shared callback invoked when a mapped window's imported Wayland `xdg-foreign` parent is later
/// destroyed by the compositor.
#[doc(hidden)]
#[derive(Clone)]
pub struct TransientParentLostHook(pub std::sync::Arc<dyn Fn() + Send + Sync>);

impl std::fmt::Debug for TransientParentLostHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TransientParentLostHook(..)")
    }
}

/// Per-window transient-parent and modal configuration carried across creation and recreation.
#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct TransientSpec {
    #[doc(hidden)] pub parent: Option<TransientParent>,
    #[doc(hidden)] pub modal: Option<bool>,
    #[doc(hidden)] pub on_parent_lost: Option<TransientParentLostHook>,
}

impl TransientSpec {
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn is_modal(&self) -> bool {
        self.modal.unwrap_or(false)
    }

    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
    #[doc(hidden)] pub fn has_parent(&self) -> bool {
        self.parent.is_some()
    }

    #[doc(hidden)] pub fn merge_from(&mut self, other: Self) {
        if let Some(parent) = other.parent {
            self.parent = Some(parent);
        }
        if let Some(modal) = other.modal {
            self.modal = Some(modal);
        }
        if let Some(on_parent_lost) = other.on_parent_lost {
            self.on_parent_lost = Some(on_parent_lost);
        }
    }
}


impl super::WindowOptions {
    /// Makes this window transient for `parent` (a foreign Wayland/X11 portal handle or another
    /// Rune [`WindowHandle`](crate::WindowHandle)), preserving any preset, `.macos(...)`,
    /// `.windows(...)`, or `.resize_edges(...)` settings already configured.
    ///
    /// Applied on Linux/BSD (Wayland `zxdg_importer_v2` / `xdg_toplevel.set_parent`, X11
    /// `WM_TRANSIENT_FOR`) before the window maps on every native creation, including recreations,
    /// and on macOS for [`TransientParent::Window`] via `addChildWindow:ordered:NSWindowAbove`
    /// when shown (detached on hide, close, or release). Pair with [`.modal(true)`](Self::modal)
    /// for modal dialog hints on Linux/BSD. Ignored on other platforms (reporting
    /// [`TransientOutcome::Unsupported`]).
    pub fn transient_for(mut self, parent: impl Into<TransientParent>) -> Self {
        self.extra_mut().transient.parent = Some(parent.into());
        self
    }

    /// Marks this window as modal to its transient parent (`xdg_wm_dialog_v1` `set_modal` on
    /// Wayland, `_NET_WM_STATE_MODAL` on X11). Ignored on other platforms.
    pub fn modal(mut self, modal: bool) -> Self {
        self.extra_mut().transient.modal = Some(modal);
        self
    }

    /// Registers a callback invoked once on the UI thread when a successfully imported Wayland
    /// `xdg-foreign` parent ([`TransientParent::WaylandXdgForeign`]) is later destroyed
    /// (`zxdg_imported_v2.destroyed`) while this window remains open.
    ///
    /// Does not fire for initial import rejection (check
    /// [`WindowHandle::transient_outcome`](crate::WindowHandle::transient_outcome) for
    /// [`TransientOutcome::ParentGone`]) or after the child window is torn down. The window stays
    /// open so the app can choose whether to close, cancel, or continue. Ignored on other
    /// platforms and for non-foreign parents.
    pub fn on_transient_parent_lost(mut self, f: impl Fn() + Send + Sync + 'static) -> Self {
        self.extra_mut().transient.on_parent_lost =
            Some(TransientParentLostHook(std::sync::Arc::new(f)));
        self
    }
}

impl<S: 'static> crate::App<S> {
    /// Makes this window transient for `parent` (a foreign Wayland/X11 portal handle or another
    /// Rune [`WindowHandle`](crate::WindowHandle)), applied before the window maps on every native
    /// creation (including recreations after hide, close, or GPU release).
    ///
    /// On Wayland, foreign handles are imported via `zxdg_importer_v2` and attached with
    /// `set_parent_of`, while in-process windows use `xdg_toplevel.set_parent`, before the first
    /// buffer commit. On X11, the window is created hidden so `WM_TRANSIENT_FOR` (and
    /// `_NET_WM_STATE_MODAL` when [`.modal(true)`](Self::modal) is set) is committed and synced on
    /// the X server before `MapWindow`. On macOS, [`TransientParent::Window`] is validated at
    /// creation and attached via `addChildWindow:ordered:NSWindowAbove` when shown (detached on
    /// hide, close, or release). Read the result from
    /// [`WindowHandle::transient_outcome`](crate::WindowHandle::transient_outcome) inside
    /// `on_window`, `on_created`, or `on_ready`. Ignored on other platforms.
    pub fn transient_for(mut self, parent: impl Into<TransientParent>) -> Self {
        self.transient.parent = Some(parent.into());
        self
    }

    /// Marks this window as modal to its transient parent (`xdg_wm_dialog_v1` `set_modal` on
    /// Wayland, `_NET_WM_STATE_MODAL` on X11), applied before the window maps on every native
    /// creation. Ignored on other platforms.
    pub fn modal(mut self, modal: bool) -> Self {
        self.transient.modal = Some(modal);
        self
    }

    /// Registers a callback invoked once on the UI thread when a successfully imported Wayland
    /// `xdg-foreign` parent is later destroyed (`zxdg_imported_v2.destroyed`) while this window
    /// remains open.
    ///
    /// Does not fire for initial import rejection (check
    /// [`WindowHandle::transient_outcome`](crate::WindowHandle::transient_outcome) for
    /// [`TransientOutcome::ParentGone`]) or after the child window is torn down. Ignored on other
    /// platforms and for non-foreign parents.
    pub fn on_transient_parent_lost(mut self, f: impl Fn() + Send + Sync + 'static) -> Self {
        self.transient.on_parent_lost = Some(TransientParentLostHook(std::sync::Arc::new(f)));
        self
    }
}
