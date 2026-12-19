#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::color::{Color, hex};
use crate::motion_gate::check::paint::S_RADIUS;
use crate::render::{Instance, unpack_clip_radii};
use crate::runtime::Node;
use crate::runtime::commit::memo_reuse;
use crate::{
    Anim, Cx, El, Env, FrameSnapshot, Key, KeyEvent, Mods, PaintCommand, Runtime, Shadow, Tx, col,
    el, row,
};

const DT: f64 = 1.0 / 120.0;

fn approx4(a: [f32; 4], b: [f32; 4], tol: f32) -> bool {
    (0..4).all(|k| (a[k] - b[k]).abs() <= tol)
}

fn find_rect<S: 'static>(rt: &Runtime<S>, x: f32, y: f32, w: f32) -> Option<Instance> {
    rt.instances
        .iter()
        .find(|inst| {
            inst.kind() == Some(crate::render::Kind::Rect)
                && (inst.rect[0] - x).abs() < 0.5
                && (inst.rect[1] - y).abs() < 0.5
                && (inst.rect[2] - w).abs() < 0.5
        })
        .copied()
}

fn find_rect_at_all<S: 'static>(rt: &Runtime<S>, x: f32, y: f32, w: f32) -> Vec<Instance> {
    rt.instances
        .iter()
        .filter(|inst| {
            inst.kind() == Some(crate::render::Kind::Rect)
                && (inst.rect[0] - x).abs() < 0.5
                && (inst.rect[1] - y).abs() < 0.5
                && (inst.rect[2] - w).abs() < 0.5
        })
        .copied()
        .collect()
}

fn find_snapshot_fill_radii(snap: &FrameSnapshot, key: &str) -> [f32; 4] {
    snap.commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Fill { key: Some(k), role: "surface", shape, .. }
                if k.as_ref() == key =>
            {
                Some(shape.radii)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing snapshot Fill for {key:?}"))
}

fn find_snapshot_border_radii(snap: &FrameSnapshot, x: f32, y: f32, w: f32) -> [f32; 4] {
    snap.commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Border { shape, .. }
                if (shape.rect[0] - x).abs() < 0.5
                    && (shape.rect[1] - y).abs() < 0.5
                    && (shape.rect[2] - w).abs() < 0.5 =>
            {
                Some(shape.radii)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing snapshot Border at ({x}, {y}, {w})"))
}

fn idx_of<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node keyed {key:?}"))
}

fn tab<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
}

fn cache_sig<S: 'static>(rt: &Runtime<S>) -> [u32; 4] {
    rt.instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[3] == 1.0)
        .expect("cached layer marker")
        .uv
        .map(f32::to_bits)
}

fn assert_instances_eq<S: 'static>(copy: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&copy.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
        "{label}: PaintKeep instances differ from fresh paint",
    );
}

#[test]
fn hover_radius_switches_fill_border_shadows_and_snapshot_without_commit_layout_or_hit_change() {
    #[derive(Default)]
    struct State {
        clicks: usize,
    }

    fn view(_s: &State, _: &mut Cx<State>) -> El {
        let fill = hex("#3B63FB").unwrap();
        let border = hex("#1E293B").unwrap();
        let outer = Shadow {
            x: 0.0,
            y: 6.0,
            blur: 12.0,
            spread: 0.0,
            color: Color::BLACK.alpha(0.35),
            inset: false,
        };
        let inset = Shadow {
            x: 0.0,
            y: 2.0,
            blur: 4.0,
            spread: 0.0,
            color: Color::BLACK.alpha(0.25),
            inset: true,
        };
        col()
            .size(360.0, 200.0)
            .child(
                // Square rest -> rounded hover fill + border, with clickable hit-box.
                el().key("row_a")
                    .absolute(10.0, 10.0)
                    .size(100.0, 40.0)
                    .radius(0.0)
                    .fill(fill)
                    .border(2.0, border)
                    .hover_radius(12.0)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        s.clicks += 1;
                        tx.live_only();
                    }),
            )
            .child(
                // Rounded rest -> explicit 0.0 square override on hover.
                el().key("row_b")
                    .absolute(10.0, 70.0)
                    .size(100.0, 40.0)
                    .radius(10.0)
                    .fill(fill)
                    .border(1.0, border)
                    .hover_radius(0.0)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT),
            )
            .child(
                // Asymmetric corners + continuous curve -> uniform continuous hover radius.
                el().key("row_c")
                    .absolute(130.0, 10.0)
                    .size(80.0, 40.0)
                    .corners([8.0, 0.0, 0.0, 8.0])
                    .continuous_corners()
                    .fill(fill)
                    .hover_radius(14.0)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT),
            )
            .child(
                // Translucent box with outer + inset shadows following hover_radius.
                el().key("shadow_box")
                    .absolute(130.0, 70.0)
                    .size(100.0, 50.0)
                    .radius(2.0)
                    .fill(fill.alpha(0.5))
                    .border(2.0, border)
                    .box_shadow(outer)
                    .box_shadow(inset)
                    .hover_radius(14.0)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (360.0, 200.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.frame(0.0);
    let commits = rt.stats.commits;

    let rest_rect_a = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("row_a"))
        .expect("row_a element")
        .rect;
    let rest_hits = rt.core().hit.hits.clone();

    // Rest state checks.
    assert_eq!(find_rect(&rt, 10.0, 10.0, 100.0).unwrap().radii, [0.0; 4]);
    assert_eq!(find_rect(&rt, 10.0, 70.0, 100.0).unwrap().radii, [10.0; 4]);
    assert_eq!(find_rect(&rt, 130.0, 10.0, 80.0).unwrap().radii, [-8.0, 0.0, 0.0, -8.0]);
    let rest_sh = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Shadow)).copied().unwrap();
    let rest_in = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Inset)).copied().unwrap();
    assert!(approx4(rest_sh.radii, [2.0; 4], 1e-4));
    assert!(approx4(rest_in.radii, [0.0; 4], 1e-4));

    // observe_pointer requests repaint on enter/leave, not interior moves.
    assert!(rt.observe_pointer(50.0, 30.0), "entering hover_radius element requests repaint");
    rt.frame(DT);
    assert!(!rt.observe_pointer(60.0, 30.0), "interior move inside hover_radius element skips repaint");

    // Hover row_a: painted fill+border switch to 12.0 with zero commits, layout, or hit-box change.
    let hov_a = find_rect(&rt, 10.0, 10.0, 100.0).unwrap();
    assert_eq!(hov_a.radii, [12.0; 4]);
    assert_eq!(rt.stats.commits, commits, "hover_radius never rebuilds the view");
    let hov_rect_a = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("row_a"))
        .unwrap()
        .rect;
    assert_eq!(hov_rect_a, rest_rect_a, "hover_radius never changes layout rect");
    assert_eq!(rt.core().hit.hits, rest_hits, "hover_radius never changes hit-box");

    // Paint probe and FrameSnapshot both match the resolved 12.0 corner radius.
    let paints = rt.core().paints();
    let a_path = rt.core().tree.nodes[idx_of(&rt, "row_a")].path.clone();
    assert!((paints[&(a_path.to_string(), false)].sizes[S_RADIUS] - 12.0).abs() < 1e-4);
    let snap = rt.frame_snapshot(0.0).snapshot;
    assert_eq!(find_snapshot_fill_radii(&snap, "row_a"), [12.0; 4]);
    assert_eq!(find_snapshot_border_radii(&snap, 10.0, 10.0, 100.0), [12.0; 4]);

    // Clicking the outer corner pixel (inside the 12px visual cutout) still hits row_a's rect.
    rt.pointer_down(11.0, 11.0);
    rt.frame(DT);
    rt.pointer_up(11.0, 11.0);
    rt.frame(DT);
    assert_eq!(rt.state.clicks, 1, "corner pixel click still hits resting rectangular hit-box");
    assert_eq!(rt.stats.commits, commits);

    // Leave row_a: observe_pointer requests repaint and restores resting 0.0 radius.
    assert!(rt.observe_pointer(340.0, 180.0), "leaving hover_radius element requests repaint");
    rt.frame(DT);
    assert_eq!(find_rect(&rt, 10.0, 10.0, 100.0).unwrap().radii, [0.0; 4]);
    let snap_rest = rt.frame_snapshot(0.0).snapshot;
    assert_eq!(find_snapshot_fill_radii(&snap_rest, "row_a"), [0.0; 4]);
    assert_eq!(find_snapshot_border_radii(&snap_rest, 10.0, 10.0, 100.0), [0.0; 4]);

    // Hover row_b: explicit 0.0 override squares a rounded box and restores on leave.
    rt.pointer_move(50.0, 90.0);
    rt.frame(DT);
    assert_eq!(find_rect(&rt, 10.0, 70.0, 100.0).unwrap().radii, [0.0; 4]);
    rt.pointer_move(340.0, 180.0);
    rt.frame(DT);
    assert_eq!(find_rect(&rt, 10.0, 70.0, 100.0).unwrap().radii, [10.0; 4]);

    // Hover row_c: continuous corners negate hover_radius and restore asymmetric corners on leave.
    rt.pointer_move(170.0, 30.0);
    rt.frame(DT);
    assert_eq!(find_rect(&rt, 130.0, 10.0, 80.0).unwrap().radii, [-14.0; 4]);
    rt.pointer_move(340.0, 180.0);
    rt.frame(DT);
    assert_eq!(find_rect(&rt, 130.0, 10.0, 80.0).unwrap().radii, [-8.0, 0.0, 0.0, -8.0]);

    // Hover shadow_box: outer and inset shadow caster radii follow hover_radius (inset shrinks by border width).
    rt.pointer_move(170.0, 95.0);
    rt.frame(DT);
    let hov_sh = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Shadow)).copied().unwrap();
    let hov_in = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Inset)).copied().unwrap();
    assert!(approx4(hov_sh.radii, [14.0; 4], 1e-4), "outer shadow follows hover_radius: {:?}", hov_sh.radii);
    assert!(approx4(hov_in.radii, [12.0; 4], 1e-4), "inset shadow follows hover_radius minus border: {:?}", hov_in.radii);
    rt.pointer_move(340.0, 180.0);
    rt.frame(DT);
    let back_sh = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Shadow)).copied().unwrap();
    let back_in = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Inset)).copied().unwrap();
    assert!(approx4(back_sh.radii, [2.0; 4], 1e-4));
    assert!(approx4(back_in.radii, [0.0; 4], 1e-4));
    assert_eq!(rt.stats.commits, commits);
}

#[test]
fn group_radius_activates_on_group_hover_and_direct_hover_radius_wins() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let fill = hex("#2563EB").unwrap();
        let border = hex("#94A3B8").unwrap();
        col().size(300.0, 100.0).child(
            row()
                .key("grp")
                .absolute(10.0, 10.0)
                .size(220.0, 48.0)
                .hover_group()
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .child(
                    el().key("both")
                        .size(100.0, 48.0)
                        .fill(fill)
                        .border(2.0, border)
                        .radius(0.0)
                        .group_radius(6.0)
                        .hover_radius(14.0)
                        .hover_motion(Anim::INSTANT, Anim::INSTANT),
                )
                .child(
                    el().key("sibling")
                        .size(100.0, 48.0)
                        .fill(fill)
                        .border(1.0, border)
                        .radius(2.0)
                        .group_radius(10.0),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (300.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let commits = rt.stats.commits;

    // Rest state.
    assert_eq!(find_rect(&rt, 10.0, 10.0, 100.0).unwrap().radii, [0.0; 4]);
    assert_eq!(find_rect(&rt, 110.0, 10.0, 100.0).unwrap().radii, [2.0; 4]);

    // Hover sibling inside hover_group: both children get their group_radius (not direct hover_radius on "both").
    rt.pointer_move(160.0, 30.0);
    rt.frame(DT);
    assert_eq!(find_rect(&rt, 10.0, 10.0, 100.0).unwrap().radii, [6.0; 4]);
    assert_eq!(find_rect(&rt, 110.0, 10.0, 100.0).unwrap().radii, [10.0; 4]);
    let snap_grp = rt.frame_snapshot(0.0).snapshot;
    assert_eq!(find_snapshot_fill_radii(&snap_grp, "both"), [6.0; 4]);
    assert_eq!(find_snapshot_border_radii(&snap_grp, 10.0, 10.0, 100.0), [6.0; 4]);
    assert_eq!(find_snapshot_fill_radii(&snap_grp, "sibling"), [10.0; 4]);

    // Hover "both" directly: direct hover_radius (14.0) beats group_radius (6.0), sibling keeps 10.0.
    rt.pointer_move(50.0, 30.0);
    rt.frame(DT);
    assert_eq!(find_rect(&rt, 10.0, 10.0, 100.0).unwrap().radii, [14.0; 4]);
    assert_eq!(find_rect(&rt, 110.0, 10.0, 100.0).unwrap().radii, [10.0; 4]);
    let snap_direct = rt.frame_snapshot(0.0).snapshot;
    assert_eq!(find_snapshot_fill_radii(&snap_direct, "both"), [14.0; 4]);
    assert_eq!(find_snapshot_border_radii(&snap_direct, 10.0, 10.0, 100.0), [14.0; 4]);

    // Move back to sibling: "both" drops cleanly back to group_radius (6.0).
    rt.pointer_move(160.0, 30.0);
    rt.frame(DT);
    assert_eq!(find_rect(&rt, 10.0, 10.0, 100.0).unwrap().radii, [6.0; 4]);

    // Leave group completely: both restore resting radii with zero commits.
    rt.pointer_move(280.0, 80.0);
    rt.frame(DT);
    assert_eq!(find_rect(&rt, 10.0, 10.0, 100.0).unwrap().radii, [0.0; 4]);
    assert_eq!(find_rect(&rt, 110.0, 10.0, 100.0).unwrap().radii, [2.0; 4]);
    assert_eq!(rt.stats.commits, commits, "group_radius and hover_radius never rebuild the view");
}

#[test]
fn explicit_descendant_clip_is_unaffected_by_hover_and_group_radius() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let outer_c = hex("#334155").unwrap();
        let inner_c = hex("#F8FAFC").unwrap();
        row()
            .key("grp")
            .size(360.0, 100.0)
            .hover_group()
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .child(
                // Explicit rounded clip (4.0) with larger hover_radius (16.0).
                el().key("clip_round")
                    .absolute(10.0, 10.0)
                    .size(100.0, 60.0)
                    .radius(4.0)
                    .clip_rounded(4.0)
                    .fill(outer_c)
                    .hover_radius(16.0)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(el().key("inner_round").size(100.0, 60.0).fill(inner_c)),
            )
            .child(
                // Explicit rectangular clip with group_radius (14.0).
                el().key("clip_rect")
                    .absolute(130.0, 10.0)
                    .size(100.0, 60.0)
                    .radius(0.0)
                    .clip_soft(0.0)
                    .fill(outer_c)
                    .group_radius(14.0)
                    .child(el().key("inner_rect").size(100.0, 60.0).fill(inner_c)),
            )
    }

    let mut rt = Runtime::new((), view, (360.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let rest_round = find_rect_at_all(&rt, 10.0, 10.0, 100.0);
    assert_eq!(rest_round.len(), 2);
    assert_eq!(rest_round[0].radii, [4.0; 4]);
    assert_eq!(unpack_clip_radii(rest_round[1].fade[3]), [4.0; 4]);

    let rest_rect = find_rect_at_all(&rt, 130.0, 10.0, 100.0);
    assert_eq!(rest_rect.len(), 2);
    assert_eq!(rest_rect[0].radii, [0.0; 4]);
    assert_eq!(rest_rect[1].fade[3], 0);
    let rest_child_clip = rest_rect[1].clip;

    // Hover clip_round (also lights grp): painted fills change to 16.0 and 14.0,
    // while both descendants' explicit clips stay completely unchanged.
    rt.pointer_move(50.0, 35.0);
    rt.frame(DT);

    let hov_round = find_rect_at_all(&rt, 10.0, 10.0, 100.0);
    assert_eq!(hov_round.len(), 2);
    assert_eq!(hov_round[0].radii, [16.0; 4], "parent fill adopts hover_radius");
    assert_eq!(
        unpack_clip_radii(hov_round[1].fade[3]),
        [4.0; 4],
        "explicit clip_rounded on descendant must stay 4.0",
    );

    let hov_rect = find_rect_at_all(&rt, 130.0, 10.0, 100.0);
    assert_eq!(hov_rect.len(), 2);
    assert_eq!(hov_rect[0].radii, [14.0; 4], "group member fill adopts group_radius");
    assert_eq!(hov_rect[1].fade[3], 0, "explicit rectangular clip must remain unrounded");
    assert_eq!(hov_rect[1].clip, rest_child_clip, "explicit rectangular clip bounds must not change");
}

#[test]
fn paint_keep_cache_and_group_focus_within_parity() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let fill = hex("#1E40AF").unwrap();
        col()
            .size(300.0, 120.0)
            .child(
                row()
                    .key("cached_grp")
                    .absolute(0.0, 0.0)
                    .size(220.0, 48.0)
                    .cache()
                    .hover_group_pointer()
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(
                        el().key("btn")
                            .focusable(true)
                            .size(100.0, 48.0)
                            .fill(fill)
                            .radius(0.0)
                            .hover_radius(12.0)
                            .hover_motion(Anim::INSTANT, Anim::INSTANT)
                            .on_press(|_: &mut (), tx: &mut Tx| tx.live_only()),
                    )
                    .child(
                        el().key("badge")
                            .size(100.0, 48.0)
                            .fill(fill)
                            .radius(0.0)
                            .group_radius(10.0)
                            .group_focus_within("cached_grp"),
                    ),
            )
            .child(
                el().key("sidebar")
                    .absolute(240.0, 0.0)
                    .size(40.0, 48.0)
                    .fill(fill),
            )
            .child(
                el().key("outside")
                    .absolute(0.0, 70.0)
                    .focusable(true)
                    .size(60.0, 24.0)
                    .on_press(|_: &mut (), tx: &mut Tx| tx.live_only()),
            )
    }

    let mut copy = Runtime::new((), view, (300.0, 120.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new((), view, (300.0, 120.0), Env::new(true, 1.0));
    copy.set_full_keyboard_access(true);
    fresh.set_full_keyboard_access(true);
    copy.core_mut().paint.keep.or_insert().force_copy = true;
    for rt in [&mut copy, &mut fresh] {
        rt.frame(0.0);
        rt.frame(DT);
    }
    let sig_rest = cache_sig(&copy);

    // Pointer hover into cached hover_group invalidates .cache() and matches fresh paint bit-exactly.
    copy.pointer_move(50.0, 24.0);
    fresh.pointer_move(50.0, 24.0);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    copy.frame(DT);
    fresh.frame(DT);
    let sig_hov = cache_sig(&copy);
    assert_ne!(sig_hov, sig_rest, ".cache() invalidates when hover_radius/group_radius activate");
    assert!(copy.core().paint.keep.or_init().last_kept >= 1, "PaintKeep kept unchanged sibling nodes");
    assert_instances_eq(&copy, &fresh, "hover_radius + group_radius enter");

    // Pointer leave restores rest state and matches fresh paint bit-exactly.
    copy.pointer_move(280.0, 100.0);
    fresh.pointer_move(280.0, 100.0);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    copy.frame(DT);
    fresh.frame(DT);
    assert_eq!(cache_sig(&copy), sig_rest, ".cache() restores rest signature on leave");
    assert_instances_eq(&copy, &fresh, "hover_radius + group_radius leave");

    // Keyboard Tab focuses "btn" inside "cached_grp": group_focus_within lights "badge"'s group_radius.
    tab(&mut copy);
    tab(&mut fresh);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    copy.frame(DT);
    fresh.frame(DT);
    assert_eq!(copy.focused_key().as_deref(), Some("btn"));
    assert_ne!(cache_sig(&copy), sig_rest, ".cache() invalidates when group_focus_within lights group_radius");
    assert_eq!(find_rect(&copy, 100.0, 0.0, 100.0).unwrap().radii, [10.0; 4]);
    assert_instances_eq(&copy, &fresh, "group_focus_within group_radius enter");

    // Tab to "outside" clears group_focus_within and restores resting radius.
    tab(&mut copy);
    tab(&mut fresh);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    copy.frame(DT);
    fresh.frame(DT);
    assert_eq!(copy.focused_key().as_deref(), Some("outside"));
    assert_eq!(find_rect(&copy, 100.0, 0.0, 100.0).unwrap().radii, [0.0; 4]);
    assert_instances_eq(&copy, &fresh, "group_focus_within group_radius exit");
}

#[test]
fn sanitization_memo_equality_and_size_invariants() {
    for bad in [-4.0, -0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let h = el().hover_radius(bad);
        let g = el().group_radius(bad);
        assert_eq!(h.vis.hover_radius.map(f32::to_bits), Some(0.0f32.to_bits()));
        assert_eq!(g.vis.group_radius.map(f32::to_bits), Some(0.0f32.to_bits()));
    }

    let plain = el();
    assert!(memo_reuse::same_visual(&el().hover_radius(8.0).vis, &el().hover_radius(8.0).vis));
    assert!(!memo_reuse::same_visual(&plain.vis, &el().hover_radius(0.0).vis));
    assert!(!memo_reuse::same_visual(&el().hover_radius(4.0).vis, &el().hover_radius(8.0).vis));
    assert!(memo_reuse::same_visual(&el().group_radius(6.0).vis, &el().group_radius(6.0).vis));
    assert!(!memo_reuse::same_visual(&plain.vis, &el().group_radius(0.0).vis));
    assert!(!memo_reuse::same_visual(&el().group_radius(6.0).vis, &el().group_radius(12.0).vis));

    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert!(std::mem::size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes");
}