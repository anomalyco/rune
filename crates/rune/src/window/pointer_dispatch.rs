//! Native pointer dispatch policy ([`PointerDispatch`]) and immediate zero-dt drain helper.

/// Controls when a native desktop window or input-taking overlay drains queued pointer button
/// presses and releases.
///
/// By default ([`PointerDispatch::Batched`]), native hosts queue mouse button and touch press /
/// release events into the runtime action queue and drain them on the next display-paced frame.
/// For latency-sensitive native apps—where a press or release handler needs to update
/// authoritative state, notify a background thread, or start a state machine before the next
/// frame acquires a drawable—[`PointerDispatch::Immediate`] drains queued pointer press and
/// release input immediately on receipt without acquiring, encoding, or presenting a drawable;
/// visual updates still wait for normal frame pacing.
///
/// Configure per window with [`App::pointer_dispatch`](crate::App::pointer_dispatch) or
/// [`WindowSpec::pointer_dispatch`](crate::WindowSpec::pointer_dispatch), and per input-taking
/// overlay with [`ConfiguredOverlay::pointer_dispatch`](crate::ConfiguredOverlay::pointer_dispatch).
///
/// # What immediate dispatch covers
///
/// - Native desktop windows (macOS, Windows, Linux X11/Wayland) and input-taking overlays
///   ([`OverlayInput::All`](crate::OverlayInput::All) /
///   [`OverlayInput::Regions`](crate::OverlayInput::Regions), plus injected presses on
///   [`OverlayHandle::send_pointer`](crate::OverlayHandle::send_pointer)).
/// - Mouse button presses and releases (primary, secondary, macOS Control+click, middle, and
///   extra buttons) and touch press/release/cancel edges. Continuous pointer motion
///   (`CursorMoved`, `TouchPhase::Moved`) and scroll/gesture streams stay display-paced, while
///   any preceding queued hover or move actions ahead of a press/release drain in FIFO order.
/// - Drains the already-ordered runtime queue with a zero-dt runtime pass (plus bounded
///   same-turn follow-ups), then flushes clipboard writes, platform/IME/cursor state, haptics,
///   and window shell requests (including native popup menus). Because the queue is consumed,
///   the next paced draw never handles the same press or release twice.
/// - Animations started from rest during an immediate step hold the frame clock at the receipt
///   time so the next paced frame does not charge the prior idle gap to newly started tracks;
///   animations that were already running keep real elapsed time.
///
/// # Environment override and kill switch
///
/// `RUNE_POINTER_DISPATCH` overrides the configured builder value without a rebuild:
///
/// - `"immediate"`, `"1"`, `"true"`, `"yes"`, or `"on"` (ASCII case-insensitive) selects
///   [`PointerDispatch::Immediate`].
/// - `"batched"`, `"0"`, `"false"`, `"no"`, or `"off"` selects [`PointerDispatch::Batched`]
///   and acts as an unconditional kill switch over [`PointerDispatch::Immediate`].
/// - Unset, empty, or unrecognized values leave the builder value in effect.
///
/// # Where it does nothing
///
/// Ignored on web (`wasm32`), iOS, headless hosts, and native input on overlays with
/// [`OverlayInput::None`](crate::OverlayInput::None).
///
/// ```no_run
/// use rune::{App, AppSpec, PointerDispatch, el};
///
/// App::new(AppSpec::new("Transport", (800.0, 520.0), || (), |_, _| el()))
///     .pointer_dispatch(PointerDispatch::Immediate)
///     .run();
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PointerDispatch {
    /// Framework default: queue pointer presses and releases and drain them on the next
    /// display-paced frame.
    #[default]
    Batched,
    /// Native hosts: drain queued pointer presses and releases immediately on receipt without
    /// acquiring, encoding, or presenting a drawable; visual changes still wait for normal frame
    /// pacing.
    Immediate,
}

impl PointerDispatch {
    /// Environment variable overriding [`App::pointer_dispatch`](crate::App::pointer_dispatch),
    /// [`WindowSpec::pointer_dispatch`](crate::WindowSpec::pointer_dispatch), and
    /// [`ConfiguredOverlay::pointer_dispatch`](crate::ConfiguredOverlay::pointer_dispatch)
    /// without a rebuild.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) const ENV_VAR: &str = "RUNE_POINTER_DISPATCH";

    /// Parses a `RUNE_POINTER_DISPATCH` environment value.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn parse_env(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("immediate")
            || trimmed == "1"
            || trimmed.eq_ignore_ascii_case("true")
            || trimmed.eq_ignore_ascii_case("yes")
            || trimmed.eq_ignore_ascii_case("on")
        {
            Some(Self::Immediate)
        } else if trimmed.eq_ignore_ascii_case("batched")
            || trimmed == "0"
            || trimmed.eq_ignore_ascii_case("false")
            || trimmed.eq_ignore_ascii_case("no")
            || trimmed.eq_ignore_ascii_case("off")
        {
            Some(Self::Batched)
        } else {
            None
        }
    }

    /// Resolves the effective policy from this builder value and an optional
    /// `RUNE_POINTER_DISPATCH` override. A recognized override wins over `self`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn resolve(self, env: Option<&str>) -> Self {
        env.and_then(Self::parse_env).unwrap_or(self)
    }

    /// Effective policy for this host, resolving `RUNE_POINTER_DISPATCH` over `self`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn effective(self) -> Self {
        self.resolve(crate::env::var(Self::ENV_VAR).as_deref())
    }

    /// Whether immediate pointer dispatch is enabled for this effective policy.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) const fn is_immediate(self) -> bool {
        matches!(self, Self::Immediate)
    }
}

/// Drains already-queued pointer press or release input with a zero-dt runtime step (plus bounded
/// chained-input follow-ups) without acquiring or presenting a drawable.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn step_immediate_pointer_core(
    policy: PointerDispatch,
    rt: &mut crate::runtime::RuntimeCore,
    app: &mut dyn crate::runtime::AppDriver,
    clock: &mut crate::frame::clock::FrameClock,
    now: crate::time::Instant,
    compositing: bool,
) -> bool {
    crate::window::step_immediate_input_core(policy.is_immediate(), rt, app, clock, now, compositing)
}

impl<S: 'static> crate::App<S> {
    /// Controls when this native window drains queued pointer button presses and releases
    /// ([`PointerDispatch`]).
    ///
    /// Defaults to [`PointerDispatch::Batched`], which queues pointer presses and releases and
    /// drains them on the next display-paced frame. [`PointerDispatch::Immediate`] drains queued
    /// mouse button presses/releases and touch start/end/cancel edges immediately on receipt
    /// without acquiring, encoding, or presenting a drawable while keeping visual presentation
    /// paced to the display.
    ///
    /// `RUNE_POINTER_DISPATCH` overrides this setting without a rebuild
    /// (`immediate`/`1`/`true`/`yes`/`on` => `Immediate`,
    /// `batched`/`0`/`false`/`no`/`off` => `Batched` kill switch). Ignored on web, iOS,
    /// and headless hosts.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, PointerDispatch, el};
    ///
    /// App::new(AppSpec::new("Transport", (800.0, 520.0), || (), |_, _| el()))
    ///     .pointer_dispatch(PointerDispatch::Immediate)
    ///     .run();
    /// ```
    pub fn pointer_dispatch(mut self, mode: PointerDispatch) -> Self {
        self.pointer_dispatch = mode;
        self
    }
}

#[cfg(test)]
#[path = "pointer_dispatch_tests.rs"]
mod tests;
