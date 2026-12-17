use super::launches::{LaunchEffect, Launched, Launches};
use super::*;
use crate::machine::Attempt;

/// A launch at `id`, as `launch_elements` starts it.
fn flight(id: NodeId) -> Launched {
    Launched {
        id,
        source: NodeId(1),
        target: "body".into(),
        rise: None,
        shift: [0.0; 2],
        drawn: None,
        drift: [0.0; 2],
        pass: None,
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
    launches.wait(NodeId(1), "msg-2/body".into(), [4.0, 9.0], None, [0.0; 4], None, None, 0.0, false);
    launches.wait(NodeId(1), "msg-3".into(), [0.0; 2], None, [0.0; 4], None, None, 0.0, false);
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
    launches.wait(NodeId(1), "nowhere".into(), [0.0; 2], None, [0.0; 4], None, None, 0.0, false);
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
    launches.wait(NodeId(1), "body".into(), [0.0; 2], None, [0.0; 4], None, None, 0.0, false);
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
    launches.wait(NodeId(1), "body".into(), [1.0, 2.0], None, [0.0; 4], None, None, 0.0, false);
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
    launches.launched_from(a, a, 0.0);
    launches.launched_from(b, b, 0.05);
    assert_eq!(launches.placeholder_alpha(a, 0.05, false), 0.0, "a is still clear");
    let mid = launches.placeholder_alpha(a, 0.14, false);
    assert!(mid > 0.0 && mid < 1.0, "a fades in on its own clock, not b's: {mid}");
    assert_eq!(launches.placeholder_alpha(b, 0.12, false), 0.0, "b is still clear");
    assert_eq!(launches.placeholder_alpha(a, 0.21, false), 1.0);
    assert!(launches.placeholder_fading(0.21, false), "b is still fading");
    assert!(!launches.placeholder_fading(0.26, false), "both are whole");
    assert!(!launches.placeholder_fading(0.1, true), "reduced motion shows placeholders at once");
    launches.launched_from(a, a, 1.0);
    assert_eq!(launches.recent_sources.len(), 1, "finished fades are forgotten");
    assert_eq!(launches.recent_sources[0].source, a);
}

#[test]
fn gated_launch_holds_live_gate_until_last_peer_lands() {
    let gate = crate::Live::new(1.0_f32);
    let mut launches = Launches::default();
    launches.wait(NodeId(1), "u-1/bubble".into(), [0.0; 2], None, [0.0; 4], None, Some(gate.clone()), 0.0, false);
    assert_eq!(gate.get(), 0.0, "gate drops to 0 on ask");
    launches.wait(NodeId(1), "u-2/bubble".into(), [0.0; 2], None, [0.0; 4], None, Some(gate.clone()), 0.0, false);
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
        launches.wait(NodeId(1), "u-1/bubble".into(), [0.0; 2], None, [0.0; 4], None, Some(gate.clone()), 0.0, false);
        assert_eq!(gate.get(), 0.0);
    }
    assert_eq!(gate.get(), 1.0, "Drop releases any gate still held by a torn-down runtime");
}

#[test]
fn peer_launch_does_not_evict_active_overlapping_placeholder() {
    let (a, b) = (NodeId(1), NodeId(2));
    let mut launches = Launches::default();
    launches.wait(a, "u-a/bubble".into(), [0.0; 2], None, [0.0, 0.0, 100.0, 40.0], None, None, 0.0, false);
    let asked = mounts(&mut launches);
    let mut fa = flight(NodeId(10));
    fa.source = a;
    fa.source_rect = [0.0, 0.0, 100.0, 40.0];
    launches.take_off(asked[0].0, fa);
    launches.launched_from(a, a, 0.0);
    launches.launched_from(b, b, 0.25);
    assert_eq!(launches.placeholder_alpha(a, 0.25, false), 0.0, "A's active flight still holds its placeholder at 0");
}

#[test]
fn slot_clip_unrolls_hidden_top_across_x_travel_when_y_already_landed() {
    let mut launches = Launches::default();
    launches.wait(NodeId(1), "u-1/bubble".into(), [0.0, 200.0], Some([0.0, 500.0, 400.0, 680.0]), [0.0, 500.0, 400.0, 680.0], None, None, 0.0, false);
    let asked = mounts(&mut launches);
    let id = NodeId(10);
    let mut f = flight(id);
    f.from_clip = Some([0.0, 500.0, 400.0, 680.0]);
    f.hidden_top = 300.0;
    f.source_rect = [0.0, 500.0, 400.0, 680.0];
    launches.take_off(asked[0].0, f);

    // Simulate a flight whose y-axis already landed (travel.y = 1.0) while x is still at 0.25.
    let mut scene = Scene::default();
    scene.insert(id, rune_motion::NodeSpec::new(MRect::new(200.0, 200.0, 180.0, 500.0)), rune_motion::Mount::Initial);
    scene.set(id, prop::TRAVEL, rune_motion::Vec2::new(0.25, 1.0));
    scene.present();
    let clip = launches.slot_clip(&scene, id, 200.0, 200.0, 1.0).unwrap();
    // 200 + 300 * (1 - 0.25) = 425, NOT 200 (unclipped).
    assert!((clip[1] - 425.0).abs() < 0.5, "hidden_top should still clip at 425 while x travels: {clip:?}");
}

/// A launch at `NodeId(10)` taken off under a scroll offset of `(0, -100)`, and its scene.
fn scrolled_launch() -> (Launches, Scene, NodeId) {
    let mut launches = Launches::default();
    launches.wait(NodeId(1), "u-1/bubble".into(), [0.0, 500.0], None, [0.0; 4], None, None, 0.0, false);
    let asked = mounts(&mut launches);
    let id = NodeId(10);
    let mut f = flight(id);
    f.shift = [0.0, -100.0];
    launches.take_off(asked[0].0, f);
    let mut scene = Scene::default();
    scene.insert(id, rune_motion::NodeSpec::new(MRect::new(0.0, 400.0, 200.0, 40.0)), rune_motion::Mount::Initial);
    (launches, scene, id)
}

/// One paint pass of frame `k` (at 100 frames a second) after commit `commit`, with the travel
/// and the scroll offset outside the scene: what the launch adds to that offset.
fn pass(rig: &mut (Launches, Scene, NodeId), k: u32, travel: f32, offset_y: f32, commit: u64, live: bool) -> f32 {
    let (launches, scene, id) = rig;
    scene.set_time(f64::from(k) / 100.0);
    scene.set(*id, prop::TRAVEL, rune_motion::Vec2::new(travel, travel));
    scene.present();
    let y = launches.offset_fix(scene, *id, [0.0, offset_y], commit, live)[1];
    (y * 1000.0).round() / 1000.0
}

#[test]
fn a_launch_rides_offsets_that_glide_under_it_and_blends_away_a_commits_jump() {
    let rig = &mut scrolled_launch();
    let mut fix = |k, travel, y, commit| pass(rig, k, travel, y, commit, true);
    // Its takeoff frame: the scroll hasn't moved yet, so it adds nothing.
    assert_eq!(fix(0, 0.0, -100.0, 1), 0.0);
    // The scroll glides 10 pt up with no commit: the message rides all of it, as the rows
    // around its destination do, rather than a fifth of it (the 8 pt it used to hold back).
    assert_eq!(fix(1, 0.2, -110.0, 1), 0.0, "rides the glide");
    // An unrelated commit lands mid-glide and the scroll goes on 10 pt: still all ridden.
    assert_eq!(fix(2, 0.4, -120.0, 2), 0.0, "a commit frame that carries on the glide");
    assert_eq!(fix(3, 0.5, -130.0, 2), 0.0);
    // A commit jumps the scroll 40 pt on top of the glide's 10: the 10 is ridden, the jump
    // blended away over the rest of the travel.
    assert_eq!(fix(4, 0.6, -180.0, 3), 16.0, "40 * (1 - 0.6)");
    // The glide goes on 5 pt: ridden, with what's left of the jump letting go.
    assert_eq!(fix(5, 0.75, -185.0, 3), 10.0, "40 * (1 - 0.75)");
    // Landed, it is drawn exactly where its destination is.
    assert_eq!(fix(6, 1.0, -187.0, 3), 0.0);
}

#[test]
fn a_repaint_at_takeoff_blends_a_kept_scrolls_jump_instead_of_riding_it() {
    let rig = &mut scrolled_launch();
    assert_eq!(pass(rig, 0, 0.0, -100.0, 1, true), 0.0, "first pass of the takeoff frame");
    // A kept scroll moves the offset 40 pt and the frame paints again, at the same time and
    // commit: that is still the takeoff's jump, held where its source was seen.
    assert_eq!(pass(rig, 0, 0.0, -140.0, 1, true), 40.0, "not ridden: the message stays put");
    // The next frame glides 10 pt with no commit, from where the frame's last pass left it.
    assert_eq!(pass(rig, 1, 0.2, -150.0, 1, true), 32.0, "(-110 + 150) * (1 - 0.2)");
}

#[test]
fn a_repaint_keeps_the_glides_speed_for_the_next_commit_frame() {
    let rig = &mut scrolled_launch();
    pass(rig, 0, 0.0, -100.0, 1, true);
    pass(rig, 1, 0.2, -110.0, 1, true);
    // A frame whose first pass sees the scroll still, then a kept scroll moves it 10 pt and
    // the frame paints again: the glide's speed is what the frame's last pass saw.
    pass(rig, 2, 0.4, -110.0, 1, true);
    assert_eq!(pass(rig, 2, 0.4, -120.0, 1, true), 0.0);
    // A commit frame that carries on that glide rides all of it.
    assert_eq!(pass(rig, 3, 0.5, -130.0, 2, true), 0.0, "rides 10 pt at the glide's speed, not 0");
}

#[test]
fn an_isolated_capture_reads_a_launch_without_moving_it() {
    let (mut captured, mut plain) = (scrolled_launch(), scrolled_launch());
    for rig in [&mut captured, &mut plain] {
        pass(rig, 0, 0.0, -100.0, 1, true);
        pass(rig, 1, 0.2, -110.0, 1, true);
    }
    // A capture between frames paints the subtree under offsets of its own, as one more pass
    // of the frame, and the frames after it draw as if it never happened.
    pass(&mut captured, 1, 0.2, -300.0, 1, false);
    assert_eq!(pass(&mut captured, 2, 0.4, -180.0, 2, true), pass(&mut plain, 2, 0.4, -180.0, 2, true));
    assert_eq!(pass(&mut captured, 3, 0.5, -190.0, 2, true), pass(&mut plain, 3, 0.5, -190.0, 2, true));
}

#[test]
fn back_to_back_commits_slow_the_speed_a_later_jump_is_ridden_at() {
    let rig = &mut scrolled_launch();
    pass(rig, 0, 0.0, -100.0, 1, true);
    pass(rig, 1, 0.1, -120.0, 1, true);
    // Streaming commits every frame while the glide slows to 5 pt a frame: each is ridden.
    assert_eq!(pass(rig, 2, 0.2, -125.0, 2, true), 0.0);
    assert_eq!(pass(rig, 3, 0.3, -130.0, 3, true), 0.0);
    // A commit then jumps it 40 pt more: only the glide's 5 pt is ridden, not its 20 pt peak.
    assert_eq!(pass(rig, 4, 0.5, -175.0, 4, true), 20.0, "(45 - 5) * (1 - 0.5)");
}

#[test]
fn tall_upward_launch_clips_below_sticky_scroll_header() {
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollFade, ScrollSpec, TextStyle, col, el, text};
    fn view(sent: &bool, _: &mut Cx<bool>) -> El {
        let long: String = (0..30).map(|k| format!("line-{k:02} asdfhjkasdasjkdhfaksdjfhaksjdhfa")).collect::<Vec<_>>().join("\n");
        let bg1 = Color { r: 0.2, g: 0.2, b: 0.2, a: 1.0 };
        let bg2 = Color { r: 0.25, g: 0.25, b: 0.25, a: 1.0 };
        let hdr_bg = Color { r: 0.1, g: 0.1, b: 0.1, a: 1.0 };
        let mut rows = vec![
            col().key("u-1").w_full().child(
                col().key("bubble").w(240.0).fill(bg1).padding(8.0)
                    .child(text(long.clone()).font(TextStyle::new(13.0, 440.0).lh(20.0)).color(Color::WHITE)),
            ),
        ];
        if *sent {
            rows.push(
                col().key("u-2").w_full().child(
                    col().key("bubble").w(240.0).fill(bg2).padding(8.0)
                        .child(text(long.clone()).font(TextStyle::new(13.0, 440.0).lh(20.0)).color(Color::WHITE)),
                ),
            );
        }
        let header = el().key("hdr").w_full().h(48.0).fill(hdr_bg).sticky_top(0.0);
        let fade = ScrollFade::strength(16.0).linear().full_at(0.01).below_sticky();
        let scroll = col().key("scroll").w_full().grow(1.0).shrink()
            .scroll(ScrollSpec { stick_bottom: true })
            .scroll_fade(fade)
            .child(header)
            .child(col().key("timeline").w_full().growth(GrowthSpec::default()).children(rows));
        let composer = col().key("editor-scroll").w_full().h(if *sent { 56.0 } else { 180.0 })
            .scroll(ScrollSpec::default())
            .child(text(if *sent { String::new() } else { long }).key("prompt").font(TextStyle::new(13.0, 440.0).lh(20.0)).color(Color::WHITE));
        col().key("root").size(400.0, 600.0).child(scroll).child(composer).child(el().key("toolbar").w_full().h(40.0))
    }

    let mut rt = Runtime::new(false, view, (400.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..4 { rt.frame(1.0 / 60.0); }
    rt.update(|sent, tx| {
        *sent = true;
        tx.motion(rune_motion::Spring::new(0.20, 0.0));
        tx.follow_edge();
        tx.unclipped_flights();
        tx.launch("prompt", "u-2/bubble");
    });
    let mut saw_airborne = false;
    let mut saw_top_fade = false;
    let mut saw_bottom_fade = false;
    for f in 0..60 {
        rt.frame(1.0 / 60.0);
        let Some(idx) = rt.tree.nodes.iter().position(|n| n.path.ends_with("u-2/bubble")) else { continue };
        let id = rt.tree.nodes[idx].id;
        if rt.motion.launches().launched(id) {
            saw_airborne = true;
            // Effective clip (accounting for soft_fade_isolate moving paint_clip to BeginLayer)
            // and ElementInfo::visible must stay below the 48 pt sticky header.
            let inh = rt.paint.inh_scratch[idx];
            let (inh_clip, inh_pclip) = rt.paint.inh_clips_of(&inh);
            let effective_top = inh_clip[1].max(inh_pclip[1]);
            assert!(
                effective_top >= 47.5,
                "frame {f}: airborne tall launch effective clip top ({effective_top}) crossed sticky header (48.0)"
            );
            let el = rt.elements().into_iter().find(|e| e.path.ends_with("u-2/bubble")).unwrap();
            assert!(
                el.visible[3] <= 0.5 || el.visible[1] >= 47.5,
                "frame {f}: airborne tall launch ElementInfo::visible ({:?}) crossed sticky header (48.0)",
                el.visible
            );
            // Verify emitted fade on the bubble's isolated layer or primitives: top fade (edge 1)
            // stays soft under the sticky header / unroll edge, and bottom fade (edge 3) softens
            // the editor-slot exit while extending past the slot.
            for inst in &rt.instances {
                let top_w = rune_paint::f16_bits_to_f32((inst.fade[0] >> 16) as u16);
                let bot_w = rune_paint::f16_bits_to_f32((inst.fade[1] >> 16) as u16);
                if inst.clip[1] >= 47.5 && top_w < -1.0 {
                    saw_top_fade = true;
                }
                if inst.clip[3] < 600.0 && bot_w < -1.0 {
                    saw_bottom_fade = true;
                }
            }
        }
    }
    assert!(saw_airborne, "launch must actually fly");
    assert!(saw_top_fade, "airborne tall launch must emit soft top fade while unrolling / under sticky header");
    assert!(saw_bottom_fade, "airborne tall launch must emit soft bottom fade while clearing editor slot");
}

/// A launch of `source`'s text to `NodeId(10)`, guarded on `receiver`, taken off at 0.
fn received_launch(source: NodeId, receiver: NodeId) -> Launches {
    let mut launches = Launches::default();
    launches.wait(source, "u-1/bubble".into(), [0.0; 2], None, [0.0; 4], None, None, 0.0, false);
    let asked = mounts(&mut launches);
    let mut f = flight(NodeId(10));
    f.source = source;
    launches.take_off(asked[0].0, f);
    launches.launched_from(source, receiver, 0.0);
    launches
}

/// The visible rects of the flight's bubble and the receiving editor.
fn seen(bubble: [f32; 4], editor: [f32; 4]) -> impl Fn(NodeId) -> VisibleRect {
    move |id| match id {
        NodeId(10) => VisibleRect::Rect(bubble),
        NodeId(2) => VisibleRect::Rect(editor),
        _ => VisibleRect::Missing,
    }
}

#[test]
fn a_launch_guards_the_receiving_editor_not_the_gone_source() {
    let (source, receiver) = (NodeId(1), NodeId(2));
    let launches = received_launch(source, receiver);
    assert_eq!(launches.placeholder_alpha(source, 0.05, false), 1.0, "the gone source has no placeholder left to hold");
    assert_eq!(launches.placeholder_alpha(receiver, 0.05, false), 0.0, "the receiving editor's placeholder waits for the text");
}

#[test]
fn the_receiver_clears_only_once_the_presented_bubble_is_disjoint_by_four_points() {
    let (source, receiver) = (NodeId(1), NodeId(2));
    let mut launches = received_launch(source, receiver);
    let bubble = [0.0, 0.0, 100.0, 40.0];
    let mounted = |id| id == receiver;
    // The bubble still overlaps the editor: the placeholder stays hidden.
    launches.update_placeholder_clearance(seen(bubble, [0.0, 30.0, 100.0, 70.0]), mounted, 0.10);
    assert!(launches.recent_sources[0].cleared_at.is_none(), "overlap holds the placeholder");
    // Three points of air is not four: the bubble has not really cleared it.
    launches.update_placeholder_clearance(seen(bubble, [0.0, 43.0, 100.0, 83.0]), mounted, 0.11);
    assert!(launches.recent_sources[0].cleared_at.is_none(), "3 pt gap is still too close");
    // Exactly four points of clearance, presented: now it may return.
    launches.update_placeholder_clearance(seen(bubble, [0.0, 44.0, 100.0, 84.0]), mounted, 0.12);
    let cleared = launches.recent_sources[0].cleared_at.expect("a disjoint presented frame releases");
    assert_eq!(cleared, 0.12, "the 80 ms minimum has already passed");
    assert!(launches.placeholder_alpha(receiver, 0.12, false) < 0.001, "the fade starts at zero");
    let mid = launches.placeholder_alpha(receiver, 0.18, false);
    assert!(mid > 0.0 && mid < 1.0, "the 120 ms smoothstep is under way: {mid}");
    assert_eq!(launches.placeholder_alpha(receiver, 0.24, false), 1.0);
    assert_eq!(launches.placeholder_alpha(source, 0.24, false), 1.0);
}

#[test]
fn missing_geometry_keeps_the_placeholder_hidden_until_landing() {
    let (source, receiver) = (NodeId(1), NodeId(2));
    let mut launches = received_launch(source, receiver);
    let mounted = |id| id == receiver;
    // The receiver has not presented and then the bubble has not either: neither proves a
    // clear frame, so the placeholder waits rather than flashing under the text.
    launches.update_placeholder_clearance(
        |id| if id == NodeId(10) { VisibleRect::Rect([0.0, 0.0, 100.0, 40.0]) } else { VisibleRect::Missing },
        mounted,
        5.0,
    );
    assert!(launches.recent_sources[0].cleared_at.is_none());
    assert_eq!(launches.placeholder_alpha(receiver, 5.0, false), 0.0);
    launches.update_placeholder_clearance(
        |id| if id == receiver { VisibleRect::Rect([0.0, 200.0, 100.0, 240.0]) } else { VisibleRect::Missing },
        mounted,
        5.1,
    );
    assert!(launches.recent_sources[0].cleared_at.is_none(), "no bubble rect yet");
    assert_eq!(launches.placeholder_alpha(receiver, 5.1, false), 0.0);
    // It lands: no launch owns it, and the visible receiver clears on this pass.
    launches.keep(&[], false);
    launches.update_placeholder_clearance(
        |id| if id == receiver { VisibleRect::Rect([0.0, 200.0, 100.0, 240.0]) } else { VisibleRect::Missing },
        mounted,
        5.2,
    );
    assert_eq!(launches.recent_sources[0].cleared_at, Some(5.2), "landing releases it");
    assert_eq!(launches.placeholder_alpha(receiver, 5.33, false), 1.0);
}

#[test]
fn clipped_out_geometry_counts_as_disjoint_and_keeps_mounted_receiver_live() {
    let (source, receiver) = (NodeId(1), NodeId(2));
    let mut launches = received_launch(source, receiver);
    let mounted = |id| id == receiver;
    // Disjoint visible rects start the 120 ms return.
    launches.update_placeholder_clearance(seen([0.0, 20.0, 100.0, 60.0], [0.0, 120.0, 100.0, 160.0]), mounted, 0.12);
    assert_eq!(launches.recent_sources[0].cleared_at, Some(0.12));
    let a1 = launches.placeholder_alpha(receiver, 0.18, false);
    assert!(a1 > 0.0 && a1 < 1.0);
    // The still-airborne bubble now clips completely behind a sticky header (`ClippedOut`):
    // zero visible pixels are disjoint, so `cleared_at` never resets and alpha keeps rising.
    launches.update_placeholder_clearance(
        |id| match id {
            NodeId(10) => VisibleRect::ClippedOut,
            NodeId(2) => VisibleRect::Rect([0.0, 120.0, 100.0, 160.0]),
            _ => VisibleRect::Missing,
        },
        mounted,
        0.20,
    );
    assert_eq!(launches.recent_sources[0].cleared_at, Some(0.12), "ClippedOut bubble never wipes cleared_at");
    let a2 = launches.placeholder_alpha(receiver, 0.20, false);
    assert!(a2 > a1, "placeholder fade continues smoothly ({a1} -> {a2}) without snapping back to 0");

    // Once the flight lands, a mounted receiver that happens to be clipped out stays live
    // through its remaining fade window instead of looking unmounted.
    launches.keep(&[], false);
    launches.update_placeholder_clearance(|_| VisibleRect::ClippedOut, mounted, 0.21);
    assert_eq!(launches.recent_sources.len(), 1, "mounted clipped-out receiver stays live mid-fade");
    launches.update_placeholder_clearance(|_| VisibleRect::ClippedOut, mounted, 0.25);
    assert!(launches.recent_sources.is_empty(), "evicted cleanly once the 120 ms fade completes");
}

#[test]
fn a_rapid_retarget_replaces_the_guard_and_leaves_no_stale_receiver() {
    let (source, first) = (NodeId(1), NodeId(2));
    let second = NodeId(3);
    let mut launches = received_launch(source, first);
    launches.wait(source, "u-2/bubble".into(), [0.0; 2], None, [0.0; 4], None, None, 0.0, false);
    let asked = mounts(&mut launches);
    let mut f = flight(NodeId(11));
    f.source = source;
    launches.take_off(asked[0].0, f);
    launches.launched_from(source, second, 0.05);
    assert_eq!(launches.recent_sources.len(), 1, "one owner per flight");
    assert_eq!(launches.recent_sources[0].receiver, second, "the newest receiver holds the guard");
    assert_eq!(launches.placeholder_alpha(first, 0.05, false), 1.0, "the abandoned receiver is not hidden");
    assert_eq!(launches.placeholder_alpha(second, 0.05, false), 0.0);
}

#[test]
fn a_receiver_that_left_the_tree_or_rolled_back_drops_its_binding() {
    let (source, receiver) = (NodeId(1), NodeId(2));
    // A flight still in the air keeps the binding while its receiver is gone, and drops it once
    // there is nothing left to receive on landing.
    let mut launches = received_launch(source, receiver);
    launches.update_placeholder_clearance(
        |id| if id == NodeId(10) { VisibleRect::Rect([0.0, 0.0, 100.0, 40.0]) } else { VisibleRect::Missing },
        |_| false,
        1.0,
    );
    assert_eq!(launches.recent_sources.len(), 1, "the flight still owns it");
    assert_eq!(launches.placeholder_alpha(receiver, 1.0, false), 0.0);
    launches.keep(&[], false);
    launches.update_placeholder_clearance(|_| VisibleRect::Missing, |_| false, 1.1);
    assert!(launches.recent_sources.is_empty(), "a binding whose receiver left is dropped");

    // A rolled-back launch that never took off leaves no guard behind.
    let mut launches = Launches::default();
    launches.wait(source, "nowhere".into(), [0.0; 2], None, [0.0; 4], None, None, 0.0, false);
    let asked = mounts(&mut launches);
    launches.miss(asked[0].0, "target_not_found", false);
    launches.update_placeholder_clearance(|_| VisibleRect::Missing, |_| false, 1.0);
    assert!(launches.recent_sources.is_empty());
}

#[test]
fn a_retarget_that_overlaps_the_receiver_again_resets_clearance_to_zero() {
    let (source, receiver) = (NodeId(1), NodeId(2));
    let mut launches = received_launch(source, receiver);
    let mounted = |id| id == receiver;
    // Disjoint presented frame starts the 120 ms return.
    launches.update_placeholder_clearance(seen([0.0, 0.0, 100.0, 40.0], [0.0, 44.0, 100.0, 84.0]), mounted, 0.12);
    assert_eq!(launches.recent_sources[0].cleared_at, Some(0.12));
    assert!(launches.placeholder_alpha(receiver, 0.16, false) > 0.0);
    // Mid-flight retarget brings the still-airborne bubble back within 4 pt of the editor.
    launches.update_placeholder_clearance(seen([0.0, 20.0, 100.0, 60.0], [0.0, 62.0, 100.0, 102.0]), mounted, 0.17);
    assert!(launches.recent_sources[0].cleared_at.is_none(), "re-overlap clears the stamp");
    assert_eq!(launches.placeholder_alpha(receiver, 0.17, false), 0.0, "alpha snaps back to 0 while overlapping");
    // Once it clears by 4 pt again, the 120 ms smoothstep restarts cleanly from 0.
    launches.update_placeholder_clearance(seen([0.0, 0.0, 100.0, 40.0], [0.0, 44.0, 100.0, 84.0]), mounted, 0.20);
    assert_eq!(launches.recent_sources[0].cleared_at, Some(0.20));
    assert!(launches.placeholder_alpha(receiver, 0.20, false) < 0.001);
    assert_eq!(launches.placeholder_alpha(receiver, 0.33, false), 1.0);
}
