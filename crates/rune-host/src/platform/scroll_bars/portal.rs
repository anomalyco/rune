use super::{ScrollBars, from_linux_overlay_scrolling};

/// Lock-free portal + fallback cache for Linux `org.gnome.desktop.interface` `overlay-scrolling`
/// (shared by `portal_appearance`). Authoritative XDG Settings portal answers override the
/// one-shot GSettings fallback so a late fallback cannot clobber a portal read or live signal.
#[doc(hidden)] pub struct PortalOverlayScrolling(std::sync::atomic::AtomicU8);

impl PortalOverlayScrolling {
    const PORTAL_KNOWN: u8 = 1 << 0;
    const PORTAL_ALWAYS: u8 = 1 << 1;
    const FALLBACK_ALWAYS: u8 = 1 << 2;

    #[doc(hidden)] pub const fn new() -> Self {
        Self(std::sync::atomic::AtomicU8::new(0))
    }

    #[doc(hidden)] pub fn has_portal(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Relaxed) & Self::PORTAL_KNOWN != 0
    }

    const fn resolve_bars(bits: u8) -> ScrollBars {
        let overlay = if bits & Self::PORTAL_KNOWN != 0 {
            Some(bits & Self::PORTAL_ALWAYS == 0)
        } else if bits & Self::FALLBACK_ALWAYS != 0 {
            Some(false)
        } else {
            None
        };
        from_linux_overlay_scrolling(overlay)
    }

    #[doc(hidden)] pub fn bars(&self) -> ScrollBars {
        Self::resolve_bars(self.0.load(std::sync::atomic::Ordering::Acquire))
    }

    fn update(&self, f: impl Fn(u8) -> u8) -> bool {
        use std::sync::atomic::Ordering::{AcqRel, Acquire};
        let mut prev = self.0.load(Acquire);
        loop {
            let next = f(prev);
            match self.0.compare_exchange_weak(prev, next, AcqRel, Acquire) {
                Ok(_) => {
                    let changed = Self::resolve_bars(prev) != Self::resolve_bars(next);
                    #[cfg(all(target_os = "linux", feature = "dbus"))]
                    if changed {
                        super::linux::bump_generation();
                    }
                    return changed;
                }
                Err(actual) => prev = actual,
            }
        }
    }

    /// Records an authoritative XDG Settings portal `overlay-scrolling` value. Returns `true`
    /// when the effective [`ScrollBars`] preference changed.
    #[doc(hidden)] pub fn record_portal(&self, overlay_scrolling: bool) -> bool {
        self.update(|b| {
            let b = (b | Self::PORTAL_KNOWN) & !Self::PORTAL_ALWAYS;
            if overlay_scrolling { b } else { b | Self::PORTAL_ALWAYS }
        })
    }

    /// Records a one-shot off-UI-thread fallback `overlay-scrolling` value. Never overwrites an
    /// authoritative portal answer. Returns `true` when the effective [`ScrollBars`] changed.
    #[doc(hidden)] pub fn record_fallback(&self, overlay_scrolling: bool) -> bool {
        self.update(|b| {
            if b & Self::PORTAL_KNOWN != 0 {
                return b;
            }
            let b = b & !Self::FALLBACK_ALWAYS;
            if overlay_scrolling { b } else { b | Self::FALLBACK_ALWAYS }
        })
    }
}
