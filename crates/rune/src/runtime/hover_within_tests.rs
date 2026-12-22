use super::*;
use crate::{col, el};
use crate::el::Cursor;

#[derive(Default)]
struct S { log: Vec<String>, late: bool, presses: usize }

fn log(name: &'static str) -> impl Fn(&mut S, bool, &mut Tx) + 'static {
    move |s: &mut S, on, _| s.log.push(format!("{name}{}", if on { "+" } else { "-" }))
}

fn view(s: &S, _: &mut Cx<S>) -> El {
    let inner = el().key("inner").absolute(10.0, 10.0).size(40.0, 40.0).fill(Color::WHITE)
        .cursor(Cursor::Pointer).on_press(|s: &mut S| s.presses += 1).on_hover_change(log("inner"));
    let mut root = col().w_full().h_full()
        .child(el().key("outer").absolute(10.0, 10.0).size(100.0, 100.0).on_hover_change(log("outer")).child(inner))
        .child(el().key("sib").absolute(150.0, 10.0).size(60.0, 60.0).fill(Color::WHITE).on_press(|s: &mut S| s.presses += 1).on_hover_change(log("sib")));
    if s.late {
        root = root.child(el().key("late").absolute(10.0, 150.0).size(40.0, 40.0).on_hover_change(log("late")));
    }
    root
}

fn step(rt: &mut Runtime<S>, t: &mut f64) -> Vec<String> {
    *t += 1.0 / 60.0;
    rt.frame(*t);
    std::mem::take(&mut rt.state.log)
}

#[test]
fn hover_within_enters_and_leaves_once_and_holds_still_while_the_pointer_rests() {
    let mut rt = Runtime::new(S::default(), view, (300.0, 240.0), Env::new(true, 2.0));
    let mut t = 0.0;
    rt.frame(t);
    rt.pointer_move(5.0, 5.0);
    assert!(step(&mut rt, &mut t).is_empty());

    rt.pointer_move(80.0, 80.0);
    assert_eq!(step(&mut rt, &mut t), ["outer+"]);
    assert_eq!(rt.core().pointer.hover_within.len(), 1);
    assert_eq!(rt.cursor(), Cursor::Default);

    rt.pointer_move(30.0, 30.0);
    assert_eq!(step(&mut rt, &mut t), ["inner+"]);
    let within = rt.core().pointer.hover_within.clone();
    assert_eq!(within.len(), 2);
    let hovered = rt.core().pointer.hovered.clone();
    assert!(hovered.as_deref().is_some_and(|p| p.ends_with("inner")), "{hovered:?}");
    assert_eq!(rt.cursor(), Cursor::Pointer);

    // Resting, or moving inside the same elements, changes nothing.
    for _ in 0..3 { assert!(step(&mut rt, &mut t).is_empty()); }
    rt.pointer_move(31.0, 31.0);
    assert!(step(&mut rt, &mut t).is_empty());
    assert_eq!(rt.core().pointer.hover_within, within);
    assert_eq!(rt.core().pointer.hovered, hovered);

    // Crossing to the sibling leaves both, in the order they were entered, then enters it.
    rt.pointer_move(170.0, 30.0);
    assert_eq!(step(&mut rt, &mut t), ["outer-", "inner-", "sib+"]);
    assert_eq!(rt.cursor(), Cursor::Default);

    // A press holds the pointer inside what it pressed until it lets go.
    rt.pointer_down(170.0, 30.0);
    assert!(step(&mut rt, &mut t).is_empty());
    rt.pointer_move(280.0, 200.0);
    assert!(step(&mut rt, &mut t).is_empty(), "the held press stays inside sib");
    rt.pointer_up(280.0, 200.0);
    assert_eq!(step(&mut rt, &mut t), ["sib-"]);
    assert!(rt.core().pointer.hover_within.is_empty());
    assert!(rt.core().pointer.hovered.is_none());
}

#[test]
fn elements_mounting_and_unmounting_under_a_still_pointer_hear_it() {
    let mut rt = Runtime::new(S::default(), view, (300.0, 240.0), Env::new(true, 2.0));
    let mut t = 0.0;
    rt.frame(t);
    rt.pointer_move(20.0, 160.0);
    assert!(step(&mut rt, &mut t).is_empty());
    rt.update(|s, _| s.late = true);
    let mut heard: Vec<String> = (0..3).flat_map(|_| step(&mut rt, &mut t)).collect();
    rt.pointer_move(21.0, 161.0);
    heard.extend(step(&mut rt, &mut t));
    assert_eq!(heard, ["late+"], "an element mounting under the pointer hears it enter once");
    for _ in 0..2 { assert!(step(&mut rt, &mut t).is_empty()); }
    rt.update(|s, _| s.late = false);
    let heard: Vec<String> = (0..3).flat_map(|_| step(&mut rt, &mut t)).collect();
    assert_eq!(heard, ["late-"], "one unmounting from under it hears it leave");

    // Hover still follows the pointer after commits renumbered the nodes.
    rt.pointer_move(30.0, 30.0);
    assert_eq!(step(&mut rt, &mut t), ["outer+", "inner+"]);
    assert_eq!(rt.cursor(), Cursor::Pointer);
    rt.update(|s, _| s.late = true);
    assert!(step(&mut rt, &mut t).is_empty(), "a commit elsewhere moves no hover");
    assert_eq!(rt.cursor(), Cursor::Pointer);
}

fn within_next_oracle(core: &RuntimeCore, top: Option<usize>) -> (Vec<usize>, Vec<usize>) {
    let mut inside = Vec::new();
    let mut entering = Vec::new();
    let captured = core.hover_captured_path();
    let has = |list: &[usize], path: &str| list.iter().any(|&j| core.tree.nodes[j].path == path);
    if let Some(top) = top {
        core.for_each_live_hit_id_oracle(|id| {
            if let Some((i, n)) = core.tree.node_index.get(&id).map(|&i| (i, &core.tree.nodes[i]))
                && core.allowed(i)
                && n.handlers.get().is_some_and(|h| h.on_hover_change.is_some())
                && core.node_holds(i, top)
                && !has(&inside, &n.path)
            {
                let already = core.pointer.hover_within.iter().any(|p| p == &n.path);
                if !core.capture_allows_within(i, captured, already) { return; }
                if !already { entering.push(i); }
                inside.push(i);
            }
        });
    }
    if !core.pointer.is_touch_input() && !core.pointer.is_touch_coasting() && core.press_retains_hover_capture() && let Some(captured) = core.pointer.press.path() {
        for path in &core.pointer.hover_within {
            if !has(&inside, path) && holds(path, captured)
                && let Some(i) = core.tree.find_path(path, |i| core.allowed(i) && !core.tree.nodes[i].handlers.hover_tracks_bounds)
            {
                inside.push(i);
            }
        }
    }
    (inside, entering)
}

fn assert_within_next_parity(core: &RuntimeCore, top: Option<usize>, label: &str) {
    let mut actual = Within::default();
    core.within_next(top, &mut actual);
    let (want_inside, want_entering) = within_next_oracle(core, top);
    assert_eq!(actual.inside, want_inside, "{label}: inside mismatch");
    assert_eq!(actual.entering, want_entering, "{label}: entering mismatch");
}

#[test]
fn hover_within_nested_ancestors_and_pointer_leave_parity() {
    fn nested_view(_: &S, _: &mut Cx<S>) -> El {
        let leaf = el().key("leaf").absolute(10.0, 10.0).size(30.0, 30.0).fill(Color::WHITE)
            .on_press(|s: &mut S| s.presses += 1)
            .on_hover_change(log("leaf"));
        let bounds = el().key("bounds").absolute(60.0, 10.0).size(30.0, 30.0).fill(Color::WHITE)
            .hover_tracks_bounds()
            .on_press(|s: &mut S| s.presses += 1)
            .on_hover_change(log("bounds"));
        let mid = el().key("mid").absolute(10.0, 10.0).size(110.0, 70.0)
            .on_hover_change(log("mid"))
            .child(leaf)
            .child(bounds);
        col().w_full().h_full().child(
            el().key("outer").absolute(10.0, 10.0).size(160.0, 120.0)
                .on_hover_change(log("outer"))
                .child(mid),
        )
    }

    let mut rt = Runtime::new(S::default(), nested_view, (240.0, 180.0), Env::new(true, 1.0));
    let mut t = 0.0;
    rt.frame(t);

    // Leaving while already empty emits nothing.
    rt.pointer_leave();
    assert!(step(&mut rt, &mut t).is_empty());

    // Enter all three nested ancestors at once in strict outer-to-inner order.
    rt.pointer_move(40.0, 40.0);
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "nested leaf");
    assert_eq!(step(&mut rt, &mut t), ["outer+", "mid+", "leaf+"]);

    // Move out of leaf into mid, then out of mid into outer.
    rt.pointer_move(115.0, 65.0);
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "nested mid");
    assert_eq!(step(&mut rt, &mut t), ["leaf-"]);
    rt.pointer_move(150.0, 110.0);
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "nested outer");
    assert_eq!(step(&mut rt, &mut t), ["mid-"]);

    // Uncaptured pointer_leave drains remaining ancestors in order.
    rt.pointer_move(40.0, 40.0);
    assert_eq!(step(&mut rt, &mut t), ["mid+", "leaf+"]);
    rt.pointer_leave();
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "uncaptured leave");
    assert_eq!(step(&mut rt, &mut t), ["outer-", "mid-", "leaf-"]);
    assert!(rt.core().pointer.hover_within.is_empty());

    // Held press on `bounds` (hover_tracks_bounds) leaves `bounds` on pointer_leave while
    // keeping holding ancestors until release.
    rt.pointer_move(95.0, 40.0);
    assert_eq!(step(&mut rt, &mut t), ["outer+", "mid+", "bounds+"]);
    rt.pointer_down(95.0, 40.0);
    assert!(step(&mut rt, &mut t).is_empty());
    rt.pointer_leave();
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "captured leave with bounds");
    assert_eq!(step(&mut rt, &mut t), ["bounds-"]);
    rt.pointer_up(220.0, 160.0);
    assert_eq!(step(&mut rt, &mut t), ["outer-", "mid-"]);
}

#[test]
fn hover_within_portals_match_full_scan_semantics() {
    const POPOVERS: crate::OverlayTarget = crate::OverlayTarget::new("popovers");

    fn portal_view(_: &S, _: &mut Cx<S>) -> El {
        let pop = el().key("pop").absolute(10.0, 10.0).size(80.0, 80.0).fill(Color::WHITE)
            .on_hover_change(log("pop"));
        let owner = el().key("owner").absolute(10.0, 10.0).size(80.0, 80.0).fill(Color::WHITE)
            .on_hover_change(log("owner"))
            .portal(POPOVERS, pop);
        let host = el().key("host").absolute(120.0, 10.0).size(140.0, 120.0)
            .overlay_target(POPOVERS)
            .on_hover_change(log("host"));
        col().w_full().h_full().child(owner).child(host)
    }

    let mut rt = Runtime::new(S::default(), portal_view, (300.0, 200.0), Env::new(true, 1.0));
    let mut t = 0.0;
    rt.frame(t);

    rt.pointer_move(40.0, 40.0);
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "portal owner");
    assert_eq!(step(&mut rt, &mut t), ["owner+"]);

    // Hovering the portaled child walks its physical host chain (`host -> pop`), not `owner`.
    rt.pointer_move(160.0, 50.0);
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "portal content");
    assert_eq!(step(&mut rt, &mut t), ["owner-", "host+", "pop+"]);

    rt.pointer_move(240.0, 110.0);
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "portal host only");
    assert_eq!(step(&mut rt, &mut t), ["pop-"]);

    rt.pointer_move(5.0, 180.0);
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "portal outside");
    assert_eq!(step(&mut rt, &mut t), ["host-"]);
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn hover_within_retained_layer_nested_and_repositioned_parity() {
    use crate::present::{PropertyUpdate, RetainedLayerId, RetainedLayerSpec};
    use rune_motion::Vec2;

    fn retained_view(_: &S, _: &mut Cx<S>) -> El {
        let ret_child = el().key("ret_child").absolute(10.0, 10.0).size(40.0, 30.0)
            .fill(Color::WHITE)
            .on_hover_change(log("ret_child"));
        let ret_parent = el().key("ret_parent").absolute(10.0, 10.0).size(100.0, 60.0)
            .fill(Color::WHITE)
            .hit()
            .on_hover_change(log("ret_parent"))
            .retained_layer(
                RetainedLayerSpec::new(RetainedLayerId(90))
                    .with_translation(Vec2::new(150.0, 40.0)),
            )
            .child(ret_child);
        col().w_full().h_full().child(
            el().key("outer").absolute(0.0, 0.0).size(400.0, 240.0)
                .on_hover_change(log("outer"))
                .child(ret_parent),
        )
    }

    let mut rt = Runtime::new(S::default(), retained_view, (400.0, 240.0), Env::new(true, 1.0));
    let mut t = 0.0;
    rt.frame(t);

    // Base (untranslated) coordinates only hit the non-retained `outer` container.
    rt.pointer_move(40.0, 35.0);
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "retained base coords");
    assert_eq!(step(&mut rt, &mut t), ["outer+"]);

    // Presented coordinates enter both retained ancestors in outer-to-inner order.
    rt.pointer_move(185.0, 75.0);
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "retained presented child");
    assert_eq!(step(&mut rt, &mut t), ["ret_parent+", "ret_child+"]);

    // Moving onto `ret_parent` outside `ret_child` leaves only `ret_child`.
    rt.pointer_move(240.0, 95.0);
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "retained presented parent");
    assert_eq!(step(&mut rt, &mut t), ["ret_child-"]);

    // Presenter-only translation update keeps `within_next` parity without view rebuild.
    assert!(rt.present_send_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(90),
        target: Vec2::new(220.0, 80.0),
        spring: None,
    }).is_some());
    rt.pointer_move(255.0, 115.0);
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "retained moved child");
    assert_eq!(step(&mut rt, &mut t), ["ret_child+"]);

    rt.pointer_leave();
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "retained leave");
    assert_eq!(step(&mut rt, &mut t), ["outer-", "ret_parent-", "ret_child-"]);
}

#[test]
fn hover_within_inert_disabled_pass_below_and_unhit_ancestor_parity() {
    fn masked_view(_: &S, _: &mut Cx<S>) -> El {
        let inert_box = el().key("inert_box").absolute(10.0, 10.0).size(60.0, 60.0)
            .fill(Color::WHITE).inert().on_hover_change(log("inert"));
        let disabled_box = el().key("disabled_box").absolute(90.0, 10.0).size(60.0, 60.0)
            .fill(Color::WHITE).disabled(true).on_hover_change(log("disabled"));
        let below = el().key("below").absolute(170.0, 10.0).size(60.0, 60.0)
            .fill(Color::WHITE).on_hover_change(log("below"));
        let cover = el().key("cover").absolute(170.0, 10.0).size(60.0, 60.0)
            .hover_passes_below().on_hover_change(log("cover"));
        let ghost_child = el().key("ghost_child").absolute(10.0, 10.0).size(50.0, 50.0)
            .fill(Color::WHITE).on_hover_change(log("ghost_child"));
        let ghost_parent = el().key("ghost_parent").absolute(10.0, 110.0).size(80.0, 80.0)
            .on_hover_change(log("ghost_parent")).child(ghost_child);
        col().w_full().h_full()
            .child(inert_box)
            .child(disabled_box)
            .child(below)
            .child(cover)
            .child(ghost_parent)
    }

    let mut rt = Runtime::new(S::default(), masked_view, (300.0, 220.0), Env::new(true, 1.0));
    let mut t = 0.0;
    rt.frame(t);

    rt.pointer_move(40.0, 40.0);
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "inert");
    assert!(step(&mut rt, &mut t).is_empty());

    rt.pointer_move(120.0, 40.0);
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "disabled");
    assert_eq!(step(&mut rt, &mut t), ["disabled+"]);

    rt.pointer_move(200.0, 40.0);
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "hover_passes_below");
    assert_eq!(step(&mut rt, &mut t), ["disabled-", "below+"]);

    // Drop `ghost_parent` from live `hit.hits` while keeping `ghost_child` live: the ancestor
    // walk must filter `ghost_parent` out identically to the full live-hit scan.
    let gp_id = rt.core().tree.nodes.iter().find(|n| n.path.ends_with("ghost_parent")).unwrap().id;
    rt.core_mut().hit.hits.retain(|&(id, _)| id != gp_id);
    rt.core_mut().hit.invalidate_grids();

    rt.pointer_move(40.0, 140.0);
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "unhit ancestor");
    assert!(
        rt.core().pointer.hover_within.iter().any(|p| p.ends_with("ghost_child"))
            && !rt.core().pointer.hover_within.iter().any(|p| p.ends_with("ghost_parent")),
        "hover_within must include only live hit ancestors: {:?}",
        rt.core().pointer.hover_within
    );
}

#[test]
fn hover_within_large_window_reuses_present_hits_cache_and_skips_unrelated_moves() {
    fn large_view(_: &S, _: &mut Cx<S>) -> El {
        let mut root = col().w_full().h_full();
        for i in 0..220usize {
            let x = (i % 22) as f32 * 10.0 + 2.0;
            let y = (i / 22) as f32 * 10.0 + 2.0;
            root = root.child(
                el().key(format!("b{i}")).absolute(x, y).size(8.0, 8.0)
                    .on_press(|s: &mut S| s.presses += 1),
            );
        }
        let inner = el().key("card_inner").absolute(10.0, 10.0).size(40.0, 40.0)
            .fill(Color::WHITE).on_hover_change(log("card_inner"));
        let mid = el().key("card_mid").absolute(10.0, 10.0).size(80.0, 80.0)
            .on_hover_change(log("card_mid")).child(inner);
        let outer = el().key("card_outer").absolute(260.0, 10.0).size(120.0, 120.0)
            .on_hover_change(log("card_outer")).child(mid);
        root.child(outer)
    }

    let mut rt = Runtime::new(S::default(), large_view, (420.0, 200.0), Env::new(true, 1.0));
    let mut t = 0.0;
    rt.frame(t);
    assert!(rt.core().hit.hits().len() >= 220, "expected >= 220 hits above GRID_THRESHOLD");

    // Moving across unrelated siblings never even builds the `present_hits` lookup set.
    for i in 0..20usize {
        let x = (i % 22) as f32 * 10.0 + 5.0;
        let y = (i / 22) as f32 * 10.0 + 5.0;
        rt.pointer_move(x, y);
        assert_within_next_parity(rt.core(), rt.core().pos_top(), "unrelated sibling");
    }
    assert_eq!(rt.core().present_hits_rebuilds(), 0, "unrelated moves must not build present_hits");
    assert!(step(&mut rt, &mut t).is_empty());

    // Moving repeatedly across nested `on_hover_change` nodes builds `present_hits` at most once.
    rt.pointer_move(290.0, 40.0);
    assert_within_next_parity(rt.core(), rt.core().pos_top(), "card_inner");
    assert_eq!(step(&mut rt, &mut t), ["card_outer+", "card_mid+", "card_inner+"]);
    for _ in 0..8 {
        rt.pointer_move(325.0, 75.0);
        assert_within_next_parity(rt.core(), rt.core().pos_top(), "card_mid");
        rt.pointer_move(360.0, 110.0);
        assert_within_next_parity(rt.core(), rt.core().pos_top(), "card_outer");
        rt.pointer_move(290.0, 40.0);
        assert_within_next_parity(rt.core(), rt.core().pos_top(), "card_inner repeat");
    }
    assert_eq!(rt.core().present_hits_rebuilds(), 1, "present_hits built once and reused across moves");

    let _ = step(&mut rt, &mut t);
    rt.pointer_leave();
    assert_eq!(step(&mut rt, &mut t), ["card_outer-", "card_mid-", "card_inner-"]);
    rt.rest();
    assert_eq!(rt.core().present_hits_rebuilds(), 0, "rest() drops HitGrids and present_hits");
}
