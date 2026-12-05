//! Frame-build hold state machine for queued file drag/drop events when the tree is stale.
use super::FileEvent;
use crate::machine::Effects;
use crate::runtime::{Action, ActionQueue, Queued};

/// File steps a frame holds back for its build when the tree changed since the last one, until
/// they've waited one build.
#[derive(Default)]
pub(super) enum FileHold {
    /// Nothing is held: file steps that come with a changed tree wait for its build.
    #[default]
    Idle,
    /// File steps (never none) wait for this frame's build.
    Holding(Vec<Queued>),
    /// The steps that waited lead the queue again; the next frame that runs file steps lets
    /// them through.
    Released,
}

pub(super) enum HoldEvent {
    /// A frame is about to run `queue`; `stale` says the tree changed since its last build.
    Frame { queue: ActionQueue, stale: bool },
    /// The frame's build is done.
    Built,
}

pub(super) enum HoldEffect {
    /// Run these now.
    Run(ActionQueue),
    /// Put these back ahead of everything queued.
    Prepend(Vec<Queued>),
}

pub(super) fn step_hold(hold: &mut FileHold, event: HoldEvent) -> Effects<HoldEffect> {
    match event {
        HoldEvent::Frame { queue, stale } => {
            let aims = |a: &Action| matches!(a, Action::Files(
                FileEvent::Hover(..)
                | FileEvent::Move
                | FileEvent::Drop { .. }
                | FileEvent::DropHandles { .. }
                | FileEvent::DropText { .. }
                | FileEvent::DropFilesAndText { .. }
            ));
            // Intermediate timer sub-steps in `frame_split` stash queued input; stay `Released`
            // until the held file steps return to the queue.
            if !queue.iter().any(aims) { return Effects::one(HoldEffect::Run(queue)); }
            if matches!(hold, FileHold::Released) {
                *hold = FileHold::Idle;
                return Effects::one(HoldEffect::Run(queue));
            }
            if !stale { return Effects::one(HoldEffect::Run(queue)); }
            let (files, rest): (Vec<_>, Vec<_>) = queue.into_iter().partition(|q| matches!(q.action, Action::Files(_)));
            *hold = if files.is_empty() { FileHold::Idle } else { FileHold::Holding(files) };
            Effects::one(HoldEffect::Run(rest.into_iter().collect()))
        }
        HoldEvent::Built => match std::mem::take(hold) {
            FileHold::Holding(files) => {
                *hold = FileHold::Released;
                Effects::one(HoldEffect::Prepend(files))
            }
            idle => {
                *hold = idle;
                Effects::none()
            }
        },
    }
}
