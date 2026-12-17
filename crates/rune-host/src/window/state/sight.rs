//! Whether a shown window can be seen. The system says so (macOS's occlusion state, which
//! winit sends as `WindowEvent::Occluded`); a drawable refused as occluded says it until its
//! retry looks again; on Windows, other windows over the whole of it, minimising it or another
//! virtual desktop say it (`platform::win32::occlusion`, after Chromium's occlusion tracker).
//! Any one covers it, and it shows again once none does. A covered window draws nothing and
//! runs no motion: `poll`, due timers and queued input still run (`covered_step`), and
//! `App::on_visibility` hears it go and come back, as a page's `visibilitychange` does.

#[cfg(not(target_arch = "wasm32"))]
use std::num::NonZeroU8;

/// What says a shown window can't be seen.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Cover {
    /// The system's occlusion notification.
    System = 1,
    /// A drawable refused as occluded, before any notification said so.
    Surface = 2,
    /// Windows: other windows cover it whole, it's minimised, or it's on another virtual desktop.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    Windows = 4,
}

/// A shown window's sight.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Sight {
    Seen,
    /// What covers it: a set of `Cover`s, never empty.
    #[cfg(not(target_arch = "wasm32"))]
    Covered(NonZeroU8),
}

#[cfg(not(target_arch = "wasm32"))]
impl Sight {
    #[doc(hidden)] pub fn covered(self) -> bool { matches!(self, Sight::Covered(_)) }

    /// Whether `cover` is among what covers it.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    #[doc(hidden)] pub fn has(self, cover: Cover) -> bool { matches!(self, Sight::Covered(set) if set.get() & cover as u8 != 0) }

    /// `cover` starts (`on`) or stops covering the window. A notification, either way,
    /// supersedes a refused drawable's guess, which only stood in for one.
    #[doc(hidden)] pub fn step(self, cover: Cover, on: bool) -> Sight {
        let mut bits = match self {
            Sight::Seen => 0,
            Sight::Covered(set) => set.get(),
        };
        if cover != Cover::Surface { bits &= !(Cover::Surface as u8); }
        bits = if on { bits | cover as u8 } else { bits & !(cover as u8) };
        NonZeroU8::new(bits).map_or(Sight::Seen, Sight::Covered)
    }
}
