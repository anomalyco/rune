#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::color::{Color, hex};
use crate::motion_gate::check::paint::{C_BORDER, C_FILL, C_GRADIENT};
use crate::render::Instance;
use crate::runtime::commit::memo_reuse;
use crate::runtime::paint::{helpers, pixel_snap};
use crate::{Anim, Curve, Cx, Easing, El, Env, Key, KeyEvent, Mods, Runtime, Tx, col, el, row};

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

fn idx_of<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some(key))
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
fn group_fill_and_border_replace_on_group_hover_and_transparent_overrides() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rest_f = hex("#3B63FB").unwrap();
        let grp_f = hex("#1E9E5A").unwrap();
        let rest_b = hex("#292929").unwrap();
        let grp_b = hex("#E8A317").unwrap();
        col().size(360.0, 120.0).child(
            row()
                .key("grp")
                .absolute(0.0, 0.0)
                .size(340.0, 60.0)
                .hover_group()
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .child(
                    // Solid rest -> group replacement.
                    el().key("solid")
                        .absolute(10.0, 10.0)
                        .size(60.0, 40.0)
                        .fill(rest_f)
                        .group_fill(grp_f)
                        .border(2.0, rest_b)
                        .group_border(grp_b),
                )
                .child(
                    // Transparent rest -> solid group fill/border.
                    el().key("quiet")
                        .absolute(80.0, 10.0)
                        .size(60.0, 40.0)
                        .fill(Color::TRANSPARENT)
                        .group_fill(Color::WHITE)
                        .border(1.0, Color::TRANSPARENT)
                        .group_border(grp_b),
                )
                .child(
                    // Solid rest -> TRANSPARENT group override emits nothing while hovered.
                    el().key("clear")
                        .absolute(150.0, 10.0)
                        .size(60.0, 40.0)
                        .fill(rest_f)
                        .group_fill(Color::TRANSPARENT)
                        .border(2.0, rest_b)
                        .group_border(Color::TRANSPARENT),
                )
                .child(
                    // Zero border width ignores group_border.
                    el().key("nobw")
                        .absolute(220.0, 10.0)
                        .size(60.0, 40.0)
                        .fill(Color::TRANSPARENT)
                        .group_border(grp_b),
                ),
        )
    }

    let rest_f = hex("#3B63FB").unwrap();
    let grp_f = hex("#1E9E5A").unwrap();
    let rest_b = hex("#292929").unwrap();
    let grp_b = hex("#E8A317").unwrap();

    for srgb in [false, true] {
        let mut rt = Runtime::new((), view, (360.0, 120.0), Env::new(true, 1.0));
        rt.set_srgb_blend(srgb);
        rt.frame(0.0);
        let commits = rt.stats.commits;
        let premul = |c: Color| if srgb { c.premul_srgb(1.0) } else { c.premul(1.0) };

        // Unhovered rest state.
        let solid = find_rect(&rt, 10.0, 10.0, 60.0).expect("solid at rest");
        assert!(approx4(solid.fill, premul(rest_f), 1e-4), "srgb={srgb} solid rest fill");
        assert!(approx4(solid.border, premul(rest_b), 1e-4), "srgb={srgb} solid rest border");
        assert!(find_rect(&rt, 80.0, 10.0, 60.0).is_none(), "srgb={srgb} quiet hidden at rest");
        let clear = find_rect(&rt, 150.0, 10.0, 60.0).expect("clear at rest");
        assert!(approx4(clear.fill, premul(rest_f), 1e-4));
        assert!(approx4(clear.border, premul(rest_b), 1e-4));
        assert!(find_rect(&rt, 220.0, 10.0, 60.0).is_none(), "srgb={srgb} nobw hidden at rest");

        // Hover empty space inside the group container (not directly over any child).
        rt.pointer_move(310.0, 30.0);
        rt.frame(DT);
        rt.frame(DT);

        let solid = find_rect(&rt, 10.0, 10.0, 60.0).expect("solid when group hovered");
        assert!(approx4(solid.fill, premul(grp_f), 1e-4), "srgb={srgb} solid group_fill");
        assert!(approx4(solid.border, premul(grp_b), 1e-4), "srgb={srgb} solid group_border");
        let quiet = find_rect(&rt, 80.0, 10.0, 60.0).expect("quiet when group hovered");
        assert!(approx4(quiet.fill, premul(Color::WHITE), 1e-4), "srgb={srgb} quiet group_fill");
        assert!(approx4(quiet.border, premul(grp_b), 1e-4), "srgb={srgb} quiet group_border");
        assert!(find_rect(&rt, 150.0, 10.0, 60.0).is_none(), "srgb={srgb} TRANSPARENT group overrides emit nothing");
        assert!(find_rect(&rt, 220.0, 10.0, 60.0).is_none(), "srgb={srgb} border_width 0 ignores group_border");

        // Pointer leaves group -> returns to rest with zero commits.
        rt.pointer_move(310.0, 100.0);
        rt.frame(DT);
        rt.frame(DT);
        let solid = find_rect(&rt, 10.0, 10.0, 60.0).expect("solid back at rest");
        assert!(approx4(solid.fill, premul(rest_f), 1e-4), "srgb={srgb} solid returns to rest fill");
        assert!(approx4(solid.border, premul(rest_b), 1e-4), "srgb={srgb} solid returns to rest border");
        assert!(find_rect(&rt, 80.0, 10.0, 60.0).is_none(), "srgb={srgb} quiet returns hidden");
        assert!(find_rect(&rt, 150.0, 10.0, 60.0).is_some(), "srgb={srgb} clear returns visible");
        assert_eq!(rt.stats.commits, commits, "srgb={srgb} zero view commits on group hover");
    }
}

#[test]
fn split_button_pattern_and_state_precedence() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let frame_c = hex("#6C7A89").unwrap();
        let div_c = hex("#8FA1B3").unwrap();
        let grp_f = hex("#223344").unwrap();
        let half_hov = hex("#335577").unwrap();
        let half_prs = hex("#112233").unwrap();
        let own_hov_b = hex("#AA44AA").unwrap();
        let own_prs_b = hex("#FF6600").unwrap();
        let focus_b = hex("#00E5FF").unwrap();
        col().size(300.0, 100.0).child(
            row()
                .key("split")
                .absolute(10.0, 10.0)
                .size(161.0, 36.0)
                .hover_group()
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .child(
                    el().key("primary")
                        .label("Primary")
                        .size(100.0, 36.0)
                        .focusable(true)
                        .fill(Color::TRANSPARENT)
                        .group_fill(grp_f)
                        .hover_fill(half_hov)
                        .press_fill(half_prs)
                        .border_sides([1.0, 0.0, 1.0, 1.0], Color::TRANSPARENT)
                        .group_border(frame_c)
                        .hover_border(own_hov_b)
                        .press_border(own_prs_b)
                        .focus_border(focus_b)
                        .hover_motion(Anim::INSTANT, Anim::INSTANT)
                        .press_motion(Anim::INSTANT, Anim::INSTANT)
                        .on_press(|_: &mut (), tx: &mut Tx| tx.live_only()),
                )
                .child(
                    el().key("divider")
                        .size(1.0, 36.0)
                        .fill(Color::TRANSPARENT)
                        .group_fill(div_c),
                )
                .child(
                    el().key("dropdown")
                        .label("Dropdown")
                        .size(60.0, 36.0)
                        .focusable(true)
                        .fill(Color::TRANSPARENT)
                        .hover_fill(half_hov)
                        .border_sides([1.0, 1.0, 1.0, 0.0], Color::TRANSPARENT)
                        .group_border(frame_c)
                        .hover_motion(Anim::INSTANT, Anim::INSTANT)
                        .on_press(|_: &mut (), tx: &mut Tx| tx.live_only()),
                ),
        )
    }

    let frame_c = hex("#6C7A89").unwrap();
    let div_c = hex("#8FA1B3").unwrap();
    let grp_f = hex("#223344").unwrap();
    let half_hov = hex("#335577").unwrap();
    let half_prs = hex("#112233").unwrap();
    let own_hov_b = hex("#AA44AA").unwrap();
    let own_prs_b = hex("#FF6600").unwrap();
    let focus_b = hex("#00E5FF").unwrap();

    let mut rt = Runtime::new((), view, (300.0, 100.0), Env::new(true, 1.0));
    rt.set_srgb_blend(false);
    rt.check_live_only(false);
    rt.frame(0.0);
    let commits = rt.stats.commits;

    // Rest: none painted.
    assert!(find_rect(&rt, 10.0, 10.0, 100.0).is_none());
    assert!(find_rect(&rt, 110.0, 10.0, 1.0).is_none());
    assert!(find_rect(&rt, 111.0, 10.0, 60.0).is_none());

    // Hover dropdown half: primary (hover_owner itself!) gets group_fill + group_border from
    // split (NOT its own hover_fill/hover_border); divider gets group_fill; dropdown gets own
    // hover_fill + group_border.
    rt.pointer_move(140.0, 28.0);
    rt.frame(DT);
    rt.frame(DT);
    let primary = find_rect(&rt, 10.0, 10.0, 100.0).expect("primary framed while dropdown hovered");
    let divider = find_rect(&rt, 110.0, 10.0, 1.0).expect("divider visible while dropdown hovered");
    let dropdown = find_rect(&rt, 111.0, 10.0, 60.0).expect("dropdown lit while hovered");
    assert!(approx4(primary.fill, grp_f.premul(1.0), 1e-4));
    assert!(approx4(primary.border, frame_c.premul(1.0), 1e-4));
    assert!(approx4(divider.fill, div_c.premul(1.0), 1e-4));
    assert!(approx4(dropdown.fill, half_hov.premul(1.0), 1e-4));
    assert!(approx4(dropdown.border, frame_c.premul(1.0), 1e-4));

    // Paint probe agrees with painted instances even on hover_owner children.
    let paints = rt.core().paints();
    let p_path = rt.core().tree.node(idx_of(&rt, "primary")).path.clone();
    let d_path = rt.core().tree.node(idx_of(&rt, "divider")).path.clone();
    let pp = &paints[&(p_path.to_string(), false)];
    let dp = &paints[&(d_path.to_string(), false)];
    assert!(approx4(pp.colors[C_FILL].premul(1.0), grp_f.premul(1.0), 1e-4));
    assert!(approx4(pp.colors[C_BORDER].premul(1.0), frame_c.premul(1.0), 1e-4));
    assert_eq!(pp.pointer[0], 1.0, "primary paint probe tracks group weight");
    assert!(approx4(dp.colors[C_FILL].premul(1.0), div_c.premul(1.0), 1e-4));
    assert_eq!(dp.pointer[0], 1.0, "divider paint probe tracks group weight");

    // Hover primary half: own hover_fill & hover_border override group_fill & group_border.
    rt.pointer_move(50.0, 28.0);
    rt.frame(DT);
    rt.frame(DT);
    let primary = find_rect(&rt, 10.0, 10.0, 100.0).unwrap();
    let dropdown = find_rect(&rt, 111.0, 10.0, 60.0).unwrap();
    assert!(approx4(primary.fill, half_hov.premul(1.0), 1e-4));
    assert!(approx4(primary.border, own_hov_b.premul(1.0), 1e-4));
    assert!(approx4(dropdown.fill, [0.0; 4], 1e-4));
    assert!(approx4(dropdown.border, frame_c.premul(1.0), 1e-4));
    assert_eq!(rt.stats.commits, commits, "split button hover never rebuilds view");

    // Press primary half: press_fill & press_border win over both group and hover.
    rt.pointer_down(50.0, 28.0);
    rt.frame(DT);
    let primary = find_rect(&rt, 10.0, 10.0, 100.0).unwrap();
    assert!(approx4(primary.fill, half_prs.premul(1.0), 1e-4));
    assert!(approx4(primary.border, own_prs_b.premul(1.0), 1e-4));
    rt.pointer_up(50.0, 28.0);
    rt.pointer_move(260.0, 80.0);
    rt.frame(DT);
    rt.frame(DT);

    // Pressing primary gave it pointer focus, so the first Tab moves keyboard focus to dropdown
    // (lighting the whole split hover_group with zero view commits).
    tab(&mut rt);
    rt.frame(DT);
    rt.frame(DT);
    assert_eq!(rt.focused_key().as_deref(), Some("dropdown"));
    let primary = find_rect(&rt, 10.0, 10.0, 100.0).unwrap();
    let divider = find_rect(&rt, 110.0, 10.0, 1.0).unwrap();
    let dropdown = find_rect(&rt, 111.0, 10.0, 60.0).unwrap();
    assert!(approx4(primary.fill, grp_f.premul(1.0), 1e-4));
    assert!(approx4(primary.border, frame_c.premul(1.0), 1e-4));
    assert!(approx4(divider.fill, div_c.premul(1.0), 1e-4));
    assert!(approx4(dropdown.border, frame_c.premul(1.0), 1e-4));

    // Second Tab wraps keyboard focus back to primary: focus_border beats group_border.
    tab(&mut rt);
    rt.frame(DT);
    rt.frame(DT);
    assert_eq!(rt.focused_key().as_deref(), Some("primary"));
    let primary = find_rect(&rt, 10.0, 10.0, 100.0).unwrap();
    let divider = find_rect(&rt, 110.0, 10.0, 1.0).unwrap();
    let dropdown = find_rect(&rt, 111.0, 10.0, 60.0).unwrap();
    assert!(approx4(primary.border, focus_b.premul(1.0), 1e-4), "focus_border beats group_border");
    assert!(approx4(primary.fill, grp_f.premul(1.0), 1e-4));
    assert!(approx4(divider.fill, div_c.premul(1.0), 1e-4));
    assert!(approx4(dropdown.border, frame_c.premul(1.0), 1e-4));
}

#[test]
fn nested_independent_hover_alone_and_shared_groups() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rest = hex("#202020").unwrap();
        let lit_a = hex("#E03E3E").unwrap();
        let lit_b = hex("#2A9D8F").unwrap();
        let lit_inner = hex("#F4A261").unwrap();
        let lit_shared = hex("#7B61FF").unwrap();
        col().size(400.0, 200.0)
            // Independent sibling group A with nested inner group and hover_alone child.
            .child(
                col().key("outer-a")
                    .absolute(0.0, 0.0)
                    .size(180.0, 120.0)
                    .hover_group()
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(
                        el().key("a-bar")
                            .absolute(10.0, 10.0)
                            .size(40.0, 20.0)
                            .fill(rest)
                            .group_fill(lit_a)
                            .border(1.0, rest)
                            .group_border(lit_a),
                    )
                    .child(
                        el().key("inner")
                            .absolute(10.0, 40.0)
                            .size(70.0, 40.0)
                            .hover_group()
                            .hover_motion(Anim::INSTANT, Anim::INSTANT)
                            .child(
                                el().key("inner-bar")
                                    .absolute(5.0, 5.0)
                                    .size(30.0, 20.0)
                                    .fill(rest)
                                    .group_fill(lit_inner),
                            ),
                    )
                    .child(
                        el().key("alone")
                            .absolute(100.0, 40.0)
                            .size(60.0, 40.0)
                            .hover_alone()
                            .fill(rest),
                    ),
            )
            // Independent sibling group B.
            .child(
                el().key("outer-b")
                    .absolute(200.0, 0.0)
                    .size(180.0, 120.0)
                    .hover_group()
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(
                        el().key("b-bar")
                            .absolute(10.0, 10.0)
                            .size(40.0, 20.0)
                            .fill(rest)
                            .group_fill(lit_b)
                            .border(1.0, rest)
                            .group_border(lit_b),
                    ),
            )
            // Shared non-nested peers.
            .child(
                el().key("peer-1")
                    .absolute(0.0, 140.0)
                    .size(80.0, 40.0)
                    .hover_group_shared("pair")
                    .hover_motion(Anim::INSTANT, Anim::INSTANT),
            )
            .child(
                el().key("peer-2")
                    .absolute(200.0, 140.0)
                    .size(80.0, 40.0)
                    .hover_group_shared("pair")
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(
                        el().key("peer-bar")
                            .absolute(10.0, 10.0)
                            .size(40.0, 20.0)
                            .fill(rest)
                            .group_fill(lit_shared),
                    ),
            )
    }

    let rest = hex("#202020").unwrap();
    let lit_a = hex("#E03E3E").unwrap();
    let lit_b = hex("#2A9D8F").unwrap();
    let lit_inner = hex("#F4A261").unwrap();
    let lit_shared = hex("#7B61FF").unwrap();

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);

    // Hover outer-a outside inner and alone -> only a-bar lights; inner-bar and b-bar stay at rest.
    rt.pointer_move(100.0, 15.0);
    rt.frame(DT);
    rt.frame(DT);
    assert!(approx4(find_rect(&rt, 10.0, 10.0, 40.0).unwrap().fill, lit_a.premul(1.0), 1e-4));
    assert!(approx4(find_rect(&rt, 10.0, 10.0, 40.0).unwrap().border, lit_a.premul(1.0), 1e-4));
    assert!(approx4(find_rect(&rt, 15.0, 45.0, 30.0).unwrap().fill, rest.premul(1.0), 1e-4), "inner group shadows outer");
    assert!(approx4(find_rect(&rt, 210.0, 10.0, 40.0).unwrap().fill, rest.premul(1.0), 1e-4), "sibling group B stays at rest");

    // Hover inner -> both outer-a and inner light.
    rt.pointer_move(30.0, 55.0);
    rt.frame(DT);
    rt.frame(DT);
    assert!(approx4(find_rect(&rt, 10.0, 10.0, 40.0).unwrap().fill, lit_a.premul(1.0), 1e-4));
    assert!(approx4(find_rect(&rt, 15.0, 45.0, 30.0).unwrap().fill, lit_inner.premul(1.0), 1e-4));

    // Hover hover_alone child -> outer-a rests again.
    rt.pointer_move(120.0, 55.0);
    rt.frame(DT);
    rt.frame(DT);
    assert!(approx4(find_rect(&rt, 10.0, 10.0, 40.0).unwrap().fill, rest.premul(1.0), 1e-4), "hover_alone turns outer group off");

    // Hover outer-b -> only b-bar lights.
    rt.pointer_move(250.0, 55.0);
    rt.frame(DT);
    rt.frame(DT);
    assert!(approx4(find_rect(&rt, 10.0, 10.0, 40.0).unwrap().fill, rest.premul(1.0), 1e-4));
    assert!(approx4(find_rect(&rt, 210.0, 10.0, 40.0).unwrap().fill, lit_b.premul(1.0), 1e-4));

    // Hover peer-1 -> peer-2's child lights via hover_group_shared.
    rt.pointer_move(40.0, 160.0);
    rt.frame(DT);
    rt.frame(DT);
    assert!(approx4(find_rect(&rt, 210.0, 150.0, 40.0).unwrap().fill, lit_shared.premul(1.0), 1e-4));
}

#[test]
fn group_motion_midpoint_fade_gradients_and_cache_invalidation() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let top = hex("#FF0044").unwrap();
        let bot = hex("#0044FF").unwrap();
        let solid_g = hex("#11AA66").unwrap();
        col().size(360.0, 140.0).child(
            row().key("grp")
                .absolute(0.0, 0.0)
                .size(340.0, 60.0)
                .hover_group()
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .child(
                    // Fades smoothly on its own group_motion curve from TRANSPARENT -> WHITE.
                    el().key("fader")
                        .absolute(10.0, 10.0)
                        .size(60.0, 40.0)
                        .fill(Color::TRANSPARENT)
                        .group_fill(Color::WHITE)
                        .group_motion(Curve::linear(0.2), Curve::linear(0.2)),
                )
                .child(
                    // Linear gradient + gradient border suppressed at full group hover.
                    el().key("grad")
                        .absolute(80.0, 10.0)
                        .size(60.0, 40.0)
                        .fill(Color::BLACK)
                        .gradient(top, bot)
                        .group_fill(solid_g)
                        .border_gradient(2.0, top, bot)
                        .group_border(solid_g),
                )
                .child(
                    // Radial gradient suppressed at full group hover.
                    el().key("rad")
                        .absolute(150.0, 10.0)
                        .size(60.0, 40.0)
                        .fill(Color::BLACK)
                        .radial_gradient([0.5, 0.5], 40.0, [(0.0, top), (1.0, bot)])
                        .group_fill(solid_g),
                )
                .child(
                    // Cached subtree containing instant group_motion child.
                    el().key("cached")
                        .absolute(220.0, 10.0)
                        .size(60.0, 40.0)
                        .cache()
                        .child(
                            el().key("cached-inner")
                                .size(60.0, 40.0)
                                .fill(Color::BLACK)
                                .group_fill(solid_g)
                                .group_motion(Anim::INSTANT, Anim::INSTANT),
                        ),
                ),
        )
    }

    let solid_g = hex("#11AA66").unwrap();
    let mut rt = Runtime::new((), view, (360.0, 140.0), Env::new(true, 1.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let sig_rest = cache_sig(&rt);
    assert!(rt.instances.iter().any(|i| (i.rect[0] - 80.0).abs() < 0.5 && i.kind() == Some(crate::render::Kind::Gradient)));
    assert!(rt.instances.iter().any(|i| (i.rect[0] - 150.0).abs() < 0.5 && i.kind() == Some(crate::render::Kind::Radial)));

    // Hover group: group track cuts immediately, fader fades linearly over 0.2 s.
    rt.pointer_move(310.0, 30.0);
    rt.frame(0.0);
    rt.frame(0.1);
    let mid = find_rect(&rt, 10.0, 10.0, 60.0).expect("fader midpoint");
    assert!(
        approx4(mid.fill, Color::WHITE.alpha(0.5).premul(1.0), 0.06),
        "group_fill midpoint fades cleanly without darkening RGB: {:?}",
        mid.fill
    );
    // Gradient & radial suppressed on instant group track; probe reports 0 gradient alpha.
    assert!(!rt.instances.iter().any(|i| (i.rect[0] - 80.0).abs() < 0.5 && i.kind() == Some(crate::render::Kind::Gradient)));
    assert!(!rt.instances.iter().any(|i| (i.rect[0] - 150.0).abs() < 0.5 && i.kind() == Some(crate::render::Kind::Radial)));
    let grad_rects: Vec<_> = rt.instances.iter()
        .filter(|i| (i.rect[0] - 80.0).abs() < 0.5 && i.kind() == Some(crate::render::Kind::Rect))
        .copied()
        .collect();
    assert!(grad_rects.iter().any(|i| approx4(i.fill, solid_g.premul(1.0), 1e-4)), "replacement group_fill painted");
    assert!(grad_rects.iter().any(|i| approx4(i.border, solid_g.premul(1.0), 1e-4)), "replacement group_border painted");
    let g_path = rt.core().tree.node(idx_of(&rt, "grad")).path.clone();
    assert_eq!(rt.core().paints()[&(g_path.to_string(), false)].colors[C_GRADIENT].a, 0.0);
    assert_ne!(cache_sig(&rt), sig_rest, ".cache() invalidates on outer group hover / group_motion");

    // Settle fader to 1.0.
    rt.frame(0.15);
    let full = find_rect(&rt, 10.0, 10.0, 60.0).unwrap();
    assert!(approx4(full.fill, Color::WHITE.premul(1.0), 1e-4));
}

#[test]
fn group_focus_within_lights_fill_and_border_with_paint_keep_parity() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rest = hex("#222222").unwrap();
        let lit = hex("#33CC88").unwrap();
        let edge = hex("#FFCC00").unwrap();
        let fade = Curve::tween(0.1, Easing::LINEAR);
        row().size(320.0, 120.0)
            .child(el().key("sidebar").size(60.0, 120.0).fill(rest))
            .child(
                col().key("main")
                    .size(260.0, 120.0)
                    .child(
                        // Pointer-only group: keyboard focus alone does not light P_HOVER,
                        // so group_focus_within("split") must drive sibling fill & border.
                        row().key("split")
                            .size(200.0, 40.0)
                            .hover_group_pointer()
                            .hover_motion(Anim::INSTANT, Anim::INSTANT)
                            .child(el().key("btn-a").size(60.0, 40.0).focusable(true).fill(rest))
                            .child(
                                el().key("div")
                                    .size(20.0, 40.0)
                                    .fill(rest)
                                    .group_fill(lit)
                                    .border(2.0, rest)
                                    .group_border(edge)
                                    .group_focus_within("split"),
                            )
                            .child(
                                el().key("div-motion")
                                    .size(20.0, 40.0)
                                    .fill(rest)
                                    .group_fill(lit)
                                    .group_focus_within("split")
                                    .group_motion(fade, fade),
                            ),
                    )
                    .child(el().key("outside").size(60.0, 40.0).focusable(true).fill(rest)),
            )
    }

    let rest = hex("#222222").unwrap();
    let lit = hex("#33CC88").unwrap();
    let edge = hex("#FFCC00").unwrap();

    let mut copy = Runtime::new((), view, (320.0, 120.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new((), view, (320.0, 120.0), Env::new(true, 1.0));
    copy.set_srgb_blend(false);
    fresh.set_srgb_blend(false);
    copy.core_mut().paint.keep.or_insert().force_copy = true;
    for rt in [&mut copy, &mut fresh] {
        rt.frame(0.0);
        rt.frame(DT);
    }

    // Tab onto btn-a -> div lights immediately via group_focus_within; PaintKeep matches fresh
    // while unrelated sidebar stays clean.
    for rt in [&mut copy, &mut fresh] {
        tab(rt);
        rt.frame(DT);
    }
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(DT);
    copy.frame(DT);
    assert_eq!(copy.focused_key().as_deref(), Some("btn-a"));
    assert!(copy.core().paint.keep.or_init().last_kept >= 1, "PaintKeep kept unchanged sibling nodes");
    assert_instances_eq(&copy, &fresh, "group_focus_within enter");
    let div = find_rect(&copy, 120.0, 0.0, 20.0).expect("div rect");
    assert!(approx4(div.fill, lit.premul(1.0), 1e-4));
    assert!(approx4(div.border, edge.premul(1.0), 1e-4));

    // Advance both runtimes so div-motion (0.1 s linear) settles to lit.
    for _ in 0..20 {
        copy.frame(DT);
        fresh.frame(DT);
    }
    let dm = find_rect(&copy, 140.0, 0.0, 20.0).expect("div-motion rect");
    assert!(approx4(dm.fill, lit.premul(1.0), 1e-4));

    // Tab to outside -> div immediately returns to rest; PaintKeep matches fresh.
    for rt in [&mut copy, &mut fresh] {
        tab(rt);
    }
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(DT);
    copy.frame(DT);
    assert_eq!(copy.focused_key().as_deref(), Some("outside"));
    let div = find_rect(&copy, 120.0, 0.0, 20.0).expect("div rect at rest");
    assert!(approx4(div.fill, rest.premul(1.0), 1e-4));
    assert!(approx4(div.border, rest.premul(1.0), 1e-4));
    assert_instances_eq(&copy, &fresh, "group_focus_within exit");
}

#[test]
fn group_fill_border_memo_reuse_helpers_and_size_invariants() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let a = hex("#112233").unwrap();
        let b = hex("#445566").unwrap();
        row().size(100.0, 40.0).child(
            el().key("both")
                .size(40.0, 40.0)
                .group_fill(a)
                .border(1.0, Color::TRANSPARENT)
                .group_border(b),
        )
    }

    let a = hex("#112233").unwrap();
    let b = hex("#445566").unwrap();

    let plain = el();
    let gf_a1 = el().group_fill(a);
    let gf_a2 = el().group_fill(a);
    let gf_b = el().group_fill(b);
    let gb_a1 = el().border(1.0, Color::TRANSPARENT).group_border(a);
    let gb_a2 = el().border(1.0, Color::TRANSPARENT).group_border(a);
    let gb_b = el().border(1.0, Color::TRANSPARENT).group_border(b);

    assert!(memo_reuse::same_visual(&gf_a1.vis, &gf_a2.vis));
    assert!(!memo_reuse::same_visual(&plain.vis, &gf_a1.vis));
    assert!(!memo_reuse::same_visual(&gf_a1.vis, &gf_b.vis));
    assert!(memo_reuse::same_visual(&gb_a1.vis, &gb_a2.vis));
    assert!(!memo_reuse::same_visual(&el().border(1.0, Color::TRANSPARENT).vis, &gb_a1.vis));
    assert!(!memo_reuse::same_visual(&gb_a1.vis, &gb_b.vis));

    // Pixel snap `frames` treats non-transparent group_fill/group_border as painted.
    assert!(!pixel_snap::frames(&plain.vis));
    assert!(pixel_snap::frames(&gf_a1.vis));
    assert!(!pixel_snap::frames(&el().group_fill(Color::TRANSPARENT).vis));
    assert!(pixel_snap::frames(&gb_a1.vis));
    assert!(!pixel_snap::frames(&el().group_border(a).vis), "zero border_width does not frame");

    // `own_paints` counts group_fill and group_border with non-zero alpha/width.
    let mut rt = Runtime::new((), view, (100.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(helpers::own_paints(rt.core().tree.node(idx_of(&rt, "both"))), 2);

    // Hot type size invariants.
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

fn seed_pixel_snap_glide<S: 'static>(rt: &mut Runtime<S>, id: rune_motion::NodeId) {
    let m = pixel_snap::Motion { by: [1.0, 0.0, 1.0, 0.0], rest: [0.0, 0.0, 10.0, 10.0], k: 1.0 };
    rt.core_mut().paint.pixel_snap.or_insert().glide(id, m, [1.0, 0.0, 11.0, 10.0], pixel_snap::RigidSnap::default(), None);
}

#[test]
fn resting_hidden_group_skips_snap_while_preserving_hits_focus_and_drawn() {
    struct State { clicks: usize }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 120.0).child(
            row().key("card").absolute(10.0, 10.0).size(280.0, 60.0)
                .hover_group().hover_motion(Anim::INSTANT, Anim::INSTANT).fill(Color::srgb_u8(24, 28, 36))
                .child(row().key("vis-bar").absolute(10.0, 15.0).size(40.0, 30.0).fill(Color::WHITE)
                    .child(el().key("vis-dot").size(10.0, 10.0).fill(Color::BLACK)))
                .child(row().key("hid-bar").absolute(70.0, 15.0).size(60.0, 30.0).fill(Color::WHITE)
                    .group_opacity(0.0, 1.0).group_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(el().key("hid-btn").size(40.0, 20.0).focusable(true)
                        .fill(Color::srgb_u8(60, 140, 240)).on_press(|st: &mut State| st.clicks += 1)))
                .child(row().key("hid-unframed").absolute(150.0, 15.0).size(50.0, 30.0)
                    .group_opacity(0.0, 1.0).group_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(el().key("hid-leaf").size(20.0, 20.0).fill(Color::WHITE))),
        )
    }

    let mut strict = Runtime::new(State { clicks: 0 }, view, (320.0, 120.0), Env::new(true, 1.5));
    let mut copy = Runtime::new(State { clicks: 0 }, view, (320.0, 120.0), Env::new(true, 1.5));
    let mut fresh = Runtime::new(State { clicks: 0 }, view, (320.0, 120.0), Env::new(true, 1.5));
    strict.set_paint_keep_strict(true);
    for rt in [&mut strict, &mut copy, &mut fresh] { rt.frame(0.0); }
    copy.core_mut().paint.keep.or_insert().force_copy = true;

    let (vis_bar, vis_dot) = (idx_of(&copy, "vis-bar"), idx_of(&copy, "vis-dot"));
    let (hid_bar, hid_btn) = (idx_of(&copy, "hid-bar"), idx_of(&copy, "hid-btn"));
    let (hid_unframed, hid_leaf) = (idx_of(&copy, "hid-unframed"), idx_of(&copy, "hid-leaf"));
    let id_of = |rt: &Runtime<State>, i| rt.core().tree.node(i).id;
    let btn_id = id_of(&copy, hid_btn);

    // Framed hidden parents keep `snap_parent` for centered children; unframed parents omit it.
    assert!(copy.core().paint.inh_cold_of(&copy.core().paint.inh_scratch[vis_bar]).snap_parent.is_some());
    assert!(copy.core().paint.inh_cold_of(&copy.core().paint.inh_scratch[hid_bar]).snap_parent.is_some());
    assert!(copy.core().paint.inh_cold_of(&copy.core().paint.inh_scratch[hid_unframed]).snap_parent.is_none());
    assert!(!copy.core().paint.inh_scratch[hid_bar].skip_paint());
    assert!(copy.core().paint.keep.or_init().recs[hid_bar].keep());
    assert_eq!(copy.core().paint.seen.get(hid_bar).copied(), Some(true));
    assert_eq!(copy.core().paint.seen.get(hid_btn).copied(), Some(true));
    let btn_drawn = copy.core().paint.drawn[hid_btn];
    assert!(btn_drawn[2] > 0.0 && btn_drawn[3] > 0.0);
    assert!(copy.core().hit.hits.iter().any(|&(id, r)| id == btn_id && r[2] > r[0] && r[3] > r[1]));

    // Force a second resting paint pass; PaintKeep stays byte-identical to fresh and reuses nodes.
    for rt in [&mut strict, &mut copy, &mut fresh] {
        if let Some(fast) = rt.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
    }
    strict.frame(DT);
    copy.frame(DT);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(DT);
    assert_eq!(strict.paint_keep_mismatches(), 0);
    assert!(copy.core().paint.keep.or_init().last_kept >= 1);
    assert_instances_eq(&copy, &fresh, "resting-hidden-group");
    assert_eq!(copy.core().paint.drawn, fresh.core().paint.drawn);
    assert_eq!(copy.core().hit.hits, fresh.core().hit.hits);

    // Seed glides to verify `at_rest_shifted` clears visible & snap-parent nodes, while skipping
    // hidden leaves and unframed hidden containers (leaving their seeded entries untouched).
    let (vd_id, hb_id, hu_id, hl_id) = (id_of(&copy, vis_dot), id_of(&copy, hid_bar), id_of(&copy, hid_unframed), id_of(&copy, hid_leaf));
    for id in [vd_id, hb_id, btn_id, hu_id, hl_id] { seed_pixel_snap_glide(&mut copy, id); }
    if let Some(fast) = copy.core_mut().paint.fast.get_mut() { fast.idle_stamp = None; }
    copy.core_mut().paint.keep.or_insert().off_once = true;
    copy.frame(DT);
    let ps = copy.core().paint.pixel_snap.or_init();
    assert!(!ps.node_gliding(vd_id), "visible leaf must run at_rest_shifted");
    assert!(!ps.node_gliding(hb_id), "framed hidden parent must run at_rest_shifted");
    assert!(ps.node_gliding(btn_id), "hidden leaf button must skip at_rest_shifted");
    assert!(ps.node_gliding(hu_id), "unframed hidden parent must skip at_rest_shifted");
    assert!(ps.node_gliding(hl_id), "hidden leaf must skip at_rest_shifted");

    // Same-frame press hits the hidden hover-reveal button; Tab focuses it when unhovered.
    let (cx, cy) = (btn_drawn[0] + btn_drawn[2] * 0.5, btn_drawn[1] + btn_drawn[3] * 0.5);
    copy.pointer_move(cx, cy);
    copy.pointer_down(cx, cy);
    copy.pointer_up(cx, cy);
    copy.frame(DT);
    assert_eq!(copy.state.clicks, 1);
    tab(&mut fresh);
    fresh.frame(DT);
    assert_eq!(fresh.focused_key().as_deref(), Some("hid-btn"));
}

#[test]
fn hidden_clipped_group_preserves_hit_clip_fade_and_rounded_mask() {
    struct State { hidden: bool, clicks: usize }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut round_bar = row().key("round-bar").absolute(20.0, 20.0).size(80.0, 30.0).clip_rounded(6.0)
            .child(el().key("round-btn").absolute(0.0, 0.0).size(120.0, 50.0).fill(Color::WHITE)
                .on_press(|st: &mut State| st.clicks += 1));
        let mut rect_bar = row().key("rect-bar").absolute(20.0, 70.0).size(80.0, 30.0).clip_soft(0.0)
            .child(el().key("rect-btn").absolute(0.0, 0.0).size(120.0, 50.0).fill(Color::WHITE)
                .on_press(|st: &mut State| st.clicks += 1));
        if s.hidden {
            round_bar = round_bar.group_opacity(0.0, 1.0).group_motion(Anim::INSTANT, Anim::INSTANT);
            rect_bar = rect_bar.group_opacity(0.0, 1.0).group_motion(Anim::INSTANT, Anim::INSTANT);
        }
        col().size(240.0, 160.0).hover_group().hover_motion(Anim::INSTANT, Anim::INSTANT)
            .clip_fade(4.0, 8.0, 4.0, 8.0).child(round_bar).child(rect_bar)
    }

    let mut hid = Runtime::new(State { hidden: true, clicks: 0 }, view, (240.0, 160.0), Env::new(true, 1.5));
    let mut vis = Runtime::new(State { hidden: false, clicks: 0 }, view, (240.0, 160.0), Env::new(true, 1.5));
    hid.frame(0.0);
    vis.frame(0.0);

    for key in ["round-bar", "round-btn", "rect-bar", "rect-btn"] {
        let (hh, vh) = (hid.core().paint.inh_scratch[idx_of(&hid, key)], vis.core().paint.inh_scratch[idx_of(&vis, key)]);
        assert_eq!(hid.core().paint.inh_clip_of(&hh).map(f32::to_bits), vis.core().paint.inh_clip_of(&vh).map(f32::to_bits), "{key}: clip");
        let (hc, vc) = (hid.core().paint.inh_cold_of(&hh), vis.core().paint.inh_cold_of(&vh));
        assert_eq!(hc.fade.map(f32::to_bits), vc.fade.map(f32::to_bits), "{key}: fade");
        assert_eq!(hc.fade_origin.map(f32::to_bits), vc.fade_origin.map(f32::to_bits), "{key}: fade_origin");
        assert_eq!(hc.rounded, vc.rounded, "{key}: rounded mask");
        assert_ne!(hc.fade, [0.0; 4], "{key}: expected non-zero inherited fade");
    }
    assert!(hid.core().paint.inh_cold_of(&hid.core().paint.inh_scratch[idx_of(&hid, "round-bar")]).rounded.is_some());

    let (rb_id, rcb_id) = (hid.core().tree.node(idx_of(&hid, "round-btn")).id, hid.core().tree.node(idx_of(&hid, "rect-btn")).id);
    assert_eq!(hid.core().hit.hits.iter().find(|&&(id, _)| id == rb_id).expect("round-btn").1, [20.0, 20.0, 100.0, 50.0]);
    assert_eq!(hid.core().hit.hits.iter().find(|&&(id, _)| id == rcb_id).expect("rect-btn").1, [20.0, 70.0, 100.0, 100.0]);

    hid.pointer_move(110.0, 35.0);
    hid.pointer_down(110.0, 35.0);
    hid.pointer_up(110.0, 35.0);
    hid.frame(DT);
    assert_eq!(hid.state.clicks, 0);
    hid.pointer_move(60.0, 35.0);
    hid.pointer_down(60.0, 35.0);
    hid.pointer_up(60.0, 35.0);
    hid.frame(DT);
    assert_eq!(hid.state.clicks, 1);
}

#[test]
fn hidden_cached_node_keeps_full_snap_and_cache_path() {
    struct State { hidden: bool, scale: f32 }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let o = if s.hidden { 0.0 } else { 1.0 };
        col().size(200.0, 120.0)
            .child(el().key("cached").size(80.0, 30.0).scale(s.scale).opacity(o).cache().fill(Color::WHITE))
            .child(el().key("plain").size(80.0, 30.0).opacity(o).fill(Color::WHITE))
    }

    let mut rt = Runtime::new(State { hidden: false, scale: 1.0 }, view, (200.0, 120.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    let (cached_id, plain_id) = (rt.core().tree.node(idx_of(&rt, "cached")).id, rt.core().tree.node(idx_of(&rt, "plain")).id);
    assert!(rt.core().paint.node_caches.or_init().contains_key(&cached_id));

    rt.update(|st, tx| { tx.instant(); st.hidden = true; });
    seed_pixel_snap_glide(&mut rt, cached_id);
    seed_pixel_snap_glide(&mut rt, plain_id);
    rt.frame(DT);
    assert!(!rt.core().paint.pixel_snap.or_init().node_gliding(cached_id), "hidden cached leaf must still snap");
    assert!(rt.core().paint.pixel_snap.or_init().node_gliding(plain_id), "hidden uncached leaf must skip snap");
    assert!(rt.core().instances.is_empty());

    rt.update(|st, tx| { tx.instant(); st.scale = 1.25; });
    rt.frame(DT);
    rt.update(|st, tx| { tx.instant(); st.hidden = false; });
    rt.frame(DT);
    assert!(!rt.core().instances.is_empty());
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn zero_opacity_loop_tracks_drawn_loops_and_passes_checked_step() {
    fn pulse_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 100.0).hover_group()
            .child(el().key("pulse").size(40.0, 40.0).fill(Color::WHITE)
                .looping(crate::LoopSpec::opacity(1.0, 0.0, 0.0, 1.0)))
            .child(el().key("hidden-loop").size(40.0, 40.0).fill(Color::WHITE).opacity(0.0)
                .looping(crate::LoopSpec::opacity(1.0, 0.0, 0.0, 1.0)))
            .child(el().key("hidden-leaf").size(20.0, 20.0).fill(Color::WHITE).group_opacity(0.0, 1.0))
    }
    let mut rt = Runtime::new((), pulse_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    assert!(rt.core().paint.keep.or_init().cycles.drawn_loops.contains(&idx_of(&rt, "pulse")));
    assert!(!rt.core().paint.keep.or_init().cycles.drawn_loops.contains(&idx_of(&rt, "hidden-loop")));
    assert!(find_rect(&rt, 0.0, 0.0, 40.0).is_none());
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert!(find_rect(&rt, 0.0, 0.0, 40.0).expect("pulse rect at peak").fill[3] > 0.9);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // An eligible stepped opacity cycle beside resting hidden nodes must execute checked loop steps.
    fn cycle_view(_: &(), _: &mut Cx<()>) -> El {
        let spec = crate::LoopSpec::cycle(crate::Cycle {
            period: 1.0, phase: 0.0, stops: &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)], still: 0.5, fps: 30.0,
        }).essential(true);
        col().size(160.0, 80.0).hover_group()
            .child(el().key("dot").size(8.0, 8.0).fill(Color::WHITE).a11y_hidden().looping(spec))
            .child(el().key("hidden-loop").size(8.0, 8.0).fill(Color::WHITE).opacity(0.0)
                .looping(crate::LoopSpec::opacity(1.0, 0.0, 0.0, 1.0)))
            .child(el().key("hidden-leaf").size(20.0, 20.0).fill(Color::WHITE).group_opacity(0.0, 1.0))
    }
    let mut checked = Runtime::new((), cycle_view, (160.0, 80.0), Env::new(true, 1.0));
    checked.set_system_reduced_motion(false);
    checked.frame(0.0);
    let mut ok_steps = 0usize;
    for _ in 0..4 {
        let dt = checked.wake_deadline().expect("cycle wake") - checked.clock;
        if let Ok((diffs, _)) = checked.loop_step_checked_headless(dt) {
            assert_eq!(diffs, 0, "loop_step_checked_headless diverged from ordinary frame");
            ok_steps += 1;
        }
    }
    assert!(ok_steps >= 1, "expected at least one checked loop step to succeed");
}
