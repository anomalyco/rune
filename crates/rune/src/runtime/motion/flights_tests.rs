use super::launches::{LaunchEffect, Launched, Launches};
use super::*;
use crate::machine::Attempt;

/// A launch at `id`, as `launch_elements` starts it.
fn flight(id: NodeId) -> Launched {
    Launched {
        id,
        source: NodeId(1),
        target: "body".into(),
        shift: [0.0; 2],
        drawn: None,
        drift: [0.0; 2],
        folded: [0.0; 2],
        folded_at: [0.0; 2],
        from_clip: None,
        hidden_top: 0.0,
        source_rect: [0.0; 4],
        gate: None,
    }
}

/// A flight of the window's, which keeps the launches at its node in the air.
fn air(id: NodeId) -> (NodeId, MRect) { (id, MRect::new(0.0, 0.0, 1.0, 1.0)) }

/// The attempts this commit hands out, one per launch waiting for a destination.
fn mounts(launches: &mut Launches) -> Vec<(Attempt, String, [f32; 2])> {
    launches.commit().into_iter().map(|mount| {
        let LaunchEffect::Mount { attempt, target, from, .. } = mount;
        (attempt, target, from)
    }).collect()
}

/// How many flights the launch at `id` has in the air: one, or the state is wrong.
fn airborne(launches: &Launches, id: NodeId) -> usize {
    launches.launches.iter().filter(|l| l.airborne_id() == Some(id)).count()
}

#[test]
fn a_launch_waits_for_its_destination_under_its_own_attempt() {
    let mut launches = Launches::default();
    assert!(!launches.pending(), "nothing asked for");
    launches.wait(NodeId(1), "msg-2/body".into(), [4.0, 9.0], None, [0.0; 4], None, false);
    launches.wait(NodeId(1), "msg-3".into(), [0.0; 2], None, [0.0; 4], None, false);
    assert!(launches.pending());
    let asked = mounts(&mut launches);
    assert_eq!(asked.len(), 2);
    assert_eq!((asked[0].0, asked[1].0), (Attempt(1), Attempt(2)), "one attempt per launch");
    assert_eq!((asked[0].1.as_str(), asked[0].2), ("msg-2/body", [4.0, 9.0]), "where its source's text was");
    assert!(launches.pending(), "it waits for the answer the mount attempt gets");
    assert!(!launches.flying(NodeId(1)), "a launch waiting for its node flies nothing");
}

#[test]
fn a_waiting_launch_whose_destination_never_mounts_ends_by_its_answer() {
    let mut launches = Launches::default();
    launches.wait(NodeId(1), "nowhere".into(), [0.0; 2], None, [0.0; 4], None, false);
    let asked = mounts(&mut launches);
    launches.miss(asked[0].0, "target_not_found", false);
    assert!(!launches.pending(), "answered, it is over rather than waiting forever");
    let wanted = NodeId(4);
    launches.take_off(asked[0].0, flight(wanted));
    assert!(!launches.flying(wanted), "an answer to a launch that is gone changes nothing");
}

#[test]
fn a_launch_in_the_air_flies_at_its_own_size_until_its_flight_leaves() {
    let mut launches = Launches::default();
    launches.wait(NodeId(1), "body".into(), [0.0; 2], None, [0.0; 4], None, false);
    let asked = mounts(&mut launches);
    let to = NodeId(7);
    launches.take_off(asked[0].0, flight(to));
    assert!(launches.flying(to) && launches.launched(to), "in the air, drawn outside every clip");
    assert_eq!(airborne(&launches, to), 1, "one flight at its node");
    assert!(!launches.pending(), "taken off, it no longer waits");
    launches.keep(&[air(to)], false);
    assert!(launches.flying(to), "kept while its flight is in the air");
    launches.keep(&[], false);
    assert!(!launches.flying(to) && !launches.launched(to), "landed, it clips again");
}

#[test]
fn a_matched_flight_started_unclipped_draws_outside_every_clip_until_it_lands() {
    let mut launches = Launches::default();
    let to = NodeId(3);
    launches.unclip(to, true);
    assert!(launches.flying(to) && !launches.launched(to), "unclipped, but not a launch");
    assert_eq!(airborne(&launches, to), 1);
    launches.keep(&[air(to)], false);
    launches.keep(&[], false);
    assert!(!launches.flying(to), "landed, it clips again");
    // A match without the flag leaves nothing behind, and neither does asking twice.
    launches.unclip(to, true);
    launches.unclip(to, true);
    assert_eq!(airborne(&launches, to), 1, "one entry, however often it is asked for");
    launches.unclip(to, false);
    assert!(!launches.flying(to));
}

#[test]
fn a_launch_over_a_node_matched_unclipped_is_one_flight_that_stays_unclipped() {
    let mut launches = Launches::default();
    let to = NodeId(9);
    launches.unclip(to, true);
    launches.wait(NodeId(1), "body".into(), [1.0, 2.0], None, [0.0; 4], None, false);
    let asked = mounts(&mut launches);
    launches.take_off(asked[0].0, flight(to));
    assert_eq!(airborne(&launches, to), 1, "the matched entry gives way to the launch, not beside it");
    assert!(launches.launched(to) && launches.flying(to), "one flight per node, still unclipped");
    launches.keep(&[], false);
    assert!(!launches.flying(to), "gone with its flight");
}

/// Two inputs that launch text close together each keep their own placeholder fade, and the
/// clock stays awake until the later one is whole again.
#[test]
fn each_launching_input_fades_its_own_placeholder_back_in() {
    let (a, b) = (NodeId(1), NodeId(2));
    let mut launches = Launches::default();
    assert!(!launches.placeholder_fading(0.0, false));
    launches.launched_from(a, 0.0);
    launches.launched_from(b, 0.05);
    assert_eq!(launches.placeholder_alpha(a, 0.05, false), 0.0, "a is still clear");
    let mid = launches.placeholder_alpha(a, 0.14, false);
    assert!(mid > 0.0 && mid < 1.0, "a fades in on its own clock, not b's: {mid}");
    assert_eq!(launches.placeholder_alpha(b, 0.12, false), 0.0, "b is still clear");
    assert_eq!(launches.placeholder_alpha(a, 0.21, false), 1.0);
    assert!(launches.placeholder_fading(0.21, false), "b is still fading");
    assert!(!launches.placeholder_fading(0.26, false), "both are whole");
    assert!(!launches.placeholder_fading(0.1, true), "reduced motion shows placeholders at once");
    launches.launched_from(a, 1.0);
    assert_eq!(launches.recent_sources.len(), 1, "finished fades are forgotten");
    assert_eq!(launches.recent_sources[0].source, a);
}

#[test]
fn gated_launch_holds_live_gate_until_last_peer_lands() {
    let gate = crate::Live::new(1.0_f32);
    let mut launches = Launches::default();
    launches.wait(NodeId(1), "u-1/bubble".into(), [0.0; 2], None, [0.0; 4], Some(gate.clone()), false);
    assert_eq!(gate.get(), 0.0, "gate drops to 0 on ask");
    launches.wait(NodeId(1), "u-2/bubble".into(), [0.0; 2], None, [0.0; 4], Some(gate.clone()), false);
    let asked = mounts(&mut launches);
    let mut f1 = flight(NodeId(10));
    f1.gate = Some(gate.clone());
    let mut f2 = flight(NodeId(11));
    f2.gate = Some(gate.clone());
    launches.take_off(asked[0].0, f1);
    launches.take_off(asked[1].0, f2);
    assert_eq!(gate.get(), 0.0, "still 0 while both airborne");
    assert!(!launches.keep(&[air(NodeId(11))], false), "still 0 while second launch is airborne");
    assert_eq!(gate.get(), 0.0);
    assert!(launches.keep(&[], false), "reports flip on last landing");
    assert_eq!(gate.get(), 1.0, "releases to 1 on the exact frame the last launch lands");
}

#[test]
fn dropping_launches_releases_held_gates() {
    let gate = crate::Live::new(1.0_f32);
    {
        let mut launches = Launches::default();
        launches.wait(NodeId(1), "u-1/bubble".into(), [0.0; 2], None, [0.0; 4], Some(gate.clone()), false);
        assert_eq!(gate.get(), 0.0);
    }
    assert_eq!(gate.get(), 1.0, "Drop releases any gate still held by a torn-down runtime");
}

#[test]
fn peer_launch_does_not_evict_active_overlapping_placeholder() {
    let (a, b) = (NodeId(1), NodeId(2));
    let mut launches = Launches::default();
    launches.wait(a, "u-a/bubble".into(), [0.0; 2], None, [0.0, 0.0, 100.0, 40.0], None, false);
    let asked = mounts(&mut launches);
    let mut fa = flight(NodeId(10));
    fa.source = a;
    fa.source_rect = [0.0, 0.0, 100.0, 40.0];
    launches.take_off(asked[0].0, fa);
    launches.launched_from(a, 0.0);
    launches.launched_from(b, 0.25);
    assert_eq!(launches.placeholder_alpha(a, 0.25, false), 0.0, "A's active flight still holds its placeholder at 0");
}
