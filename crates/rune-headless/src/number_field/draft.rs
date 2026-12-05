//! Explicit state machine tracking where a number field's draft text stands relative to its
//! accepted numeric value: in step with it, edited since, or edited into text that cannot be
//! accepted.
//!
//! A draft can only be invalid once it has been edited, so there is no state for an untouched
//! field that is invalid.

use rune::machine::Effects;

/// Where a [`super::NumberField`]'s live text buffer stands relative to its accepted value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DraftState {
    /// The text shows the accepted value: a blur has nothing to commit.
    #[default]
    Synced,
    /// The text was edited since the value last settled, and reads as acceptable so far.
    Editing,
    /// The text was edited into something unparseable, past the configured decimals, or out of
    /// bounds.
    Invalid,
}

/// Input events fed into [`step`] / [`DraftState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DraftEvent {
    /// The user edited the text, which now reads as `invalid` or not.
    Edited {
        /// Whether the edited text is currently unparseable, out of bounds, or exceeds decimals.
        invalid: bool,
    },
    /// Enter (`force = true`) or a blur (`force = false`) asks to commit the draft.
    CommitAsked {
        /// Whether to commit even when [`DraftState::Synced`].
        force: bool,
    },
    /// A commit, a step, or a programmatic value put the text back in step with the value.
    Settled,
}

/// Side effects emitted by [`step`] / [`DraftState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DraftEffect {
    /// Commit the draft: clamp, round, reformat, or revert it to the accepted value.
    Commit,
}

/// Advances `state` on `event` and returns any [`DraftEffect`] to perform.
pub fn step(state: &mut DraftState, event: DraftEvent) -> Effects<DraftEffect> {
    match event {
        DraftEvent::Edited { invalid } => {
            *state = if invalid { DraftState::Invalid } else { DraftState::Editing };
            Effects::none()
        }
        DraftEvent::CommitAsked { force } if force || *state != DraftState::Synced => {
            Effects::one(DraftEffect::Commit)
        }
        DraftEvent::CommitAsked { .. } => Effects::none(),
        DraftEvent::Settled => {
            *state = DraftState::Synced;
            Effects::none()
        }
    }
}

impl DraftState {
    /// Advances this draft state on `event`.
    pub fn step(&mut self, event: DraftEvent) -> Effects<DraftEffect> {
        step(self, event)
    }

    /// Returns `true` when the live draft is currently invalid.
    pub const fn is_invalid(self) -> bool {
        matches!(self, DraftState::Invalid)
    }
}
