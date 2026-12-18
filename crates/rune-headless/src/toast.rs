//! Headless [`Toast`], [`ToastRegion`], and [`ToastStack`] timer/stack/dismissal primitives.
//!
//! Mirrors Desktop's toast registry (`ui/src/feedback/toast/machine.ts`) and the Sonner toaster
//! under it (solid-sonner's `Toaster`, styled by `ui/src/feedback/toast/toast.css`):
//!
//! - **Registry:** a toast shown again while it's still in front updates in place and pulses
//!   rather than stacking a copy, and a buried copy moves to the front as a new toast.
//! - **Stack:** collapsed, the newest toast is in front and up to two more peek above it,
//!   [`PEEK`] higher and [`SHRINK`] smaller each, as tall as the front one, their contents hidden.
//!   The pointer over the stack expands it: each toast at its own height, [`GAP`] apart. It
//!   collapses as the pointer leaves, unless a press inside is still held (then as that press
//!   lets go outside), or when one toast is left.
//! - **Timers:** a toast that closes on its own counts its time only while the stack is
//!   collapsed, no press is held in it and the window shows, as Sonner pauses every toast while
//!   `expanded || interacting || isDocumentHidden` and resumes each with what it had left.
//!
//! Zero visual chrome or design tokens, and zero wall-clock calls.

use rune::machine::Effects;
use rune::{BoolHandler, El, LiveRegion, Tx, TxHandler, col};

use crate::nonblank;

const DEFAULT_ROLE: &str = "status";
const DEFAULT_REGION_KEY: &str = "toast-region";
const DEFAULT_REGION_LABEL: &str = "Notifications";

/// Points between two toasts of an expanded stack (Desktop's `Toast.Region` `gap={12}`).
pub const GAP: f32 = 12.0;
/// Points each toast behind the front one rises in a collapsed stack: Sonner's own
/// `--lift-amount * --toasts-before`, a gap each, which wins the cascade over `toast.css`'s
/// 9.5 px (measured in Desktop: `translateY(-12px) scale(0.95)` for the toast behind).
pub const PEEK: f32 = GAP;
/// How much smaller each toast behind the front one draws in a collapsed stack
/// (`--toasts-before * 0.05`).
pub const SHRINK: f32 = 0.05;
/// Toasts that show; those behind them are hidden (Sonner's `visibleToasts`).
pub const VISIBLE: usize = 3;
/// Seconds a toast moves and resizes over as the stack expands or collapses, on
/// `cubic-bezier(0.2, 0, 0, 1)` (`toast.css`: `transform 280ms`, `height 280ms`).
pub const MOVE_SECS: f32 = 0.28;
/// Seconds a toast's own opacity eases over, ease-out (`opacity 160ms ease-out`).
pub const FADE_SECS: f32 = 0.16;
/// Seconds a toast's contents fade over as it moves behind or out from behind the front one,
/// on CSS `ease` (Sonner's `[data-sonner-toast] > * { transition: opacity 400ms }`).
pub const CONTENT_FADE_SECS: f32 = 0.4;


/// The toasts, oldest first, and the stack's state. See the module docs.
#[derive(Clone, Debug)]
pub struct ToastStack<O> {
    issued: u64,
    entries: Vec<ToastEntry<O>>,
    stack: ToastStackState,
    page: ToastPage,
}

/// One toast: its id, the key that coalesces copies (its title, description, variant and
/// actions, say), what it shows and its timer.
#[derive(Clone, Debug, PartialEq)]
pub struct ToastEntry<O> {
    pub id: u64,
    pub key: String,
    pub options: O,
    pub timer: ToastTimer,
}

/// When a toast closes on its own. Times are the app's clock, in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ToastTimer {
    /// It stays until dismissed (`persistent`).
    Forever,
    /// It closes at `due`.
    Running { due: f64 },
    /// The stack is expanded or held, or the window is hidden: `left` seconds wait for the
    /// stack to collapse in a window that shows.
    Paused { left: f64 },
}

/// Whether the window the stack is in shows (Sonner's `isDocumentHidden`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToastPage {
    #[default]
    Shown,
    /// Minimised or otherwise off screen: no toast's time runs.
    Hidden,
}

/// Sonner's toaster: `expanded` and `interacting` as one state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToastStackState {
    /// Newest in front, the rest peeking behind it.
    #[default]
    Collapsed,
    /// The pointer is over the stack: every toast at its own height.
    Expanded,
    /// A press that began on the stack is held; `left` once the pointer has gone outside it.
    Held { left: bool },
}

impl ToastStackState {
    /// The toasts lay out one above the other.
    pub fn expanded(self) -> bool {
        self != ToastStackState::Collapsed
    }
}

/// Events accepted by [`ToastStack::step`].
#[derive(Clone, Debug, PartialEq)]
pub enum ToastEvent<O> {
    /// A toast shows (`toast.shown`): `secs` until it closes on its own, or `None` to stay.
    Shown { key: String, options: O, secs: Option<f64>, now: f64 },
    /// One toast closed (its close button, an action, the app), or every toast (`None`).
    Dismissed { id: Option<u64>, now: f64 },
    /// The pointer came onto the stack or moved over it (`mouseenter`, `mousemove`).
    PointerOver { now: f64 },
    /// The pointer left the stack (`mouseleave`).
    PointerLeft { now: f64 },
    /// A press began on the stack (`pointerdown`).
    Pressed { now: f64 },
    /// That press let go (`pointerup`, and the `mouseleave` a release outside brings).
    Released { now: f64 },
    /// The stack's hotkey expands it (Sonner's default Alt+T).
    Hotkey { now: f64 },
    /// Escape with focus in the stack collapses it.
    Escape { now: f64 },
    /// The clock reached a timer: toasts whose time is up close.
    Tick { now: f64 },
    /// The window went off screen or came back (`visibilitychange`).
    Page { page: ToastPage, now: f64 },
}

/// Side effects emitted by [`ToastStack::step`].
#[derive(Debug, PartialEq)]
pub enum ToastEffect {
    /// The toast in front was shown again: pulse it.
    Pulse(u64),
    /// This toast's time ran out and it closed (`onAutoClose`).
    Closed(u64),
    /// Wake at this clock time, when the next timer is due.
    WakeAt(f64),
}

/// Where a toast sits in its stack, from the front toast's place at the stack's foot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToastPlacement {
    /// Points above the front toast's bottom edge to this toast's bottom edge.
    pub lift: f32,
    /// Its scale about its top centre.
    pub scale: f32,
    /// Its height: its own, or the front toast's while it's behind it collapsed.
    pub height: f32,
    /// Its contents show (not behind the front one in a collapsed stack).
    pub content: bool,
    /// It shows at all (one of the first [`VISIBLE`]).
    pub visible: bool,
    /// Its order from the front: 0 for the newest.
    pub index: usize,
}

impl<O> Default for ToastStack<O> {
    fn default() -> Self {
        Self {
            issued: 0,
            entries: Vec::new(),
            stack: ToastStackState::Collapsed,
            page: ToastPage::Shown,
        }
    }
}

impl<O> ToastStack<O> {
    /// Oldest first; the last is in front.
    pub fn entries(&self) -> &[ToastEntry<O>] {
        &self.entries
    }

    /// Mutable access to stored entries (oldest first; the last is in front).
    pub fn entries_mut(&mut self) -> &mut [ToastEntry<O>] {
        &mut self.entries
    }

    /// The toast in front.
    pub fn front(&self) -> Option<&ToastEntry<O>> {
        self.entries.last()
    }

    /// Current expand/hold state of the stack.
    pub fn stack(&self) -> ToastStackState {
        self.stack
    }

    /// The timer that comes due first.
    pub fn next_due(&self) -> Option<f64> {
        self.entries
            .iter()
            .filter_map(|e| match e.timer {
                ToastTimer::Running { due } if due.is_finite() => Some(due),
                _ => None,
            })
            .reduce(f64::min)
    }

    /// Where toast `id` sits, given each toast's own height by id (`height`).
    pub fn place(&self, id: u64, height: impl Fn(u64) -> f32) -> Option<ToastPlacement> {
        let at = self.entries.iter().position(|e| e.id == id)?;
        let index = self.entries.len() - 1 - at;
        let visible = index < VISIBLE;
        let measure = |entry_id| {
            let h = height(entry_id);
            if h.is_finite() { h.max(0.0) } else { 0.0 }
        };
        let own = measure(id);
        if self.stack.expanded() {
            // Sonner's `--offset`: the heights of the toasts in front, and a gap after each.
            let lift = self.entries[at + 1..]
                .iter()
                .map(|e| f64::from(measure(e.id)) + f64::from(GAP))
                .sum::<f64>()
                .clamp(0.0, f64::from(f32::MAX)) as f32;
            return Some(ToastPlacement { lift, scale: 1.0, height: own, content: true, visible, index });
        }
        if index == 0 {
            return Some(ToastPlacement { lift: 0.0, scale: 1.0, height: own, content: true, visible, index });
        }
        let front = self.front().map_or(own, |f| measure(f.id));
        let k = index as f32;
        Some(ToastPlacement {
            lift: k * PEEK,
            scale: (1.0 - k * SHRINK).clamp(0.05, 1.0),
            height: front,
            content: false,
            visible,
            index,
        })
    }

    /// Whether the window shows.
    pub fn page(&self) -> ToastPage {
        self.page
    }

    /// No toast's time runs: the stack is expanded or held, or the window is hidden.
    fn paused(&self) -> bool {
        self.stack.expanded() || self.page == ToastPage::Hidden
    }

    /// Advances the stack by one [`ToastEvent`] and returns any pulse/close/wake effects.
    pub fn step(&mut self, event: ToastEvent<O>) -> Effects<ToastEffect> {
        let before = self.entries.len();
        let now = match &event {
            ToastEvent::Shown { now, .. }
            | ToastEvent::Dismissed { now, .. }
            | ToastEvent::PointerOver { now }
            | ToastEvent::PointerLeft { now }
            | ToastEvent::Pressed { now }
            | ToastEvent::Released { now }
            | ToastEvent::Hotkey { now }
            | ToastEvent::Escape { now }
            | ToastEvent::Tick { now }
            | ToastEvent::Page { now, .. } => *now,
        };
        // Reconcile any timer left out of sync with `paused()` by an earlier non-finite clock.
        self.retime(now);
        let mut effects = match event {
            ToastEvent::Dismissed { id, .. } => {
                match id {
                    Some(id) => self.entries.retain(|e| e.id != id),
                    None => self.entries.clear(),
                }
                Effects::none()
            }
            ToastEvent::Shown { key, options, secs, .. } => self.shown(key, options, secs, now),
            ToastEvent::PointerOver { .. } => {
                self.stack = match self.stack {
                    ToastStackState::Held { .. } => ToastStackState::Held { left: false },
                    _ => ToastStackState::Expanded,
                };
                Effects::none()
            }
            ToastEvent::PointerLeft { .. } => {
                self.stack = match self.stack {
                    ToastStackState::Held { .. } => ToastStackState::Held { left: true },
                    _ => ToastStackState::Collapsed,
                };
                Effects::none()
            }
            ToastEvent::Pressed { .. } => {
                self.stack = ToastStackState::Held { left: false };
                Effects::none()
            }
            ToastEvent::Released { .. } => {
                self.stack = match self.stack {
                    ToastStackState::Held { left: false } => ToastStackState::Expanded,
                    ToastStackState::Held { left: true } => ToastStackState::Collapsed,
                    other => other,
                };
                Effects::none()
            }
            ToastEvent::Hotkey { .. } => {
                if self.stack == ToastStackState::Collapsed {
                    self.stack = ToastStackState::Expanded;
                }
                Effects::none()
            }
            ToastEvent::Escape { .. } => {
                if self.stack == ToastStackState::Expanded {
                    self.stack = ToastStackState::Collapsed;
                }
                Effects::none()
            }
            ToastEvent::Tick { .. } => {
                let mut closed = Effects::none();
                self.entries.retain_mut(|e| {
                    let ToastTimer::Running { due } = e.timer else {
                        return true;
                    };
                    if !due.is_finite() {
                        e.timer = ToastTimer::Forever;
                        return true;
                    }
                    if now.is_finite() && now + 1e-3 >= due {
                        closed.push(ToastEffect::Closed(e.id));
                        return false;
                    }
                    true
                });
                closed
            }
            ToastEvent::Page { page, .. } => {
                self.page = page;
                Effects::none()
            }
        };
        // One toast left collapses the stack (Sonner's `toasts.length <= 1` effect); a held
        // press keeps it until it lets go.
        if self.entries.len() <= 1 && self.entries.len() != before && self.stack == ToastStackState::Expanded {
            self.stack = ToastStackState::Collapsed;
        }
        self.retime(now);
        if let Some(due) = self.next_due() {
            effects.push(ToastEffect::WakeAt(due));
        }
        effects
    }

    fn shown(&mut self, key: String, options: O, secs: Option<f64>, now: f64) -> Effects<ToastEffect> {
        let timer = match secs {
            Some(s) if s.is_finite() => {
                let left = s.max(0.0);
                if self.paused() || !now.is_finite() {
                    ToastTimer::Paused { left }
                } else {
                    let due = now + left;
                    if due.is_finite() { ToastTimer::Running { due } } else { ToastTimer::Forever }
                }
            }
            _ => ToastTimer::Forever,
        };
        if let Some(front) = self.entries.last_mut().filter(|e| e.key == key) {
            front.options = options;
            front.timer = timer;
            return Effects::one(ToastEffect::Pulse(front.id));
        }
        self.entries.retain(|e| e.key != key);
        self.issued += 1;
        self.entries.push(ToastEntry { id: self.issued, key, options, timer });
        Effects::none()
    }

    /// Reconciles every timer with [`Self::paused`]: pauses `Running` timers while the stack is
    /// expanded, held, or hidden, and resumes `Paused` timers with what they had left once none
    /// of those hold.
    fn retime(&mut self, now: f64) {
        if !now.is_finite() {
            return;
        }
        if self.paused() {
            for e in &mut self.entries {
                if let ToastTimer::Running { due } = e.timer {
                    e.timer = if due.is_finite() {
                        let left = (due - now).max(0.0);
                        if left.is_finite() {
                            ToastTimer::Paused { left }
                        } else {
                            ToastTimer::Forever
                        }
                    } else {
                        ToastTimer::Forever
                    };
                }
            }
        } else {
            for e in &mut self.entries {
                if let ToastTimer::Paused { left } = e.timer {
                    e.timer = if left.is_finite() {
                        let due = now + left.max(0.0);
                        if due.is_finite() {
                            ToastTimer::Running { due }
                        } else {
                            ToastTimer::Forever
                        }
                    } else {
                        ToastTimer::Forever
                    };
                }
            }
        }
    }
}

/// Headless live-region toast builder: attaches `key`, `role` (`"status"` polite by default, or
/// `"alert"` assertive), optional [`LiveRegion`] override, accessible naming/description, hover
/// and focus-within timer-pause hooks, and optional `Escape` dismissal to a caller-supplied
/// [`El`].
pub struct Toast {
    key: String,
    content: Option<El>,
    role: &'static str,
    live: Option<LiveRegion>,
    label: Option<String>,
    description: Option<String>,
    labelled_by: Option<String>,
    described_by: Option<String>,
    hover: Option<BoolHandler>,
    focus_within: Option<BoolHandler>,
    escape: Option<TxHandler>,
}

impl Toast {
    /// Creates a headless toast keyed `key` with default polite `role="status"`.
    #[inline]
    pub fn new(key: impl Into<String>) -> Self {
        Self::new_inner(key.into())
    }

    fn new_inner(key: String) -> Self {
        Self {
            key,
            content: None,
            role: DEFAULT_ROLE,
            live: None,
            label: None,
            description: None,
            labelled_by: None,
            described_by: None,
            hover: None,
            focus_within: None,
            escape: None,
        }
    }

    /// Creates a headless alert toast keyed `key` with assertive `role="alert"`.
    pub fn alert(key: impl Into<String>) -> Self {
        Self::new(key).role("alert")
    }

    /// Supplies the custom toast root element.
    pub fn content(mut self, content: El) -> Self {
        self.content = Some(content);
        self
    }

    /// Accessible role for the toast (`"status"` by default; pass `"alert"` for errors/failures).
    /// Blank values are ignored.
    pub fn role(mut self, role: &'static str) -> Self {
        if !role.trim().is_empty() {
            self.role = role;
        }
        self
    }

    /// Overrides the live-region politeness ([`El::live_region`]). When unset, politeness follows
    /// [`Self::role`] (`Polite` for `"status"`, `Assertive` for `"alert"`).
    pub fn live_region(mut self, live: LiveRegion) -> Self {
        self.live = Some(live);
        self
    }

    /// Accessible name (`aria-label`) on the toast.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = nonblank(label);
        self
    }

    /// Accessible description (`aria-description`) on the toast (blank values leave it unset so
    /// [`Self::described_by`] can take effect).
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = nonblank(description);
        self
    }

    /// Key of the element whose text names the toast (`aria-labelledby`).
    pub fn labelled_by(mut self, key: impl Into<String>) -> Self {
        self.labelled_by = nonblank(key);
        self
    }

    /// Key of the element whose text describes the toast (`aria-describedby`).
    pub fn described_by(mut self, key: impl Into<String>) -> Self {
        self.described_by = nonblank(key);
        self
    }

    /// Called with `true` when the pointer enters the toast (descendants included) and `false`
    /// when it leaves, for pausing auto-dismiss timers on hover.
    pub fn on_hover_change<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.on_hover_change_handler(BoolHandler::new(f))
    }

    /// State-independent variant of [`Self::on_hover_change`].
    pub fn on_hover_change_any(self, f: impl Fn(bool, &mut Tx) + 'static) -> Self {
        self.on_hover_change_handler(BoolHandler::any(f))
    }

    /// Installs a pre-erased [`BoolHandler`] for hover changes.
    pub fn on_hover_change_handler(mut self, handler: BoolHandler) -> Self {
        self.hover = Some(handler);
        self
    }

    /// Called with `true` when focus enters any focusable descendant of the toast and `false`
    /// when focus leaves the toast subtree.
    pub fn on_focus_within_change<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.on_focus_within_change_handler(BoolHandler::new(f))
    }

    /// State-independent variant of [`Self::on_focus_within_change`].
    pub fn on_focus_within_change_any(self, f: impl Fn(bool, &mut Tx) + 'static) -> Self {
        self.on_focus_within_change_handler(BoolHandler::any(f))
    }

    /// Installs a pre-erased [`BoolHandler`] for focus-within changes.
    pub fn on_focus_within_change_handler(mut self, handler: BoolHandler) -> Self {
        self.focus_within = Some(handler);
        self
    }

    /// Attaches [`El::on_escape`] to the toast surface.
    pub fn on_escape<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_escape_handler(TxHandler::new(f))
    }

    /// Installs a pre-erased [`TxHandler`] for `Escape` dismissal.
    pub fn on_escape_handler(mut self, handler: TxHandler) -> Self {
        self.escape = Some(handler);
        self
    }

    /// Builds the configured live-region toast element.
    pub fn build(self) -> El {
        let mut root = self.content.unwrap_or_else(col).key(self.key).role(self.role);
        if let Some(label) = self.label {
            root = root.label(label);
        }
        if let Some(description) = self.description {
            root = root.description(description);
        }
        if let Some(labelled_by) = self.labelled_by {
            root = root.labelled_by(labelled_by);
        }
        if let Some(described_by) = self.described_by {
            root = root.described_by(described_by);
        }
        if let Some(live) = self.live {
            root = root.live_region(live);
        }
        if let Some(hover) = self.hover {
            root = root.on_hover_change_handler(hover);
        }
        if let Some(focus_within) = self.focus_within {
            root = root.on_focus_within_change_handler(focus_within);
        }
        if let Some(escape) = self.escape {
            root = root.on_escape_handler(escape);
        }
        root
    }
}

/// Headless toast landmark region (`role="region"`, default key `"toast-region"`, default label
/// `"Notifications"`). Mount it at the window root with [`crate::root`].
pub struct ToastRegion {
    key: String,
    label: String,
    toasts: Vec<El>,
    pin: [Option<f32>; 4],
    gap: f32,
    hover: Option<BoolHandler>,
    focus_within: Option<BoolHandler>,
}

impl ToastRegion {
    /// Creates an empty toast region (`key="toast-region"`, `label="Notifications"`, unpinned
    /// until [`Self::pin`] is called, `gap = GAP`).
    pub fn new() -> Self {
        Self {
            key: DEFAULT_REGION_KEY.to_owned(),
            label: DEFAULT_REGION_LABEL.to_owned(),
            toasts: Vec::new(),
            pin: [None; 4],
            gap: GAP,
            hover: None,
            focus_within: None,
        }
    }

    /// Overrides the region element key (blank values are ignored).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        if let Some(k) = nonblank(key) {
            self.key = k;
        }
        self
    }

    /// Overrides the region's accessible name (`"Notifications"` by default; blank values are
    /// ignored).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        if let Some(l) = nonblank(label) {
            self.label = l;
        }
        self
    }

    /// Appends one toast element to the region.
    pub fn toast(mut self, toast: El) -> Self {
        self.toasts.push(toast);
        self
    }

    /// Appends multiple toast elements to the region.
    pub fn toasts(mut self, toasts: impl IntoIterator<Item = El>) -> Self {
        self.toasts.extend(toasts);
        self
    }

    /// Pins the region to the given edges of the root container, matching [`El::pin`]. Non-finite
    /// edge values are treated as `None`.
    pub fn pin(
        mut self,
        left: Option<f32>,
        top: Option<f32>,
        right: Option<f32>,
        bottom: Option<f32>,
    ) -> Self {
        let finite = |v: Option<f32>| v.filter(|x| x.is_finite());
        self.pin = [finite(left), finite(top), finite(right), finite(bottom)];
        self
    }

    /// Spacing in points between stacked toasts (default [`GAP`]). Non-finite values are ignored
    /// and negative values clamp to `0.0`.
    pub fn gap(mut self, gap: f32) -> Self {
        if gap.is_finite() {
            self.gap = gap.max(0.0);
        }
        self
    }

    /// Attaches [`El::on_hover_change`] to the region (for driving [`ToastStack`]
    /// `PointerOver`/`PointerLeft`).
    pub fn on_hover_change<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.on_hover_change_handler(BoolHandler::new(f))
    }

    /// State-independent variant of [`Self::on_hover_change`].
    pub fn on_hover_change_any(self, f: impl Fn(bool, &mut Tx) + 'static) -> Self {
        self.on_hover_change_handler(BoolHandler::any(f))
    }

    /// Installs a pre-erased [`BoolHandler`] for region hover changes.
    pub fn on_hover_change_handler(mut self, handler: BoolHandler) -> Self {
        self.hover = Some(handler);
        self
    }

    /// Attaches [`El::on_focus_within_change`] to the region.
    pub fn on_focus_within_change<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.on_focus_within_change_handler(BoolHandler::new(f))
    }

    /// State-independent variant of [`Self::on_focus_within_change`].
    pub fn on_focus_within_change_any(self, f: impl Fn(bool, &mut Tx) + 'static) -> Self {
        self.on_focus_within_change_handler(BoolHandler::any(f))
    }

    /// Installs a pre-erased [`BoolHandler`] for region focus-within changes.
    pub fn on_focus_within_change_handler(mut self, handler: BoolHandler) -> Self {
        self.focus_within = Some(handler);
        self
    }

    /// Builds the configured toast landmark region.
    pub fn build(self) -> El {
        let [left, top, right, bottom] = self.pin;
        let mut region = col()
            .key(self.key)
            .role("region")
            .label(self.label)
            .pin(left, top, right, bottom)
            .gap(self.gap)
            .children(self.toasts);
        if let Some(hover) = self.hover {
            region = region.on_hover_change_handler(hover);
        }
        if let Some(focus_within) = self.focus_within {
            region = region.on_focus_within_change_handler(focus_within);
        }
        region
    }
}

impl Default for ToastRegion {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "toast_tests.rs"]
mod tests;
