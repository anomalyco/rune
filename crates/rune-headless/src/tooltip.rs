//! Headless [`Tooltip`] and [`HoverCard`] behavioural primitives plus the deterministic
//! [`TooltipState`] show/hide delay state machine.
//!
//! Zero default visual chrome or design tokens, and zero wall-clock calls:
//! callers drive [`TooltipState::step`] with their own monotonic clock in seconds (`now: f64`).

use std::cell::Cell;
use std::rc::Rc;

use rune::machine::Effects;
use rune::{BoolHandler, El, Tx, TxHandler};

use super::popover::{apply_opt, builder_setters, floating_builder_setters};
use crate::{FloatingPlacement, Placement, anchor_trigger, nonblank, trigger_key};

/// Tolerance in seconds when comparing a tick clock against a scheduled deadline (matching
/// [`crate::ToastStack`]).
const TICK_EPS: f64 = 1e-3;

/// Default tooltip open delay in seconds (600 ms, matching Kobalte / `TooltipStyle::help_look`).
pub const DEFAULT_TOOLTIP_OPEN_DELAY: f64 = 0.6;
/// Default warm-group skip delay in seconds (300 ms, matching Kobalte / `TooltipStyle::help_look`).
pub const DEFAULT_TOOLTIP_SKIP_DELAY: f64 = 0.3;
/// Default hover card open delay in seconds (300 ms).
pub const DEFAULT_HOVER_CARD_OPEN_DELAY: f64 = 0.3;
/// Default hover card close delay in seconds (200 ms) so the pointer can cross the gap into the
/// card without dismissing it.
pub const DEFAULT_HOVER_CARD_CLOSE_DELAY: f64 = 0.2;

/// Standard tooltip surface sub-element key: `{key}-tooltip`.
pub fn tooltip_key(key: &str) -> String {
    [key, "-tooltip"].concat()
}

/// Standard hover card surface sub-element key: `{key}-card`.
pub fn hover_card_key(key: &str) -> String {
    [key, "-card"].concat()
}

fn sanitize_delay(secs: f64) -> f64 {
    if secs.is_finite() { secs.max(0.0) } else { 0.0 }
}

/// Phase of a [`TooltipState`] show/hide delay machine.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum TooltipPhase {
    /// Hidden with no pending timer.
    #[default]
    Closed,
    /// Trigger entered; waiting until `due` (clock seconds) before opening.
    Opening { due: f64 },
    /// Visible and active (trigger hovered, interactive content hovered, or trigger focused).
    Open,
    /// Still visible while waiting until `due` (clock seconds) before closing, allowing the
    /// pointer to bridge into an interactive [`HoverCard`] or return to the trigger.
    Closing { due: f64 },
}

/// Deterministic events accepted by [`TooltipState::step`]. All `now` timestamps are clock
/// seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TooltipEvent {
    /// Pointer entered the trigger.
    TriggerEnter { now: f64 },
    /// Pointer left the trigger.
    TriggerLeave { now: f64 },
    /// Pointer entered the floating content surface.
    ContentEnter { now: f64 },
    /// Pointer left the floating content surface.
    ContentLeave { now: f64 },
    /// Trigger gained keyboard focus.
    Focus { now: f64 },
    /// Trigger lost keyboard focus.
    Blur { now: f64 },
    /// User pressed `Escape` to dismiss immediately.
    Escape { now: f64 },
    /// User pressed/activated the trigger.
    Press { now: f64 },
    /// Clock advanced to `now` seconds.
    Tick { now: f64 },
}

/// Side effects emitted by [`TooltipState::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TooltipEffect {
    /// Schedule a [`TooltipEvent::Tick`] wake at this clock time (seconds).
    WakeAt(f64),
    /// The surface transitioned from hidden to visible.
    Opened,
    /// The surface transitioned from visible to hidden.
    Closed,
}

/// Deterministic show/hide delay state machine shared by headless [`Tooltip`] and [`HoverCard`].
///
/// Supports configurable open delay, close delay (for bridging the pointer across the gap between
/// trigger and floating card), warm `skip_delay` reopening after a recent natural close, instant
/// keyboard-focus opening, `Escape` dismissal, and optional press dismissal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TooltipState {
    phase: TooltipPhase,
    open_delay: f64,
    close_delay: f64,
    skip_delay: f64,
    open_on_focus: bool,
    interactive: bool,
    dismiss_on_press: bool,
    trigger_hovered: bool,
    content_hovered: bool,
    focused: bool,
    last_closed: Option<f64>,
}

impl Default for TooltipState {
    fn default() -> Self {
        Self::tooltip()
    }
}

macro_rules! delay_setters {
    ($($f:ident),+) => {
        $( #[doc = concat!("Sets `", stringify!($f), "` in seconds (clamps to `0.0`).")] pub fn $f(mut self, secs: f64) -> Self { self.$f = sanitize_delay(secs); self } )+
    };
}

impl TooltipState {
    /// Creates a delay machine with explicit `open_delay` and `close_delay` in seconds.
    /// Non-finite or negative delays clamp to `0.0`.
    pub fn new(open_delay: f64, close_delay: f64) -> Self {
        Self {
            phase: TooltipPhase::Closed,
            open_delay: sanitize_delay(open_delay),
            close_delay: sanitize_delay(close_delay),
            skip_delay: 0.0,
            open_on_focus: true,
            interactive: true,
            dismiss_on_press: true,
            trigger_hovered: false,
            content_hovered: false,
            focused: false,
            last_closed: None,
        }
    }

    /// Standard tooltip preset: 600 ms open delay, 0 ms close delay, 300 ms warm skip delay,
    /// opens immediately on keyboard focus, interactive content hover supported (WCAG 1.4.13),
    /// and dismisses on trigger press.
    pub fn tooltip() -> Self {
        Self::new(DEFAULT_TOOLTIP_OPEN_DELAY, 0.0)
            .skip_delay(DEFAULT_TOOLTIP_SKIP_DELAY)
            .open_on_focus(true)
            .interactive(true)
            .dismiss_on_press(true)
    }

    /// Standard hover-card preset: 300 ms open delay, 200 ms close delay so the pointer can cross
    /// the gutter into the card, no skip delay, does not open on focus by default, interactive
    /// content hover enabled, and stays open on trigger press.
    pub fn hover_card() -> Self {
        Self::new(
            DEFAULT_HOVER_CARD_OPEN_DELAY,
            DEFAULT_HOVER_CARD_CLOSE_DELAY,
        )
        .skip_delay(0.0)
        .open_on_focus(false)
        .interactive(true)
        .dismiss_on_press(false)
    }

    delay_setters!(open_delay, close_delay, skip_delay);
    builder_setters!((set(bool): open_on_focus, interactive, dismiss_on_press));

    /// Returns whether the floating surface should be mounted (`Open` or `Closing`).
    pub const fn is_open(&self) -> bool {
        matches!(
            self.phase,
            TooltipPhase::Open | TooltipPhase::Closing { .. }
        )
    }

    /// Returns the current [`TooltipPhase`].
    pub const fn phase(&self) -> TooltipPhase {
        self.phase
    }

    /// Returns the next pending deadline in clock seconds, if in `Opening` or `Closing`.
    pub const fn next_due(&self) -> Option<f64> {
        match self.phase {
            TooltipPhase::Opening { due } | TooltipPhase::Closing { due } => Some(due),
            TooltipPhase::Closed | TooltipPhase::Open => None,
        }
    }

    /// Timestamp of the most recent natural close, used for warm [`Self::skip_delay`] reopening.
    /// Cleared after an explicit `Escape` or `Press` dismissal.
    pub const fn last_closed(&self) -> Option<f64> {
        self.last_closed
    }

    /// Resets the state machine to `Closed` and clears hover, focus, and warm-reopen memory.
    pub fn reset(&mut self) {
        self.phase = TooltipPhase::Closed;
        self.trigger_hovered = false;
        self.content_hovered = false;
        self.focused = false;
        self.last_closed = None;
    }

    fn is_active(&self) -> bool {
        self.trigger_hovered
            || (self.interactive && self.content_hovered)
            || (self.open_on_focus && self.focused)
    }

    fn should_skip_open_delay(&self, now: f64) -> bool {
        if self.open_delay <= 0.0 {
            return true;
        }
        self.skip_delay > 0.0
            && self
                .last_closed
                .is_some_and(|t| now >= t && now - t <= self.skip_delay)
    }

    fn maybe_close(&mut self, now: f64) -> Effects<TooltipEffect> {
        if self.is_active() {
            return Effects::none();
        }
        match self.phase {
            TooltipPhase::Closed | TooltipPhase::Closing { .. } => Effects::none(),
            TooltipPhase::Opening { .. } => {
                self.phase = TooltipPhase::Closed;
                Effects::none()
            }
            TooltipPhase::Open => {
                let due = now + self.close_delay;
                if self.close_delay <= 0.0 || !due.is_finite() {
                    self.phase = TooltipPhase::Closed;
                    self.last_closed = Some(now);
                    Effects::one(TooltipEffect::Closed)
                } else {
                    self.phase = TooltipPhase::Closing { due };
                    Effects::one(TooltipEffect::WakeAt(due))
                }
            }
        }
    }

    fn dismiss_now(&mut self) -> Effects<TooltipEffect> {
        self.content_hovered = false;
        self.last_closed = None;
        match self.phase {
            TooltipPhase::Closed => Effects::none(),
            TooltipPhase::Opening { .. } => {
                self.phase = TooltipPhase::Closed;
                Effects::none()
            }
            TooltipPhase::Open | TooltipPhase::Closing { .. } => {
                self.phase = TooltipPhase::Closed;
                Effects::one(TooltipEffect::Closed)
            }
        }
    }

    /// Advances the delay machine by one [`TooltipEvent`] and returns any side effects.
    /// Non-finite timestamps are ignored.
    pub fn step(&mut self, event: TooltipEvent) -> Effects<TooltipEffect> {
        let now = match event {
            TooltipEvent::TriggerEnter { now }
            | TooltipEvent::TriggerLeave { now }
            | TooltipEvent::ContentEnter { now }
            | TooltipEvent::ContentLeave { now }
            | TooltipEvent::Focus { now }
            | TooltipEvent::Blur { now }
            | TooltipEvent::Escape { now }
            | TooltipEvent::Press { now }
            | TooltipEvent::Tick { now } => now,
        };
        if !now.is_finite() {
            return Effects::none();
        }
        match event {
            TooltipEvent::TriggerEnter { now } => {
                self.trigger_hovered = true;
                match self.phase {
                    TooltipPhase::Closed => {
                        let due = now + self.open_delay;
                        if self.should_skip_open_delay(now) || !due.is_finite() {
                            self.phase = TooltipPhase::Open;
                            Effects::one(TooltipEffect::Opened)
                        } else {
                            self.phase = TooltipPhase::Opening { due };
                            Effects::one(TooltipEffect::WakeAt(due))
                        }
                    }
                    TooltipPhase::Closing { .. } => {
                        self.phase = TooltipPhase::Open;
                        Effects::none()
                    }
                    TooltipPhase::Opening { .. } | TooltipPhase::Open => Effects::none(),
                }
            }
            TooltipEvent::TriggerLeave { now } => {
                self.trigger_hovered = false;
                self.maybe_close(now)
            }
            TooltipEvent::ContentEnter { .. } => {
                if !self.interactive {
                    return Effects::none();
                }
                self.content_hovered = true;
                if matches!(self.phase, TooltipPhase::Closing { .. }) {
                    self.phase = TooltipPhase::Open;
                }
                Effects::none()
            }
            TooltipEvent::ContentLeave { now } => {
                self.content_hovered = false;
                if !self.interactive {
                    return Effects::none();
                }
                self.maybe_close(now)
            }
            TooltipEvent::Focus { .. } => {
                self.focused = true;
                if !self.open_on_focus {
                    return Effects::none();
                }
                match self.phase {
                    TooltipPhase::Closed | TooltipPhase::Opening { .. } => {
                        self.phase = TooltipPhase::Open;
                        Effects::one(TooltipEffect::Opened)
                    }
                    TooltipPhase::Closing { .. } => {
                        self.phase = TooltipPhase::Open;
                        Effects::none()
                    }
                    TooltipPhase::Open => Effects::none(),
                }
            }
            TooltipEvent::Blur { now } => {
                self.focused = false;
                self.maybe_close(now)
            }
            TooltipEvent::Escape { .. } => self.dismiss_now(),
            TooltipEvent::Press { .. } => {
                if self.dismiss_on_press {
                    self.dismiss_now()
                } else {
                    Effects::none()
                }
            }
            TooltipEvent::Tick { now } => match self.phase {
                TooltipPhase::Opening { due } if !due.is_finite() || now + TICK_EPS >= due => {
                    self.phase = TooltipPhase::Open;
                    Effects::one(TooltipEffect::Opened)
                }
                TooltipPhase::Closing { due } if !due.is_finite() || now + TICK_EPS >= due => {
                    self.phase = TooltipPhase::Closed;
                    self.last_closed = Some(now);
                    Effects::one(TooltipEffect::Closed)
                }
                _ => Effects::none(),
            },
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
enum HintAnchor {
    #[default]
    Trigger,
    Key(String),
    Rect([f32; 4]),
}

#[derive(Default)]
struct FloatingHintCore {
    key: String,
    anchor: HintAnchor,
    trigger: Option<El>,
    content: Option<El>,
    open: bool,
    floating: FloatingPlacement,
    role: Option<&'static str>,
    label: Option<String>,
    description: Option<String>,
    describe_trigger: bool,
    described_by: bool,
    trigger_hover: Option<BoolHandler>,
    trigger_focus: Option<BoolHandler>,
    content_hover: Option<BoolHandler>,
    content_focus: Option<BoolHandler>,
    escape: Option<TxHandler>,
}

impl FloatingHintCore {
    fn new(key: impl Into<String>, role: Option<&'static str>, describe_trigger: bool) -> Self {
        Self {
            key: key.into(),
            floating: FloatingPlacement::new(Placement::Bottom),
            role,
            describe_trigger,
            ..Self::default()
        }
    }

    fn build_overlay(self, surface_key: String, default_surface: fn() -> El, layer: &mut Vec<El>) {
        if !self.open {
            return;
        }
        let mut surface = self
            .content
            .unwrap_or_else(default_surface)
            .key(surface_key);
        apply_opt!(surface;
            self.role => role,
            self.label => label,
            self.description => description,
            self.content_hover => on_hover_change_handler,
            self.content_focus => chain_on_focus_within_change_handler,
            self.escape => on_escape_handler,
        );
        let positioned = match &self.anchor {
            HintAnchor::Trigger => self.floating.apply(surface, &trigger_key(&self.key)),
            HintAnchor::Key(key) => self.floating.apply(surface, key),
            HintAnchor::Rect(rect) => self.floating.apply_rect(surface, *rect),
        };
        layer.push(positioned);
    }

    fn build(mut self, surface_key: String, default_surface: fn() -> El, layer: &mut Vec<El>) -> El {
        let anchor_key = trigger_key(&self.key);
        let open = self.open;
        let described = (open && self.describe_trigger)
            .then(|| self.label.clone())
            .flatten();
        let link_describedby = open && self.described_by;
        let trigger_hover = self.trigger_hover.take();
        let trigger_focus = self.trigger_focus.take();

        let trigger = self.trigger.take().map(|mut t| {
            apply_opt!(t; described => description);
            if link_describedby {
                t = t.described_by(surface_key.clone());
            }
            t
        });
        let mut anchor = anchor_trigger(anchor_key.clone(), trigger);
        apply_opt!(anchor; trigger_hover => on_hover_change_handler);
        if let Some(handler) = trigger_focus {
            if open {
                let transferring = Rc::new(Cell::new(false));
                let wrap = |handler: BoolHandler, other: String, flag: Rc<Cell<bool>>| {
                    BoolHandler::from_erased(move |state, focused, tx| {
                        if focused {
                            if flag.replace(false) {
                                return;
                            }
                        } else if tx.focus_within(&other) {
                            flag.set(true);
                            return;
                        }
                        handler.call(state, focused, tx);
                    })
                };
                anchor = anchor.chain_on_focus_within_change_handler(wrap(
                    handler.clone(),
                    surface_key.clone(),
                    Rc::clone(&transferring),
                ));
                self.content_focus = Some(wrap(handler, anchor_key, transferring));
            } else {
                anchor = anchor.chain_on_focus_within_change_handler(handler);
            }
        }
        self.build_overlay(surface_key, default_surface, layer);
        anchor
    }
}

macro_rules! impl_hint_common {
    ($ty:ty, $role:expr, $describe:expr, $key_fn:path, $default_surface:path) => {
        impl $ty {
            /// Creates a headless floating hint keyed `key` (closed, `Bottom` placement, 4 pt gap).
            pub fn new(key: impl Into<String>) -> Self { Self { core: FloatingHintCore::new(key, $role, $describe) } }
            floating_builder_setters!(surface: core.);
            /// Anchors the floating surface to an independently keyed element instead of `{key}-trigger`.
            /// Passing an empty string restores `{key}-trigger`. Replaces any prior [`Self::anchor_rect`].
            pub fn anchor_key(mut self, key: impl Into<String>) -> Self {
                let key = key.into();
                self.core.anchor = if key.is_empty() { HintAnchor::Trigger } else { HintAnchor::Key(key) };
                self
            }
            /// Anchors the floating surface to an explicit window-point rect `[x, y, w, h]` via
            /// [`El::anchored_rect`] / [`El::anchored_rect_fit`]. Replaces any prior [`Self::anchor_key`].
            pub fn anchor_rect(mut self, rect: [f32; 4]) -> Self {
                self.core.anchor = HintAnchor::Rect(rect);
                self
            }
            /// Accessible name (`aria-label`) on the floating surface.
            pub fn label(mut self, label: impl Into<String>) -> Self { self.core.label = nonblank(label); self }
            /// Whether the trigger sets `aria-describedby` pointing to the open surface (`false` by default).
            pub fn described_by(mut self, enabled: bool) -> Self { self.core.described_by = enabled; self }
            /// Installs a pre-erased trigger hover [`BoolHandler`].
            pub fn on_trigger_hover_handler(mut self, handler: BoolHandler) -> Self { self.core.trigger_hover = Some(handler); self }
            /// Attaches [`El::on_escape`] to the open surface so `Escape` dismisses it.
            pub fn on_escape<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self { self.on_escape_handler(TxHandler::new(f)) }
            /// Installs a pre-erased `Escape` dismissal [`TxHandler`].
            pub fn on_escape_handler(mut self, handler: TxHandler) -> Self { self.core.escape = Some(handler); self }
            /// Pushes only the open floating surface into `layer` without rendering a trigger wrapper,
            /// for surfaces anchored via [`Self::anchor_key`] or [`Self::anchor_rect`]. Does nothing while closed.
            pub fn build_overlay(self, layer: &mut Vec<El>) { let key = $key_fn(&self.core.key); self.core.build_overlay(key, $default_surface, layer); }
            /// Returns the keyed trigger wrapper (`{key}-trigger`) and, when open, pushes the anchored surface into `layer`.
            pub fn build(self, layer: &mut Vec<El>) -> El { let key = $key_fn(&self.core.key); self.core.build(key, $default_surface, layer) }
        }
    };
}

macro_rules! impl_bool_handlers {
    (tx: $( $on:ident => $on_handler:ident; )*) => {
        $(
            #[doc = concat!("Registers a typed `", stringify!($on), "` callback.")]
            pub fn $on<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
                self.$on_handler(BoolHandler::new(f))
            }
        )*
    };
    (pair: $( $on:ident, $on_tx:ident => $on_handler:ident; )*) => {
        $(
            #[doc = concat!("Registers a typed `", stringify!($on), "` callback.")]
            pub fn $on<S: 'static>(self, f: impl Fn(&mut S, bool) + 'static) -> Self {
                self.$on_handler(BoolHandler::new(move |s: &mut S, over, _| f(s, over)))
            }
            #[doc = concat!("[`Self::", stringify!($on), "`] receiving [`Tx`].")]
            pub fn $on_tx<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
                self.$on_handler(BoolHandler::new(f))
            }
        )*
    };
}

/// Headless anchored tooltip builder: wraps a trigger in `{key}-trigger` and, while `open` is
/// true, pushes the caller-supplied surface into `layer` keyed `{key}-tooltip` with
/// `role="tooltip"`, optional accessible label, trigger description / `aria-describedby` link,
/// floating placement, and optional hover/focus/Escape hooks.
pub struct Tooltip {
    core: FloatingHintCore,
}

impl_hint_common!(Tooltip, Some("tooltip"), true, tooltip_key, rune::el);

impl Tooltip {
    /// Whether an open tooltip's [`Self::label`] sets `aria-description` on the trigger (`true` by default).
    pub fn describe_trigger(mut self, enabled: bool) -> Self {
        self.core.describe_trigger = enabled;
        self
    }

    impl_bool_handlers!(tx:
        on_trigger_hover => on_trigger_hover_handler;
        on_trigger_focus => on_trigger_focus_handler;
        on_content_hover => on_content_hover_handler;
    );

    /// Installs a pre-erased trigger focus-within [`BoolHandler`].
    pub fn on_trigger_focus_handler(mut self, handler: BoolHandler) -> Self {
        self.core.trigger_focus = Some(handler);
        self
    }

    /// Installs a pre-erased content hover [`BoolHandler`].
    pub fn on_content_hover_handler(mut self, handler: BoolHandler) -> Self {
        self.core.content_hover = Some(handler);
        self
    }
}

/// Headless anchored hover-card builder: pairs a trigger wrapped in `{key}-trigger` with a rich
/// floating preview surface keyed `{key}-card` (default `"group"` role unless overridden via
/// [`Self::role`]), floating placement, and hover / `Escape` hooks.
pub struct HoverCard {
    core: FloatingHintCore,
}

impl_hint_common!(HoverCard, None, false, hover_card_key, rune::col);

impl HoverCard {
    /// Accessible role for the open card surface (e.g. `"dialog"`, `"region"`, `"note"`). Blank
    /// values leave the default `"group"` role unchanged.
    pub fn role(mut self, role: &'static str) -> Self {
        self.core.role = (!role.trim().is_empty()).then_some(role);
        self
    }

    /// Accessible description (`aria-description`) for the open card surface.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.core.description = Some(description.into());
        self
    }

    impl_bool_handlers!(pair:
        on_hover, on_hover_tx => on_hover_handler;
        on_trigger_hover, on_trigger_hover_tx => on_trigger_hover_handler;
        on_trigger_focus, on_trigger_focus_tx => on_trigger_focus_handler;
    );

    /// Installs a pre-erased card hover [`BoolHandler`].
    pub fn on_hover_handler(mut self, handler: BoolHandler) -> Self {
        self.core.content_hover = Some(handler);
        self
    }

    /// Installs a pre-erased trigger focus-within [`BoolHandler`].
    pub fn on_trigger_focus_handler(mut self, handler: BoolHandler) -> Self {
        self.core.trigger_focus = Some(handler);
        self
    }
}

#[cfg(test)]
#[path = "tooltip_tests.rs"]
mod tests;
