//! Window title, latched macOS properties, and content-fit state machines owned by [`super::HostState`].

/// The window's title: `AppSpec`'s until a handler sets another, and whether the window has
/// yet to show the last one set.
#[derive(Debug, Default)]
#[doc(hidden)] pub enum Title {
    /// No title yet: the window hasn't taken `AppSpec`'s.
    #[default]
    Unset,
    /// The title the window shows.
    Shown(String),
    /// A title set since the window last showed one.
    Pending(String),
}

/// What moves the title on.
#[derive(Debug)]
enum TitleEvent {
    /// The window opens with `AppSpec`'s title.
    Start(String),
    /// A handler set `title`.
    Set(String),
    /// The window showed the title it was given.
    Shown,
}

impl Title {
    /// The title the window opens with, before any handler sets one.
    #[doc(hidden)] pub fn start(&mut self, title: &str) {
        *self = std::mem::take(self).step(TitleEvent::Start(title.to_owned())).0;
    }

    #[doc(hidden)] pub fn set(&mut self, title: String) {
        *self = std::mem::take(self).step(TitleEvent::Set(title)).0;
    }

    #[doc(hidden)] pub fn current(&self) -> Option<&str> {
        match self {
            Title::Unset => None,
            Title::Shown(title) | Title::Pending(title) => Some(title),
        }
    }

    /// A title set since the window last took one, for the window to show.
    #[doc(hidden)] pub fn take_change(&mut self) -> Option<&str> {
        let (title, showed) = std::mem::take(self).step(TitleEvent::Shown);
        *self = title;
        showed.then(|| self.current()).flatten()
    }

    /// The title after `event`, and whether the window shows something new.
    fn step(self, event: TitleEvent) -> (Title, bool) {
        match (self, event) {
            (Title::Unset, TitleEvent::Start(title)) => (Title::Shown(title), false),
            (title, TitleEvent::Start(_)) => (title, false),
            (title, TitleEvent::Set(next)) if title.current() == Some(next.as_str()) => (title, false),
            (_, TitleEvent::Set(title)) => (Title::Pending(title), false),
            (Title::Pending(title), TitleEvent::Shown) => (Title::Shown(title), true),
            (title, TitleEvent::Shown) => (title, false),
        }
    }
}

/// A latched host-window property seeded from creation options and updated by `Tx`.
/// Deduplicates repeated sets to the currently applied value, cancels a pending change if a
/// later `Tx` reverts back to the applied value before the host takes it, and retains the
/// latest value across native window recreation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Latched<T> {
    #[default]
    Unset,
    /// Value already applied to the native window (or seeded at creation).
    Applied(T),
    /// Value updated via `Tx` that differs from `applied` and awaits `Host::shell`.
    Pending { applied: Option<T>, next: T },
}

enum LatchedEvent<T> {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Seed(T),
    Set(T),
    TakeChange,
    MarkApplied,
}

impl<T: PartialEq> Latched<T> {
    /// Seeds the initial creation-time value before any `Tx` update runs.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn seed(&mut self, value: T) {
        *self = std::mem::take(self).step(LatchedEvent::Seed(value)).0;
    }

    /// Latches a new requested value from `Tx`.
    #[doc(hidden)] pub fn set(&mut self, value: T) {
        *self = std::mem::take(self).step(LatchedEvent::Set(value)).0;
    }

    /// Returns the latest value (applied or pending) for native creation/recreation.
    #[doc(hidden)] pub fn current(&self) -> Option<&T> {
        match self {
            Latched::Unset => None,
            Latched::Applied(v) | Latched::Pending { next: v, .. } => Some(v),
        }
    }

    /// Marks the current value as already applied to a freshly created native window.
    #[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn mark_applied(&mut self) {
        *self = std::mem::take(self).step(LatchedEvent::MarkApplied).0;
    }

    /// Takes a pending change for the host to apply, transitioning it to `Applied`.
    #[doc(hidden)] pub fn take_change(&mut self) -> Option<&T> {
        let (next, changed) = std::mem::take(self).step(LatchedEvent::TakeChange);
        *self = next;
        if !changed { return None; }
        match &*self {
            Latched::Applied(v) => Some(v),
            _ => None,
        }
    }

    fn step(self, event: LatchedEvent<T>) -> (Self, bool) {
        match (self, event) {
            (Latched::Unset, LatchedEvent::Seed(v)) => (Latched::Applied(v), false),
            (state, LatchedEvent::Seed(_)) => (state, false),
            (Latched::Unset, LatchedEvent::Set(v)) => (Latched::Pending { applied: None, next: v }, false),
            (Latched::Applied(a), LatchedEvent::Set(v)) if a == v => (Latched::Applied(a), false),
            (Latched::Applied(a), LatchedEvent::Set(v)) => (Latched::Pending { applied: Some(a), next: v }, false),
            (Latched::Pending { applied: Some(a), .. }, LatchedEvent::Set(v)) if a == v => (Latched::Applied(a), false),
            (Latched::Pending { applied, .. }, LatchedEvent::Set(v)) => (Latched::Pending { applied, next: v }, false),
            (Latched::Pending { next, .. }, LatchedEvent::TakeChange) => (Latched::Applied(next), true),
            (state, LatchedEvent::TakeChange) => (state, false),
            (Latched::Pending { next, .. }, LatchedEvent::MarkApplied) => (Latched::Applied(next), false),
            (state, LatchedEvent::MarkApplied) => (state, false),
        }
    }
}

/// A window that fits its content (`App::fit_content_height`): the height it last asked the
/// window for, and the frame its move starts with.
#[derive(Debug, Default)]
#[doc(hidden)] pub struct FitWindow {
    /// None until it asks, and again once someone else resizes the window.
    asked: Option<f32>,
    #[doc(hidden)] pub hold: FitHold,
    /// When `App::fit_content_height` is paired with `App::centered`, the first content-fit commit
    /// carries `center: true` so the fitted height lands centred instead of keeping the pre-fit top.
    center_on_first_fit: bool,
}

/// A fitting window at rest asked to move. The window can't move until the next frame, so the
/// frame that asked shows the commit's motion at its start, and the host starts the window's
/// own move from that frame: both then start moving on the same frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum FitHold {
    #[default]
    None,
    /// A commit asked; the frame's motion step holds.
    Asked,
    /// The last frame held, for the host to start the window's move from.
    Held,
}

impl FitWindow {
    /// Whether the window should be asked for `height`: it isn't already asked for it, nor
    /// (asked for nothing since it was last resized) already `current` tall.
    #[doc(hidden)] pub fn ask(&mut self, height: f32, current: f32) -> bool {
        if self.asked.unwrap_or(current) == height { return false; }
        self.asked = Some(height);
        true
    }

    /// The window was resized to `height` from outside: forgets what it asked, so the next
    /// commit asks for the content's height again. True when that differs from what it asked
    /// (or, never asked, from `current`).
    #[doc(hidden)] pub fn resized(&mut self, height: f32, current: f32) -> bool {
        if (self.asked.unwrap_or(current) - height).abs() <= 0.5 { return false; }
        self.asked = None;
        true
    }

    /// The frame steps its motion: whether a commit asked it to hold.
    #[doc(hidden)] pub fn frame_holds(&mut self) -> bool {
        self.hold = if self.hold == FitHold::Asked { FitHold::Held } else { FitHold::None };
        self.hold == FitHold::Held
    }

    /// Whether the last frame held its motion for the window, for the host starting the
    /// window's move. The hold ends with it.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_held(&mut self) -> bool {
        std::mem::take(&mut self.hold) == FitHold::Held
    }

    /// Arms or clears one-shot centring on the first content-fit commit after native creation.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn set_center_on_first_fit(&mut self, on: bool) {
        self.center_on_first_fit = on;
    }

    /// Consumes the pending first-fit centring flag so at most one initial fit commit centres the
    /// window and later content-height changes honour `ResizeAnchor`.
    #[doc(hidden)] pub fn take_center_on_first_fit(&mut self) -> bool {
        std::mem::take(&mut self.center_on_first_fit)
    }
}
