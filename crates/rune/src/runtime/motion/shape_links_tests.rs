use crate::el::PassiveShapeMode;
use crate::{Color, Cx, El, Env, Runtime, Spring, col, el};

const DT: f64 = 1.0 / 120.0;

type Canvases = Vec<(f32, El)>;

fn window(canvases: Canvases) -> Runtime<Canvases> {
    fn view(s: &Canvases, _: &mut Cx<Canvases>) -> El {
        let mut root = col().size(200.0, 120.0);
        for (i, (w, canvas)) in s.iter().enumerate() {
            root = root.child(col().key(format!("group-{i}")).size(200.0, 40.0)
                .child(el().key("anchor").size(*w, 5.0))
                .child(canvas.clone()));
        }
        root
    }
    let mut rt = Runtime::new(canvases, view, (200.0, 120.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    rt.core_mut().paint.passive_shape_mode = PassiveShapeMode::Hold;
    rt
}

fn bars(rt: &Runtime<Canvases>) -> Vec<[f32; 2]> {
    rt.core().instances.iter().map(|i| [i.rect[2], i.rect[3]]).collect()
}

fn bar(goal: f32) -> El {
    el().key("bar").size(200.0, 30.0).shape_between_morph(
        ["anchor".into()], goal, Spring::new(0.4, 0.0),
        |a, b, t| a + (b - a) * t,
        move |frames, pose, shape| {
            let w = frames.unwrap()[0][2] + pose.copied().unwrap_or(goal);
            // Distinguish the resting path from mix(a, b, 1).
            shape.rect([0.0, 0.0, w, if pose.is_some() { 6.0 } else { 9.0 }], Color::WHITE)
        },
    )
}

#[test]
fn quiet_frames_paint_isolated_progress_and_the_exact_landing() {
    let mut rt = window(vec![(10.0, bar(20.0))]);
    assert_eq!(bars(&rt), [[30.0, 9.0]]);
    let lists = rt.core_mut().node_lists();
    assert!(lists.live.is_empty() && lists.live_sources.is_empty());
    rt.update(|s, _| s[0].1 = bar(120.0));
    let mut widths = Vec::new();
    for _ in 0..150 {
        let more = rt.frame(DT);
        let [width, height] = bars(&rt)[0];
        if height == 6.0 { widths.push(width); }
        assert!(!rt.core().has_dirty_active_shape());
        if !more { break; }
    }
    widths.dedup();
    assert!(widths.len() > 5, "frozen quiet frames: {widths:?}");
    assert_eq!(bars(&rt), [[130.0, 9.0]]);
    let paints = rt.core().paint_count();
    assert!(!rt.frame(DT));
    assert_eq!(rt.core().paint_count(), paints);
}

#[test]
fn clones_keep_their_own_anchors_and_in_flight_sources_across_windows() {
    let shared = bar(80.0);
    let mut a = window(vec![(5.0, bar(10.0)), (25.0, bar(120.0))]);
    let mut b = window(vec![(45.0, shared.clone())]);
    a.update(|s, _| {
        s[0].1 = shared.clone();
        s[1].1 = shared.clone();
    });
    a.frame(0.0);
    assert_eq!(bars(&a), [[15.0, 6.0], [145.0, 6.0]]);
    a.frame(0.05);
    let moving = bars(&a);
    assert!((16.0..85.0).contains(&moving[0][0]));
    assert!((106.0..145.0).contains(&moving[1][0]));
    assert!(!b.frame(DT));
    assert_eq!(bars(&b), [[125.0, 9.0]]);
    a.update(|_, _| {});
    a.frame(0.0);
    assert_eq!(bars(&a), moving, "a rebuild must not restart either spring");
    a.update(|_, tx| tx.instant());
    a.frame(0.0);
    assert_eq!(bars(&a), [[85.0, 9.0], [105.0, 9.0]]);
    b.set_system_reduced_motion(true);
    b.update(|s, _| s[0].1 = bar(30.0));
    b.frame(DT);
    assert_eq!(bars(&b), [[75.0, 9.0]]);
}

#[test]
fn same_paint_retargets_do_not_resample_the_source() {
    fn path(goal: u32) -> El {
        el().key("bar").size(200.0, 30.0).shape_between_morph(
            [], goal, Spring::new(0.4, 0.0),
            |_, _, _| panic!("mix would insert knots into a route that never moved"),
            move |_, pose, shape| shape.rect([0.0, 0.0, *pose.unwrap_or(&goal) as f32, 4.0], Color::WHITE),
        )
    }
    let mut rt = window(vec![(10.0, path(20))]);
    for goal in [40, 80, 20] {
        rt.state[0].1 = path(goal);
        rt.commit(&rt.transaction());
    }
    assert!(!rt.frame(0.0));
    assert_eq!(bars(&rt), [[20.0, 4.0]]);
}

#[test]
fn peek_sees_the_same_pose_on_rebuild_reversal_and_interruption() {
    fn peek(rt: &Runtime<Canvases>) -> [f32; 2] {
        let core = rt.core();
        let node = &core.tree.nodes[core.tree.versioned_shape_nodes[0]];
        let shape = node.vis.resolve_shape([200.0, 30.0], 1.0, PassiveShapeMode::Peek).unwrap();
        let crate::shape::Op::Rect { rect, .. } = &shape.ops[0] else { panic!("expected bar") };
        [rect[2], rect[3]]
    }
    let mut rt = window(vec![(10.0, bar(20.0))]);
    rt.update(|s, _| s[0].1 = bar(120.0));
    rt.frame(0.0);
    rt.frame(0.05);
    let [mid, height] = peek(&rt);
    assert_eq!(height, 6.0);
    assert!((31.0..129.0).contains(&mid));
    for goal in [120.0, 20.0, 70.0] {
        rt.state[0].1 = bar(goal);
        rt.commit(&rt.transaction());
        let [width, h] = peek(&rt);
        assert_eq!(h, 6.0);
        assert!((width - mid).abs() < 0.0001, "retarget to {goal} jumped from {mid} to {width}");
        assert!(rt.core().has_dirty_active_shape(), "Peek must not acknowledge the new pose");
    }
    let mut tx = rt.transaction();
    tx.instant();
    rt.commit(&tx);
    assert_eq!(peek(&rt), [80.0, 9.0]);
}

#[test]
fn quiet_frames_follow_moving_anchors_without_a_morph() {
    let line = el().key("line").size(200.0, 20.0).shape_between(["anchor".into()], |frames, shape| {
        shape.rect([0.0, 0.0, frames.unwrap()[0][2], 4.0], Color::WHITE)
    });
    let mut rt = window(vec![(10.0, line.clone()), (70.0, line)]);
    assert_eq!(bars(&rt), [[10.0, 4.0], [70.0, 4.0]]);
    rt.update(|s, _| s[0].0 = 110.0);
    let mut saw_motion = false;
    for _ in 0..150 {
        let more = rt.frame(DT);
        let widths = bars(&rt);
        saw_motion |= (11.0..109.0).contains(&widths[0][0]);
        assert_eq!(widths[1], [70.0, 4.0]);
        if !more { break; }
    }
    assert!(saw_motion);
    assert_eq!(bars(&rt), [[110.0, 4.0], [70.0, 4.0]]);
}

fn replace_during_morph(replacement: El) {
    use super::props::P_SHAPE_MIX;

    let mut rt = window(vec![(10.0, bar(20.0))]);
    let id = rt.tree.nodes[rt.tree.versioned_shape_nodes[0]].id;
    rt.update(|s, _| s[0].1 = bar(120.0));
    rt.frame(0.0);
    rt.frame(0.05);
    assert!(rt.scene.store().is_animating(id, P_SHAPE_MIX));

    rt.update(|s, _| s[0].1 = replacement);
    let more = rt.frame(DT);
    assert!(rt.tree.node_index.contains_key(&id));
    assert!(!rt.scene.store().has(id, P_SHAPE_MIX), "unlinked canvas kept its track, more={more}");
    assert!(!more);
    assert_eq!(bars(&rt), [[40.0, 4.0]]);

    rt.update(|s, _| s[0].1 = bar(70.0));
    assert!(!rt.frame(DT));
    assert_eq!(bars(&rt), [[80.0, 9.0]]);
    rt.update(|s, _| s[0].1 = bar(90.0));
    assert!(rt.frame(0.0));
    assert_eq!(bars(&rt), [[80.0, 6.0]]);
}

#[test]
fn unlink_to_static_shape_cancels_the_morph() {
    let shape = crate::Shape::new().rect([0.0, 0.0, 40.0, 4.0], Color::WHITE);
    replace_during_morph(el().key("bar").size(200.0, 30.0).shape(shape));
}

#[test]
fn unlink_to_ordinary_builder_cancels_the_morph() {
    let canvas = el().key("bar").size(200.0, 30.0).shape_with(|_, _| {
        crate::Shape::new().rect([0.0, 0.0, 40.0, 4.0], Color::WHITE)
    });
    replace_during_morph(canvas);
}
