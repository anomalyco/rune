//! Where the pointer stands against a scroll bar: away from it, near the edge where it reveals an
//! overlay bar, or on the thumb, which widens. The pointer only ever counts as on the thumb near
//! the edge, so there is no state for a thumb under the pointer away from it.

use rune::machine::Effects;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Reach {
    /// Away from the bar, or outside its area.
    #[default]
    Away,
    /// Near the edge (by the style's own rule), where it reveals an overlay bar.
    Edge,
    /// On the thumb (or anywhere on the strip when the style widens on strip hover).
    Thumb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReachEvent {
    /// The pointer moved in the bar's area: `near` its edge or not, and over the thumb or not.
    Pointed { near: bool, on_thumb: bool },
    /// The pointer left the bar's area.
    Left,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReachEffect {
    /// The pointer came onto the thumb or went off it: its width and colour follow.
    Widen,
}

pub(super) fn step(reach: &mut Reach, event: ReachEvent) -> Effects<ReachEffect> {
    let next = match event {
        ReachEvent::Pointed { near: false, .. } | ReachEvent::Left => Reach::Away,
        ReachEvent::Pointed { near: true, on_thumb: false } => Reach::Edge,
        ReachEvent::Pointed { near: true, on_thumb: true } => Reach::Thumb,
    };
    let widen = reach.on_thumb() != next.on_thumb();
    *reach = next;
    if widen { Effects::one(ReachEffect::Widen) } else { Effects::none() }
}

impl Reach {
    /// Near the edge, or on the thumb there.
    pub(super) fn near(self) -> bool {
        self != Reach::Away
    }

    pub(super) fn on_thumb(self) -> bool {
        self == Reach::Thumb
    }
}

#[cfg(test)]
#[path = "reach_tests.rs"]
mod tests;
