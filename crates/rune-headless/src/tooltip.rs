//! Headless [`Tooltip`] and [`HoverCard`] behavioural primitives plus the deterministic
//! [`TooltipState`] show/hide delay state machine.
//!
//! Zero default visual chrome or design tokens, and zero wall-clock calls:
//! callers drive [`TooltipState::step`] with their own monotonic clock in seconds (`now: f64`).

use rune::machine::Effects;
use rune::{BoolHandler, El, Tx, TxHandler};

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
    format!("{key}-tooltip")
}

/// Standard hover card surface sub-element key: `{key}-card`.
pub fn hover_card_key(key: &str) -> String {
    format!("{key}-card")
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
        Self::new(DEFAULT_HOVER_CARD_OPEN_DELAY, DEFAULT_HOVER_CARD_CLOSE_DELAY)
            .skip_delay(0.0)
            .open_on_focus(false)
            .interactive(true)
            .dismiss_on_press(false)
    }

    /// Sets the open delay in seconds (non-finite or negative clamps to `0.0`).
    pub fn open_delay(mut self, secs: f64) -> Self {
        self.open_delay = sanitize_delay(secs);
        self
    }

    /// Sets the close delay in seconds (non-finite or negative clamps to `0.0`).
    pub fn close_delay(mut self, secs: f64) -> Self {
        self.close_delay = sanitize_delay(secs);
        self
    }

    /// Sets the warm-reopen skip window in seconds after a natural close (non-finite or negative
    /// clamps to `0.0`). Re-entering the trigger within this window opens immediately.
    pub fn skip_delay(mut self, secs: f64) -> Self {
        self.skip_delay = sanitize_delay(secs);
        self
    }

    /// Controls whether keyboard focus on the trigger opens the surface immediately.
    pub fn open_on_focus(mut self, enabled: bool) -> Self {
        self.open_on_focus = enabled;
        self
    }

    /// Controls whether hovering the floating surface cancels closing and keeps it open.
    pub fn interactive(mut self, enabled: bool) -> Self {
        self.interactive = enabled;
        self
    }

    /// Controls whether [`TooltipEvent::Press`] dismisses the surface immediately.
    pub fn dismiss_on_press(mut self, enabled: bool) -> Self {
        self.dismiss_on_press = enabled;
        self
    }

    /// Returns whether the floating surface should be mounted (`Open` or `Closing`).
    pub const fn is_open(&self) -> bool {
        matches!(self.phase, TooltipPhase::Open | TooltipPhase::Closing { .. })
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
            && self.last_closed.is_some_and(|t| now >= t && now - t <= self.skip_delay)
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
                if self.close_delay <= 0.0 {
                    self.phase = TooltipPhase::Closed;
                    self.last_closed = Some(now);
                    Effects::one(TooltipEffect::Closed)
                } else {
                    let due = now + self.close_delay;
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
                        if self.should_skip_open_delay(now) {
                            self.phase = TooltipPhase::Open;
                            Effects::one(TooltipEffect::Opened)
                        } else {
                            let due = now + self.open_delay;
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
                TooltipPhase::Opening { due } if now + TICK_EPS >= due => {
                    self.phase = TooltipPhase::Open;
                    Effects::one(TooltipEffect::Opened)
                }
                TooltipPhase::Closing { due } if now + TICK_EPS >= due => {
                    self.phase = TooltipPhase::Closed;
                    self.last_closed = Some(now);
                    Effects::one(TooltipEffect::Closed)
                }
                _ => Effects::none(),
            },
        }
    }
}

/// Headless anchored tooltip builder: wraps a trigger in `{key}-trigger` and, while `open` is
/// true, pushes the caller-supplied surface into `layer` keyed `{key}-tooltip` with
/// `role="tooltip"`, optional accessible label, trigger description / `aria-describedby` link,
/// floating placement, and optional hover/focus/Escape hooks.
pub struct Tooltip {
    key: String,
    trigger: Option<El>,
    content: Option<El>,
    open: bool,
    floating: FloatingPlacement,
    label: Option<String>,
    describe_trigger: bool,
    described_by: bool,
    trigger_hover: Option<BoolHandler>,
    trigger_focus: Option<BoolHandler>,
    content_hover: Option<BoolHandler>,
    escape: Option<TxHandler>,
}

impl Tooltip {
    /// Creates a headless tooltip keyed `key` (closed by default, `Bottom` placement, 4 pt gap,
    /// `describe_trigger = true`, `described_by = false`).
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            trigger: None,
            content: None,
            open: false,
            floating: FloatingPlacement::new(Placement::Bottom),
            label: None,
            describe_trigger: true,
            described_by: false,
            trigger_hover: None,
            trigger_focus: None,
            content_hover: None,
            escape: None,
        }
    }

    /// Sets the trigger element rendered in place.
    pub fn trigger(mut self, trigger: El) -> Self {
        self.trigger = Some(trigger);
        self
    }

    /// Sets the floating tooltip surface element mounted into `layer` while open.
    pub fn content(mut self, content: El) -> Self {
        self.content = Some(content);
        self
    }

    /// Sets the floating tooltip surface lazily, invoking `render` only when `open` is true.
    pub fn content_with(mut self, render: impl FnOnce() -> El) -> Self {
        if self.open {
            self.content = Some(render());
        }
        self
    }

    /// Controls whether the floating tooltip surface is mounted.
    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    /// Preferred placement relative to the trigger (preserves the configured gap).
    pub fn placement(mut self, placement: Placement) -> Self {
        let gap = self.floating.gap_points();
        self.floating = FloatingPlacement::new(placement).gap(gap);
        self
    }

    /// Distance in points between trigger and tooltip surface (default `4.0`).
    pub fn gap(mut self, gap: f32) -> Self {
        self.floating = self.floating.gap(gap);
        self
    }

    /// Full [`FloatingPlacement`] configuration.
    pub fn floating(mut self, floating: FloatingPlacement) -> Self {
        self.floating = floating;
        self
    }

    /// Accessible name (`aria-label`) on the tooltip surface; also applied as the trigger's
    /// accessible `description` while open when [`Self::describe_trigger`] is `true`.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Whether an open tooltip's [`Self::label`] sets `aria-description` on the trigger
    /// (`true` by default).
    pub fn describe_trigger(mut self, enabled: bool) -> Self {
        self.describe_trigger = enabled;
        self
    }

    /// Whether the trigger sets `aria-describedby` pointing to `{key}-tooltip` while open
    /// (`false` by default).
    pub fn described_by(mut self, enabled: bool) -> Self {
        self.described_by = enabled;
        self
    }

    /// Attaches [`El::on_hover_change`] to the trigger anchor wrapper (for driving
    /// [`TooltipState`]).
    pub fn on_trigger_hover<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.on_trigger_hover_handler(BoolHandler::new(f))
    }
    /// Installs a pre-erased trigger hover [`BoolHandler`].
    pub fn on_trigger_hover_handler(mut self, handler: BoolHandler) -> Self { self.trigger_hover = Some(handler); self }
    /// Attaches [`El::on_focus_within_change`] to the trigger anchor wrapper (for driving
    /// [`TooltipState`] on keyboard focus).
    pub fn on_trigger_focus<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.on_trigger_focus_handler(BoolHandler::new(f))
    }
    /// Installs a pre-erased trigger focus-within [`BoolHandler`].
    pub fn on_trigger_focus_handler(mut self, handler: BoolHandler) -> Self { self.trigger_focus = Some(handler); self }
    /// Attaches [`El::on_hover_change`] to the open tooltip surface (WCAG 1.4.13 hoverable
    /// tooltips).
    pub fn on_content_hover<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.on_content_hover_handler(BoolHandler::new(f))
    }
    /// Installs a pre-erased content hover [`BoolHandler`].
    pub fn on_content_hover_handler(mut self, handler: BoolHandler) -> Self { self.content_hover = Some(handler); self }
    /// Attaches [`El::on_escape`] to the open tooltip surface so `Escape` dismisses it.
    pub fn on_escape<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_escape_handler(TxHandler::new(f))
    }
    /// Installs a pre-erased `Escape` dismissal [`TxHandler`].
    pub fn on_escape_handler(mut self, handler: TxHandler) -> Self { self.escape = Some(handler); self }

    /// Returns the keyed trigger wrapper (`{key}-trigger`) and, when open, pushes the anchored
    /// tooltip surface (`{key}-tooltip`, `role="tooltip"`) into `layer`.
    pub fn build(self, layer: &mut Vec<El>) -> El {
        let anchor_key = trigger_key(&self.key);
        let tip_key = tooltip_key(&self.key);
        let open = self.open;
        let described = if open && self.describe_trigger { self.label.clone() } else { None };
        let link_describedby = open && self.described_by;

        let trigger = self.trigger.map(|mut t| {
            if let Some(desc) = described {
                t = t.description(desc);
            }
            if link_describedby {
                t = t.described_by(tip_key.clone());
            }
            t
        });
        let mut anchor = anchor_trigger(anchor_key.clone(), trigger);
        if let Some(hover) = self.trigger_hover {
            anchor = anchor.on_hover_change_handler(hover);
        }
        if let Some(focus) = self.trigger_focus {
            anchor = anchor.on_focus_within_change_handler(focus);
        }
        if !open {
            return anchor;
        }

        let mut surface = self.content.unwrap_or_else(rune::el).key(tip_key).role("tooltip");
        if let Some(label) = self.label {
            surface = surface.label(label);
        }
        if let Some(hover) = self.content_hover {
            surface = surface.on_hover_change_handler(hover);
        }
        if let Some(escape) = self.escape {
            surface = surface.on_escape_handler(escape);
        }
        layer.push(self.floating.apply(surface, &anchor_key));
        anchor
    }
}

/// Headless anchored hover-card builder: pairs a trigger wrapped in `{key}-trigger` with a rich
/// floating preview surface keyed `{key}-card` (default `"group"` role unless overridden via
/// [`Self::role`]), floating placement, and hover / `Escape` hooks.
pub struct HoverCard {
    key: String,
    trigger: Option<El>,
    content: Option<El>,
    open: bool,
    floating: FloatingPlacement,
    role: Option<&'static str>,
    label: Option<String>,
    description: Option<String>,
    described_by: bool,
    hover: Option<BoolHandler>,
    trigger_hover: Option<BoolHandler>,
    escape: Option<TxHandler>,
}

impl HoverCard {
    /// Creates a headless hover card keyed `key` (closed by default, `Bottom` placement, 4 pt
    /// gap, default `"group"` role).
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            trigger: None,
            content: None,
            open: false,
            floating: FloatingPlacement::new(Placement::Bottom),
            role: None,
            label: None,
            description: None,
            described_by: false,
            hover: None,
            trigger_hover: None,
            escape: None,
        }
    }

    /// Sets the trigger element rendered in place.
    pub fn trigger(mut self, trigger: El) -> Self {
        self.trigger = Some(trigger);
        self
    }

    /// Sets the floating preview card element mounted into `layer` while open.
    pub fn content(mut self, content: El) -> Self {
        self.content = Some(content);
        self
    }

    /// Sets the floating preview card lazily, invoking `render` only when `open` is true.
    pub fn content_with(mut self, render: impl FnOnce() -> El) -> Self {
        if self.open {
            self.content = Some(render());
        }
        self
    }

    /// Controls whether the floating card surface is mounted.
    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    /// Preferred placement relative to the trigger (preserves the configured gap).
    pub fn placement(mut self, placement: Placement) -> Self {
        let gap = self.floating.gap_points();
        self.floating = FloatingPlacement::new(placement).gap(gap);
        self
    }

    /// Distance in points between trigger and card surface (default `4.0`).
    pub fn gap(mut self, gap: f32) -> Self {
        self.floating = self.floating.gap(gap);
        self
    }

    /// Full [`FloatingPlacement`] configuration.
    pub fn floating(mut self, floating: FloatingPlacement) -> Self {
        self.floating = floating;
        self
    }

    /// Accessible role for the open card surface (e.g. `"dialog"`, `"region"`, `"note"`). Blank
    /// values leave the default `"group"` role unchanged.
    pub fn role(mut self, role: &'static str) -> Self {
        self.role = (!role.trim().is_empty()).then_some(role);
        self
    }

    /// Accessible name (`aria-label`) for the open card surface.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Accessible description (`aria-description`) for the open card surface.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Whether the trigger sets `aria-describedby` pointing to `{key}-card` while open (`false`
    /// by default).
    pub fn described_by(mut self, enabled: bool) -> Self {
        self.described_by = enabled;
        self
    }

    /// Called with `true` when the pointer enters the open card surface (descendants included)
    /// and `false` when it leaves.
    pub fn on_hover<S: 'static>(self, f: impl Fn(&mut S, bool) + 'static) -> Self {
        self.on_hover_handler(BoolHandler::new(move |s: &mut S, over, _| f(s, over)))
    }
    /// [`Self::on_hover`] receiving [`Tx`] for cancelling or scheduling close timers.
    pub fn on_hover_tx<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.on_hover_handler(BoolHandler::new(f))
    }
    /// Installs a pre-erased card hover [`BoolHandler`].
    pub fn on_hover_handler(mut self, handler: BoolHandler) -> Self { self.hover = Some(handler); self }
    /// Called with `true` when the pointer enters the trigger anchor and `false` when it leaves.
    pub fn on_trigger_hover<S: 'static>(self, f: impl Fn(&mut S, bool) + 'static) -> Self {
        self.on_trigger_hover_handler(BoolHandler::new(move |s: &mut S, over, _| f(s, over)))
    }
    /// [`Self::on_trigger_hover`] receiving [`Tx`].
    pub fn on_trigger_hover_tx<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.on_trigger_hover_handler(BoolHandler::new(f))
    }
    /// Installs a pre-erased trigger hover [`BoolHandler`].
    pub fn on_trigger_hover_handler(mut self, handler: BoolHandler) -> Self { self.trigger_hover = Some(handler); self }
    /// Attaches [`El::on_escape`] to the open card surface.
    pub fn on_escape<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_escape_handler(TxHandler::new(f))
    }
    /// Installs a pre-erased `Escape` dismissal [`TxHandler`].
    pub fn on_escape_handler(mut self, handler: TxHandler) -> Self { self.escape = Some(handler); self }

    /// Returns the keyed trigger wrapper (`{key}-trigger`) and, when open, pushes the anchored
    /// card surface (`{key}-card`) into `layer`.
    pub fn build(self, layer: &mut Vec<El>) -> El {
        let anchor_key = trigger_key(&self.key);
        let card_key = hover_card_key(&self.key);
        let link_describedby = self.open && self.described_by;
        let trigger = self.trigger.map(|t| {
            if link_describedby {
                t.described_by(card_key.clone())
            } else {
                t
            }
        });
        let mut anchor = anchor_trigger(anchor_key.clone(), trigger);
        if let Some(hover) = self.trigger_hover {
            anchor = anchor.on_hover_change_handler(hover);
        }
        if !self.open {
            return anchor;
        }

        let mut surface = self.content.unwrap_or_else(rune::col).key(card_key);
        if let Some(role) = self.role {
            surface = surface.role(role);
        }
        if let Some(label) = self.label {
            surface = surface.label(label);
        }
        if let Some(description) = self.description {
            surface = surface.description(description);
        }
        if let Some(hover) = self.hover {
            surface = surface.on_hover_change_handler(hover);
        }
        if let Some(escape) = self.escape {
            surface = surface.on_escape_handler(escape);
        }
        layer.push(self.floating.apply(surface, &anchor_key));
        anchor
    }
}

#[cfg(test)]
#[path = "tooltip_tests.rs"]
mod tests;
