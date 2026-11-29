//! Where a number field's draft text stands against its accepted value: in step with it, edited
//! since, or edited into text that can't be accepted. A draft can only be invalid once it was
//! edited, so there is no state for an untouched field that is invalid.

use rune::machine::Effects;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DraftState {
    /// The text shows the accepted value: a blur has nothing to commit.
    #[default]
    Synced,
    /// The text was edited since the value last settled, and reads as acceptable so far.
    Editing,
    /// The text was edited into something unparseable, past the configured decimals, or out of
    /// bounds.
    Invalid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DraftEvent {
    /// The user edited the text, which now reads as `invalid` or not.
    Edited { invalid: bool },
    /// Enter (`force`) or a blur asks to commit the draft.
    CommitAsked { force: bool },
    /// A commit, a step or a programmatic value put the text back in step with the value.
    Settled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DraftEffect {
    /// Commit the draft: clamp, round, reformat, or revert it to the accepted value.
    Commit,
}

pub(super) fn step(state: &mut DraftState, event: DraftEvent) -> Effects<DraftEffect> {
    match event {
        DraftEvent::Edited { invalid } => {
            *state = if invalid { DraftState::Invalid } else { DraftState::Editing };
            Effects::none()
        }
        DraftEvent::CommitAsked { force } if force || *state != DraftState::Synced => Effects::one(DraftEffect::Commit),
        DraftEvent::CommitAsked { .. } => Effects::none(),
        DraftEvent::Settled => {
            *state = DraftState::Synced;
            Effects::none()
        }
    }
}

impl DraftState {
    pub(super) fn is_invalid(self) -> bool {
        self == DraftState::Invalid
    }
}

#[cfg(test)]
#[path = "draft_tests.rs"]
mod tests;
