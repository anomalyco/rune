//! Stable display identities ([`DisplayId`], [`NativeDisplayId`]) and overlay display targets
//! ([`DisplayTarget`]).

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};

#[derive(Clone, Debug)]
#[doc(hidden)] pub enum DisplayIdInner {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    Monitor {
        handle: winit::monitor::MonitorHandle,
        native: Option<NativeDisplayId>,
    },
    Synthetic(u64),
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[derive(PartialEq, Eq, PartialOrd, Ord, Hash)]
enum DisplayIdKey<'a> {
    Native(NativeDisplayId),
    Handle(&'a winit::monitor::MonitorHandle),
    Synthetic(u64),
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl DisplayIdInner {
    #[inline]
    fn identity_key(&self) -> DisplayIdKey<'_> {
        match self {
            Self::Monitor { handle, native } => match (*native).filter(|n| n.raw_u64() != 0) {
                Some(n) => DisplayIdKey::Native(n),
                None => DisplayIdKey::Handle(handle),
            },
            Self::Synthetic(id) => DisplayIdKey::Synthetic(*id),
        }
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl PartialEq for DisplayIdInner {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.identity_key() == other.identity_key()
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
impl PartialEq for DisplayIdInner {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        let (Self::Synthetic(a), Self::Synthetic(b)) = (self, other);
        a == b
    }
}

impl Eq for DisplayIdInner {}

impl PartialOrd for DisplayIdInner {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl Ord for DisplayIdInner {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.identity_key().cmp(&other.identity_key())
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
impl Ord for DisplayIdInner {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        let (Self::Synthetic(a), Self::Synthetic(b)) = (self, other);
        a.cmp(b)
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl Hash for DisplayIdInner {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.identity_key().hash(state);
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
impl Hash for DisplayIdInner {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        let Self::Synthetic(id) = self;
        id.hash(state);
    }
}

/// An opaque display identity, valid for this event-loop session. Obtain it from `Display::id`,
/// or construct deterministic synthetic identities for tests with [`DisplayId::from_raw`].
///
/// Equality, ordering, and hashing compare the underlying non-zero [`NativeDisplayId`] when
/// present (falling back to the monitor handle snapshot only when absent or `0`), so changing an
/// output's mode, position, scale, refresh rate, or video modes keeps a stored [`DisplayId`]
/// equal to the updated display.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DisplayId(#[doc(hidden)] pub DisplayIdInner);

/// Native display identity. Windows handles retain their full pointer width.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NativeDisplayId {
    MacOS(u32),
    Windows(isize),
    /// winit identifies X11 monitors by RandR CRTC. Output IDs can also be targeted below.
    X11Crtc(u32),
    X11Output(u32),
    /// Registry-global wl_output name, not a client-local protocol object ID.
    Wayland(u32),
}

impl NativeDisplayId {
    #[inline]
    #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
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

/// Returns `true` when `a` and `b` represent the same live OS output, comparing their stable
/// non-zero [`MonitorNativeId`](winit::monitor::MonitorNativeId) when present and falling back to
/// full [`MonitorHandle`](winit::monitor::MonitorHandle) snapshot equality otherwise.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[inline]
#[doc(hidden)] pub fn same_monitor(
    a: &winit::monitor::MonitorHandle,
    b: &winit::monitor::MonitorHandle,
) -> bool {
    use winit::monitor::MonitorNativeId;
    match (a.native_id_info(), b.native_id_info()) {
        (MonitorNativeId::Wayland(x), MonitorNativeId::Wayland(y)) if *x != 0 && *y != 0 => x == y,
        (MonitorNativeId::X11(x), MonitorNativeId::X11(y)) if *x != 0 && *y != 0 => x == y,
        (MonitorNativeId::MacOS { display_id: x }, MonitorNativeId::MacOS { display_id: y })
            if *x != 0 && *y != 0 => x == y,
        (MonitorNativeId::Windows { hmonitor: x, .. }, MonitorNativeId::Windows { hmonitor: y, .. })
            if *x != 0 && *y != 0 => x == y,
        (MonitorNativeId::Web(x), MonitorNativeId::Web(y)) if *x != 0 && *y != 0 => x == y,
        _ => a == b,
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

    /// Returns `true` when this [`DisplayId`] identifies the live `monitor`, matching by stable
    /// non-zero native ID when available so mode, position, scale, refresh-rate, or video-mode
    /// changes do not invalidate a stored ID. Synthetic IDs never match a live monitor.
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn matches_monitor(&self, monitor: &winit::monitor::MonitorHandle) -> bool {
        use winit::monitor::MonitorNativeId;
        match &self.0 {
            DisplayIdInner::Synthetic(_) => false,
            DisplayIdInner::Monitor { handle, native } => match (*native).filter(|n| n.raw_u64() != 0) {
                Some(NativeDisplayId::Wayland(x)) => {
                    matches!(*monitor.native_id_info(), MonitorNativeId::Wayland(y) if y == x)
                }
                Some(NativeDisplayId::X11Crtc(x)) => {
                    matches!(*monitor.native_id_info(), MonitorNativeId::X11(y) if y == x)
                }
                Some(NativeDisplayId::MacOS(x)) => {
                    matches!(*monitor.native_id_info(), MonitorNativeId::MacOS { display_id } if display_id == x)
                }
                Some(NativeDisplayId::Windows(x)) => {
                    matches!(*monitor.native_id_info(), MonitorNativeId::Windows { hmonitor, .. } if hmonitor == x)
                }
                Some(NativeDisplayId::X11Output(_)) => false,
                None => handle == monitor,
            },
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