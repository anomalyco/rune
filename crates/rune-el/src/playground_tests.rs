//! `playground::Request` queueing through `Tx` and stage-swap classification.

use super::Request;
use crate::Tx;

#[test]
fn tx_queues_playground_requests_and_controls() {
    let mut tx = Tx::default();
    assert!(tx.cold().is_none());

    tx.cold_mut().playground.push(Request::Trigger('a'));
    tx.cold_mut().playground.push(Request::Replay);
    tx.cold_mut().playground.push(Request::Select(2));
    tx.close_playground();
    tx.toggle_playground();
    tx.open_playground();
    tx.open_playground_at("Cards/Dot", Some("compact"));
    tx.keep_playground();
    tx.replay_playground();
    tx.playground_trigger('R');
    tx.playground_trigger('S');

    assert_eq!(
        tx.take_cold(|cold| &mut cold.playground),
        [
            Request::Trigger('a'),
            Request::Replay,
            Request::Select(2),
            Request::Close,
            Request::Toggle,
            Request::Open(None),
            Request::OpenAt("Cards/Dot".to_owned(), Some("compact".to_owned())),
            Request::Keep,
            Request::Replay,
            Request::Replay,
            Request::Trigger('s'),
        ],
    );
    assert!(tx.take_cold(|cold| &mut cold.playground).is_empty());
}

#[test]
fn swaps_stage_classifies_all_variants() {
    for req in [
        Request::Open(None),
        Request::OpenAt("Story".to_owned(), None),
        Request::Close,
        Request::Toggle,
        Request::Select(0),
        Request::Replay,
        Request::Variant(1),
    ] {
        assert!(req.swaps_stage(), "{req:?} should swap the stage");
    }
    for req in [
        Request::Keep,
        Request::Trigger('k'),
        Request::Dark(true),
        Request::Size(1),
        Request::ReduceMotion(true),
        Request::TimeScale(2),
        Request::Paused(true),
        Request::StepFrame,
        Request::ResetTime,
        Request::Header("Group"),
        Request::Fold("Group", None),
    ] {
        assert!(!req.swaps_stage(), "{req:?} should keep the stage");
    }
}
