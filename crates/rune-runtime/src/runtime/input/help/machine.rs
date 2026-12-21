//! Tooltip lifecycle state machine (`Tip`, `Over`, `Event`, `Effect`, `step`).
use crate::machine::Effects;
use crate::runtime::types::NodePath;

/// A help element, or one link, inline icon, or `text_help` range of its text, by path.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct Target {
    #[doc(hidden)] pub path: NodePath,
    /// A link's index, an inline icon's (`ICON_HELP + pill`), or a text help range's (`TEXT_HELP + idx`).
    #[doc(hidden)] pub link: Option<usize>,
}

/// Borrowed counterpart of [`Target`] for zero-allocation tooltip change detection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct TargetRef<'a> {
    #[doc(hidden)] pub path: &'a NodePath,
    #[doc(hidden)] pub link: Option<usize>,
}

impl TargetRef<'_> {
    #[inline]
    #[doc(hidden)] pub fn from_target(target: &Target) -> TargetRef<'_> {
        TargetRef { path: &target.path, link: target.link }
    }

    #[inline]
    #[doc(hidden)] pub fn into_owned(self) -> Target {
        Target { path: self.path.clone(), link: self.link }
    }
}

impl Target {
    #[inline]
    #[doc(hidden)] pub fn matches(&self, other: TargetRef<'_>) -> bool {
        self.link == other.link && self.path == *other.path
    }
}

/// How far (window points) the pointer may wander while resting on a help element before the
/// tooltip wait timer starts over: absorbs sensor micro-jitter without missing slow drift.
#[doc(hidden)] pub const REST_SLOP: f32 = 2.0;

#[inline]
#[doc(hidden)] pub fn moved_past_rest(from: (f32, f32), to: (f32, f32)) -> bool {
    (to.0 - from.0).hypot(to.1 - from.1) > REST_SLOP
}

/// Where the tooltip is in its life. Times are clock seconds.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum Tip {
    /// No help element under the pointer, or a tooltip hid more than the skip delay ago.
    #[default]
    Idle,
    /// A tooltip hid as the pointer left its element: until `until`, the next one opens at once.
    Warm { until: f64 },
    /// The pointer has rested on `target` near `at` (window points) since this clock time,
    /// waiting `open` seconds.
    Waiting { target: Target, since: f64, open: f64, at: (f32, f32) },
    /// `target`'s tooltip shows, fading in from `since`.
    Open { target: Target, since: f64 },
    /// A press, a scroll or key, or a popup over `target` hid its tooltip until the
    /// pointer leaves it.
    Suppressed { target: Target },
}

impl Tip {
    #[doc(hidden)] pub fn target(&self) -> Option<&Target> {
        match self {
            Tip::Waiting { target, .. } | Tip::Open { target, .. } | Tip::Suppressed { target } => Some(target),
            Tip::Idle | Tip::Warm { .. } => None,
        }
    }
}

/// What the pointer is over as a frame draws.
#[derive(Debug, PartialEq)]
#[doc(hidden)] pub enum Over {
    /// No pointer in the window: it left, or a menu took it.
    Away,
    /// No help element.
    Nothing,
    /// A reachable help element under the pointer at this window point.
    Help(Target, (f32, f32)),
    /// A help element, under a popup or modal that the pointer can't reach it through.
    Covered(Target),
    /// The help element the keyboard focused, with the pointer on no other (`HelpLook::on_focus`).
    Focused(Target),
    /// A help element held open (`El::help_open`), whatever the pointer does.
    Forced(Target),
}

impl Over {
    #[inline]
    #[doc(hidden)] pub fn target(&self) -> Option<&Target> {
        match self {
            Over::Help(t, _) | Over::Covered(t) | Over::Focused(t) | Over::Forced(t) => Some(t),
            Over::Away | Over::Nothing => None,
        }
    }
}

/// Borrowed counterpart of [`Over`] for zero-allocation tooltip change detection in `help_changes`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum OverRef<'a> {
    Away,
    Nothing,
    Help(TargetRef<'a>, (f32, f32)),
    Covered(TargetRef<'a>),
    Focused(TargetRef<'a>),
    Forced(TargetRef<'a>),
}

impl OverRef<'_> {
    #[inline]
    #[doc(hidden)] pub fn into_owned(self) -> Over {
        match self {
            OverRef::Away => Over::Away,
            OverRef::Nothing => Over::Nothing,
            OverRef::Help(target, pos) => Over::Help(target.into_owned(), pos),
            OverRef::Covered(target) => Over::Covered(target.into_owned()),
            OverRef::Focused(target) => Over::Focused(target.into_owned()),
            OverRef::Forced(target) => Over::Forced(target.into_owned()),
        }
    }
}

#[derive(Debug, PartialEq)]
#[doc(hidden)] pub enum Event {
    Frame { over: Over, now: f64 },
    /// A press, a scroll or a key, with the help target currently under the pointer or focus.
    Dismiss(Option<Target>),
}

#[derive(Debug, PartialEq)]
#[doc(hidden)] pub enum Effect {
    /// Wake at this clock time, when a wait ends.
    WakeAt(f64),
    /// The open tooltip closed: fade it out.
    FadeOut,
}

/// The look's open and skip delays, in seconds.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct Delays {
    #[doc(hidden)] pub open: f64,
    #[doc(hidden)] pub skip: f64,
}

#[doc(hidden)] pub fn step(tip: &mut Tip, event: Event, delays: Delays) -> Effects<Effect> {
    let (over, now) = match event {
        Event::Dismiss(at) => return suppress_at(tip, at),
        Event::Frame { over, now } => (over, now),
    };
    let effects = match over {
        // A menu the element opened took the pointer: the tooltip stays hidden over it after.
        Over::Away if matches!(tip, Tip::Suppressed { .. }) => Effects::none(),
        Over::Forced(at) if matches!(tip, Tip::Open { target, .. } if *target == at) => Effects::none(),
        Over::Forced(at) => open_now(tip, at, now),
        Over::Focused(at) if tip.target() == Some(&at) => Effects::none(),
        Over::Focused(at) => open_now(tip, at, now),
        Over::Covered(at) if tip.target() == Some(&at) => suppress(tip),
        Over::Help(at, pos) if tip.target() == Some(&at) => match tip {
            Tip::Waiting { since, open, at: wait_at, .. } if moved_past_rest(*wait_at, pos) => {
                *since = now;
                *open = delays.open;
                *wait_at = pos;
                let due = now + delays.open;
                if now + 1e-6 < due { Effects::one(Effect::WakeAt(due)) } else { Effects::none() }
            }
            Tip::Waiting { since, open, .. } if open.to_bits() != delays.open.to_bits() => {
                *open = delays.open;
                let due = *since + delays.open;
                if now + 1e-6 < due { Effects::one(Effect::WakeAt(due)) } else { Effects::none() }
            }
            _ => Effects::none(),
        },
        Over::Help(at, pos) => leave(tip, Some((at, pos)), now, delays),
        Over::Away | Over::Nothing | Over::Covered(_) => leave(tip, None, now, delays),
    };
    match std::mem::take(tip) {
        Tip::Warm { until } if now > until => {}
        // The wait is over (or there was none: a zero delay opens in the frame it starts).
        Tip::Waiting { target, since, open, .. } if now + 1e-6 >= since + open => *tip = Tip::Open { target, since: now },
        other => *tip = other,
    }
    effects
}

/// The pointer left the tooltip's element for `at` (or nothing): an open tooltip closes, and
/// within the skip delay of one closing the next opens at once.
#[doc(hidden)] pub fn leave(tip: &mut Tip, at: Option<(Target, (f32, f32))>, now: f64, delays: Delays) -> Effects<Effect> {
    let open = matches!(tip, Tip::Open { .. });
    let warm = (open && delays.skip > 0.0) || matches!(tip, Tip::Warm { until } if now <= *until);
    let mut effects = if open { Effects::one(Effect::FadeOut) } else { Effects::none() };
    *tip = match at {
        Some((target, _)) if warm => Tip::Open { target, since: now },
        Some((target, at)) => {
            let due = now + delays.open;
            if now + 1e-6 < due { effects.push(Effect::WakeAt(due)); }
            Tip::Waiting { target, since: now, open: delays.open, at }
        }
        None if open && delays.skip > 0.0 => Tip::Warm { until: now + delays.skip },
        None if warm => std::mem::take(tip),
        None => Tip::Idle,
    };
    effects
}

/// `at`'s tooltip shows now, with no wait: the one open closes.
#[doc(hidden)] pub fn open_now(tip: &mut Tip, at: Target, now: f64) -> Effects<Effect> {
    let effects = if matches!(tip, Tip::Open { .. }) { Effects::one(Effect::FadeOut) } else { Effects::none() };
    *tip = Tip::Open { target: at, since: now };
    effects
}

/// Hide the tooltip until the pointer leaves its element.
#[doc(hidden)] pub fn suppress(tip: &mut Tip) -> Effects<Effect> {
    match std::mem::take(tip) {
        Tip::Open { target, .. } => {
            *tip = Tip::Suppressed { target };
            Effects::one(Effect::FadeOut)
        }
        Tip::Waiting { target, .. } | Tip::Suppressed { target } => {
            *tip = Tip::Suppressed { target };
            Effects::none()
        }
        idle @ (Tip::Idle | Tip::Warm { .. }) => {
            *tip = idle;
            Effects::none()
        }
    }
}

/// Hide the tooltip until the pointer leaves `at`; when `at` is `None`, clear an active target to
/// `Idle` while keeping `Idle` and `Warm` intact.
#[doc(hidden)] pub fn suppress_at(tip: &mut Tip, at: Option<Target>) -> Effects<Effect> {
    let prev = std::mem::take(tip);
    let effects = if matches!(prev, Tip::Open { .. }) { Effects::one(Effect::FadeOut) } else { Effects::none() };
    *tip = match (at, prev) {
        (Some(target), _) => Tip::Suppressed { target },
        (None, idle @ (Tip::Idle | Tip::Warm { .. })) => idle,
        (None, Tip::Waiting { .. } | Tip::Open { .. } | Tip::Suppressed { .. }) => Tip::Idle,
    };
    effects
}
