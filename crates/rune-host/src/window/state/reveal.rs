//! Bringing a window on screen. `AppHandle::show`, `AppHandle::open` (and `activate`) and a
//! launcher's cached reveal are one transition that differs only in what each asks for: focus,
//! restoring a minimised window, and whether the frame shown is already drawn.

use crate::machine::Effects;
#[cfg(not(target_arch = "wasm32"))]
use super::{Cover, Life};

/// What brings the window on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Reveal {
    /// `AppHandle::show`: no focus, and a minimised window stays minimised.
    Show,
    /// `AppHandle::open` or `activate`: restores a minimised window and focuses it.
    Open,
    /// A launcher shows the frame it kept rendering while hidden, and takes the keys.
    Cached,
}

/// The window as a reveal finds it. `minimized` is the platform's answer, which on macOS
/// stays true into a deminiaturize (`Win::minimized`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Found {
    /// No native window: never created, released while hidden, or unmapped (Wayland).
    Missing,
    /// A window off screen: hidden, or not shown yet.
    Hidden { minimized: bool },
    Shown { covered: bool, minimized: bool },
    /// An existing Wayland toplevel with confirmed `Cover::System` (`xdg_toplevel` v6
    /// `SUSPENDED`): reveal/activation keeps the cover until the compositor clears `SUSPENDED`.
    ShownSuspended,
}

/// What a reveal does, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum RevealEffect {
    /// Re-reads the accent and scroller style, whose redraw a hidden window may have missed.
    ReadSystem,
    /// Builds what changed while the window was away and takes its new height before it is
    /// ordered in (`Host::build_for_show`).
    Build,
    /// Applies a pending window frame request (such as a `fit_content_height` height queued
    /// while hidden) at once and resizes the surface before ordering in.
    ApplyFrame,
    /// Applies a placement request.
    Place,
    /// Creates the window, which comes on screen as it opens.
    Create,
    OrderIn { focus: bool },
    Unminimize,
    /// Paints the settled state of what moved while the window was away in its first frame
    /// (guarantee 8), unless `Build` already did.
    Settle,
    /// It's on screen and uncovered; `live` unless it stays minimised (`Runtime::set_live_visible`).
    Shown { live: bool },
    /// Keeps an existing Wayland window's confirmed `Cover::System` (`SUSPENDED`) intact with
    /// `live = false` across reveal/activation until the compositor clears `SUSPENDED`.
    KeepSystemCover,
    /// The frame a resting wake asked for won't stand for its poll.
    CancelTimerFrame,
    /// Publishes the native window number.
    Number,
    /// Focuses it, or on Wayland and X11 activates it with the open's token.
    Focus,
    Redraw,
    /// Asks for a frame only when the frame it reveals left motion running.
    RedrawIfMoving,
}

impl Reveal {
    #[doc(hidden)] pub fn effects(self, found: Found) -> Effects<RevealEffect> {
        use RevealEffect::*;
        let mut out = Effects::none();
        let (hidden, covered, minimized) = match found {
            Found::Missing => {
                if self != Reveal::Cached { out.extend([ReadSystem, Create]); }
                return out;
            }
            Found::ShownSuspended => {
                if self == Reveal::Cached {
                    out.extend([OrderIn { focus: true }, Shown { live: true }, CancelTimerFrame, Number, RedrawIfMoving]);
                } else {
                    out.extend([ReadSystem, Place, KeepSystemCover, CancelTimerFrame, Number]);
                    if self == Reveal::Open { out.push(Focus); }
                }
                return out;
            }
            Found::Hidden { minimized } => (true, false, minimized),
            Found::Shown { covered, minimized } => (false, covered, minimized),
        };
        if self == Reveal::Cached {
            if hidden { out.extend([ApplyFrame, Place]); }
            out.extend([OrderIn { focus: true }, Shown { live: true }, CancelTimerFrame, Number, RedrawIfMoving]);
            return out;
        }
        let restores = self == Reveal::Open && minimized;
        out.push(ReadSystem);
        if hidden || restores { out.push(Build); }
        out.push(Place);
        if hidden { out.push(OrderIn { focus: false }); }
        if restores { out.push(Unminimize); }
        if hidden || covered || restores { out.push(Settle); }
        // A minimised window doesn't draw (on macOS occlusion says so instead).
        let stays_minimized = minimized && !restores && !cfg!(target_os = "macos");
        out.extend([Shown { live: !stays_minimized }, CancelTimerFrame, Number]);
        if self == Reveal::Open { out.push(Focus); }
        out.push(Redraw);
        out
    }
}

/// Classifies an existing native window for [`Reveal::effects`].
///
/// A `Life::Shown` window whose native handle is no longer visible (for example after an external
/// Win32 `ShowWindow(SW_HIDE)`) maps to [`Found::Hidden`] so reveal orders it back in.
///
/// On Wayland, an already-shown toplevel with confirmed `Cover::System` (`xdg_toplevel` v6
/// `SUSPENDED`) maps to [`Found::ShownSuspended`] so `show()` / `open()` / `activate()` keep the
/// cover until the compositor clears `SUSPENDED` (a denied `xdg_activation_v1` request emits no
/// follow-up configure). Speculative `Cover::Surface`, non-Wayland platforms, and hidden/unopened
/// windows retain standard reveal semantics.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn found_for_window(life: Life, minimized: bool, native_visible: bool, wayland: bool) -> Found {
    match life {
        Life::Shown { .. } if !native_visible => Found::Hidden { minimized },
        Life::Shown { sight } if wayland && sight.has(Cover::System) => Found::ShownSuspended,
        Life::Shown { sight } => Found::Shown { covered: sight.covered(), minimized },
        _ => Found::Hidden { minimized },
    }
}

/// What [`Host::resume`](crate::window::host::Host::resume) does for a window at launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ResumeAction {
    /// macOS launcher panel: create hidden and prepare its cached frame; reveal immediately
    /// only when `open_at_start && visible`.
    Launcher { reveal: bool },
    /// Open (create) the native window at launch.
    Open,
    /// Defer native window creation until the first `open()` or `show()` (`App::windowless`,
    /// or `WindowOptions::default().visible(false)` on Wayland, where there is no hidden toplevel).
    Defer,
}

/// Decides whether `Host::resume` creates a native window at launch or defers creation.
///
/// Wayland has no hidden toplevel (`winit`'s Wayland `set_visible` is a no-op, so
/// `create_window` immediately creates an `xdg_toplevel` that compositors and docks list).
/// Matching the Wayland hide/close path ("unmap by destroying, recreate on open"),
/// `WindowOptions::default().visible(false)` defers creation on Wayland until the first `open()` or
/// `show()`, while X11, macOS, and Windows continue creating `visible: false` windows hidden at
/// launch.
#[doc(hidden)] pub const fn resume_action(
    launcher: bool,
    open_at_start: bool,
    visible: bool,
    wayland: bool,
) -> ResumeAction {
    if launcher {
        ResumeAction::Launcher { reveal: open_at_start && visible }
    } else if open_at_start && (visible || !wayland) {
        ResumeAction::Open
    } else {
        ResumeAction::Defer
    }
}

/// Whether a newly created native window should map visibly.
///
/// A macOS launcher panel always creates hidden so its first frame renders at alpha zero.
/// Any other window created after startup (`started == true`, including a windowless,
/// Wayland-deferred, hidden-destroyed, or released window on its first `open()` / `show()`)
/// maps visibly; a launch-time creation (`started == false`) follows `WindowOptions::visible`.
#[doc(hidden)] pub const fn create_visible(
    launcher: bool,
    started: bool,
    option_visible: bool,
) -> bool {
    !launcher && (started || option_visible)
}

/// Whether a macOS `Host::reveal` should run a synchronous redraw and flush the resulting Core
/// Animation transaction.
///
/// Non-cached reveals (`Reveal::Show`, `Reveal::Open`) redraw synchronously whenever the reveal
/// ordered a hidden window in (including when a resize while hidden already transitioned
/// `HiddenDrawable` from `Shrunk` back to `Full` via `Configured`) or restored a shrunk hidden
/// drawable (such as on unminimize). Cached launcher reveals (`Reveal::Cached`) stay gated
/// strictly on `restored_hidden` so steady-state launcher reveals remain zero-redraw.
#[doc(hidden)] pub const fn macos_reveal_draws_synchronously(
    cached: bool,
    ordered_in: bool,
    restored_hidden: bool,
) -> bool {
    if cached { restored_hidden } else { ordered_in || restored_hidden }
}
