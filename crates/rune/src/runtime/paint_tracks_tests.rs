use super::*;
use crate::{col, el, text};

struct State { dark: bool }

fn view(s: &State, _: &mut Cx<State>) -> El {
    let (bg, fg) = if s.dark { (Color::BLACK, Color::WHITE) } else { (Color::WHITE, Color::BLACK) };
    col().w_full().h_full().fill(bg).children((0..12).map(|i| {
        el().key(format!("row-{i}")).w_full().h(20.0).fill(bg).radius(4.0).opacity(0.9)
            .border(1.0, fg).shadow(2.0, 6.0, fg).outline(1.0, 1.0, fg)
            .hover(fg.alpha(0.1)).press(fg.alpha(0.2)).press_scale(0.97)
            .child(text(format!("row {i}")).color(fg))
            .child(el().w(8.0).h(8.0).gradient(bg, fg))
    }))
}

fn settled(dark: bool) -> Runtime<State> {
    let mut rt = Runtime::new(State { dark }, view, (200.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut n = 0;
    while n < 240 && rt.frame(1.0 / 120.0) { n += 1; }
    rt.scene.frame();
    rt
}

fn row(rt: &Runtime<State>) -> &Node {
    rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("row-3")).unwrap()
}

fn label(rt: &Runtime<State>) -> &Node {
    let row = rt.tree.find_slot(|n| n.key.as_deref() == Some("row-3")).unwrap();
    rt.tree.iter_nodes().find(|n| n.parent() == Some(row) && n.text().is_some()).unwrap()
}

#[test]
fn a_static_tree_keeps_no_motion_tracks() {
    let mut rt = settled(false);
    assert_eq!(rt.scene.store().track_len(), 0, "nothing here has moved");
    rt.invalidate();
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.scene.store().track_len(), 0, "an unchanged rebuild makes none either");
}

#[test]
fn an_unchanged_commit_leaves_the_scene_clean() {
    let mut rt = settled(false);
    let tx = rt.transaction();
    rt.commit(&tx);
    assert!(rt.scene.frame().changed.is_empty(), "no node presents again");
}

#[test]
fn a_first_colour_change_still_crossfades_from_the_drawn_colour() {
    let mut rt = settled(false);
    rt.update(|s, _| s.dark = true);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    let n = row(&rt);
    let fill = rt.color(n.id, P_FILL, n.vis.fill);
    assert!(fill.r < 1.0 && fill.r > 0.0, "the fill is between white and black: {fill:?}");
    let l = label(&rt);
    let text = rt.color(l.id, P_TEXT, l.text().unwrap().color);
    assert!(text.r > 0.0 && text.r < 1.0, "the text is between black and white: {text:?}");
    let border = rt.color(n.id, P_BORDER, n.vis.border());
    assert!(border.r > 0.0 && border.r < 1.0, "the border is between black and white: {border:?}");
    let shadow = rt.color(n.id, P_SHADOWS[0], n.vis.shadows[0].color);
    assert!(shadow.r > 0.0 && shadow.r < 1.0, "the shadow is between black and white: {shadow:?}");
    let mut k = 0;
    while k < 240 && rt.frame(1.0 / 120.0) { k += 1; }
    let n = row(&rt);
    assert_eq!(rt.color(n.id, P_FILL, n.vis.fill), Color::BLACK);
    assert_eq!(rt.color(n.id, P_BORDER, n.vis.border()), Color::WHITE);
}

#[test]
fn an_instant_colour_change_lands_without_a_track() {
    let mut rt = settled(false);
    rt.update(|s, tx| { s.dark = true; tx.instant(); });
    rt.frame(1.0 / 120.0);
    let n = row(&rt);
    assert_eq!(rt.color(n.id, P_FILL, n.vis.fill), Color::BLACK);
    assert_eq!(rt.scene.store().track_len(), 0);
}

#[test]
fn rebuilding_reuses_node_paths_and_restores_on_layout_retry() {
    #[derive(Default)]
    struct RetryState { open: bool, tick: u32 }
    fn retry_view(s: &RetryState, cx: &mut Cx<RetryState>) -> El {
        let measured = cx.layout_size("box").map_or(10.0, |[w, _]| w * 0.5);
        let mut sheet = crate::row().key("sheet").w(60.0).h(40.0);
        if s.open {
            sheet = sheet
                .child(el().key("btn").w(30.0).h(20.0).focusable(true))
                .child(el().size(0.0, 0.0).focus_return("anchor"));
        }
        col().w_full().h_full()
            .child(el().key("box").w(if s.tick == 0 { 80.0 } else { 120.0 }).h(measured).child(text(format!("{}", s.tick))))
            .child(el().key("anchor").w(40.0).h(20.0).focusable(true))
            .child(sheet)
    }
    let mut rt = Runtime::new(RetryState { open: true, tick: 0 }, retry_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let ptr0 = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("anchor")).unwrap().path.as_ptr();
    rt.invalidate();
    rt.frame(1.0 / 120.0);
    let ptr1 = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("anchor")).unwrap().path.as_ptr();
    assert_eq!(ptr0, ptr1, "steady-state rebuild moves the previous commit's path String in place");

    // Trigger both a layout-read settle retry (`tick = 1` changes `box` width) and `return_focus_to`
    // under `sheet` (whose own path was moved on the previous commit).
    let btn_path = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("btn")).unwrap().path.clone();
    rt.kbd.focus.focus = crate::runtime::focus_machine::Focus::On { path: btn_path.to_string(), hovered: false, from: None };
    rt.update(|s, _| { s.open = false; s.tick = 1; });
    rt.frame(1.0 / 120.0);
    let anchor_path = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("anchor")).unwrap().path.clone();
    assert_eq!(rt.kbd.focus.path(), Some(anchor_path.as_str()));
}

#[test]
fn changing_one_sibling_skips_resting_siblings_without_drift() {
    struct SibState { active: usize }
    fn sib_view(s: &SibState, _: &mut Cx<SibState>) -> El {
        col().w_full().h_full().children((0..8).map(|i| {
            let fg = if i == s.active { Color::WHITE } else { Color::BLACK };
            el().key(format!("r-{i}")).w_full().h(20.0).fill(fg).hover(fg.alpha(0.2)).focusable(true)
                .child(text(format!("item {i}")).color(fg))
        }))
    }
    let mut rt = Runtime::new(SibState { active: 0 }, sib_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}
    rt.pointer_move(20.0, 70.0); // hover row 3
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}

    rt.update(|s, _| s.active = 5);
    rt.frame(1.0 / 120.0);
    let r5 = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("r-5")).unwrap().id;
    let r2 = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("r-2")).unwrap().id;
    assert!(rt.scene.store().is_node_animating(r5), "changed sibling animates its colour");
    assert!(!rt.scene.store().is_node_animating(r2), "unchanged sibling stays at rest with no track");
    while rt.frame(1.0 / 120.0) {}

    let mut fresh = Runtime::new(SibState { active: 5 }, sib_view, (200.0, 200.0), Env::new(true, 1.0));
    fresh.frame(0.0);
    while fresh.frame(1.0 / 120.0) {}
    for k in 0..8 {
        let key = format!("r-{k}");
        let na = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some(key.as_str())).unwrap();
        let nb = fresh.tree.iter_nodes().find(|n| n.key.as_deref() == Some(key.as_str())).unwrap();
        assert_eq!(rt.color(na.id, P_FILL, na.vis.fill), fresh.color(nb.id, P_FILL, nb.vis.fill));
    }
}

#[test]
fn finder_reuses_map_across_rewinds_and_resets_across_commits() {
    struct ListState { ids: Vec<u32> }
    fn list_view(s: &ListState, _: &mut Cx<ListState>) -> El {
        col().w_full().h_full().children(s.ids.iter().map(|&k| {
            el().key(format!("k-{k}")).w_full().h(16.0).fill(Color::WHITE)
        }))
    }
    let mut rt = Runtime::new(ListState { ids: (0..200).collect() }, list_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut finder = Finder::default();

    // Commit 1: an out-of-step lookup builds the map once; rewinding reuses it without rebuilding.
    let old1_first = rt.tree.node(1).id;
    let old1_last = rt.tree.node(200).id;
    assert_eq!(finder.find_in_tree(&rt.tree, old1_last), Some(200));
    assert_eq!(finder.map_builds(), 1);
    finder.rewind();
    assert_eq!(finder.find_in_tree(&rt.tree, old1_last), Some(200));
    assert_eq!(finder.find_in_tree(&rt.tree, old1_first), Some(1));
    assert_eq!(finder.find_in_tree(&rt.tree, NodeId(u64::MAX)), None);
    assert_eq!(finder.map_builds(), 1, "rewind reuses the same map within one commit");
    let cap_large = finder.map_capacity();
    assert!(cap_large >= rt.tree.live_len());

    // Commit 2 (similar size, reversed order): `reset()` clears stale entries and reuses allocation.
    let removed_id = old1_first;
    rt.update(|s, tx| {
        s.ids = (1..200).rev().collect();
        tx.instant();
    });
    rt.frame(1.0 / 120.0);
    finder.reset();
    assert_eq!(finder.find_in_tree(&rt.tree, removed_id), None, "stale id from commit 1 is gone");
    assert_eq!(finder.map_builds(), 2);
    assert_eq!(finder.map_capacity(), cap_large, "bucket capacity reused across same-sized commits");
    for (idx, n) in rt.tree.walk_nodes() {
        assert_eq!(finder.find_in_tree(&rt.tree, n.id), Some(idx));
    }

    // Commit 3 (much smaller tree): rebuilding shrinks sparse >4x capacity automatically.
    rt.update(|s, tx| {
        s.ids = vec![10, 20];
        tx.instant();
    });
    rt.frame(1.0 / 120.0);
    finder.reset();
    let tail = rt.tree.iter_nodes().last().unwrap().id;
    assert_eq!(finder.find_in_tree(&rt.tree, tail), Some(rt.tree.live_len() - 1));
    assert!(finder.map_capacity() < cap_large, "sparse capacity shrank from {cap_large} to {}", finder.map_capacity());
}

#[test]
fn fold_limit_uses_old_nodes_index_when_node_index_shifted() {
    struct FoldState { prefix: usize }
    fn fold_view(s: &FoldState, _: &mut Cx<FoldState>) -> El {
        let mut list = col().key("stack").w(200.0).h_full().growth(crate::GrowthSpec::default());
        for i in 0..s.prefix {
            list = list.child(el().key(format!("pre-{i}")).w_full().h(40.0).fill(Color::WHITE));
        }
        list = list.child(el().key("target").w_full().h(60.0).fill(Color::WHITE).fold_glide(Spring::new(0.18, 0.0)));
        col().w_full().h_full().child(list)
    }
    let mut rt = Runtime::new(FoldState { prefix: 1 }, fold_view, (200.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let old_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("target")).unwrap();
    let target_id = rt.tree.node(old_idx).id;
    let mut finder = Finder::default();
    let expected = rt.core().fold_limit(target_id, old_idx, false, &mut finder);
    assert!(expected.is_finite(), "drawn target has finite fold_limit: {expected}");

    // Simulate the mid-apply state where `node_index` points to a shifted index (> old_nodes.len())
    // while `tree.nodes` and `paint.drawn` still hold the previous commit.
    let shifted_hint = rt.tree.live_len() + 5;
    rt.tree.node_index.insert(target_id, shifted_hint);
    let mut finder2 = Finder::default();
    let actual = rt.core().fold_limit(target_id, shifted_hint, false, &mut finder2);
    assert_eq!(actual, expected, "fold_limit must look up old_nodes, not shifted new node_index");
}

struct ShadowFadeState {
    shadows: Vec<crate::Shadow>,
    reduced_motion: bool,
    card_x: f32,
}

fn shadow_fade_view(s: &ShadowFadeState, cx: &mut Cx<ShadowFadeState>) -> El {
    cx.reduced_motion(s.reduced_motion);
    let mut card = el()
        .key("card")
        .absolute(s.card_x, 20.0)
        .size(80.0, 40.0)
        .fill(Color::WHITE.alpha(0.5));
    for &sh in &s.shadows {
        card = card.box_shadow(sh);
    }
    el().size(200.0, 120.0).child(card)
}

fn shadow_instances(rt: &Runtime<ShadowFadeState>, kind: f32) -> Vec<&Instance> {
    rt.instances.iter().filter(|i| i.kind() == crate::render::Kind::from_f32(kind)).collect()
}

fn settle_shadow_rt(rt: &mut Runtime<ShadowFadeState>) -> usize {
    let mut frames = 0;
    while frames < 360 && rt.frame(1.0 / 120.0) {
        frames += 1;
    }
    frames
}

#[test]
fn adding_a_box_shadow_on_a_staying_element_fades_in_at_its_own_geometry() {
    let target = crate::Shadow {
        x: 3.0,
        y: 4.0,
        blur: 10.0,
        spread: 0.0,
        color: Color { r: 0.8, g: 0.2, b: 0.1, a: 0.5 },
        inset: false,
    };
    let mut rt = Runtime::new(
        ShadowFadeState { shadows: Vec::new(), reduced_motion: false, card_x: 20.0 },
        shadow_fade_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle_shadow_rt(&mut rt);
    assert_eq!(rt.scene.store().track_len(), 0);
    assert!(shadow_instances(&rt, KIND_SHADOW).is_empty());

    rt.update(|s, _| s.shadows.push(target));
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);

    let pose = rt.presented_pose("card").expect("card pose");
    assert_eq!(pose.shadows().len(), 1);
    let mid = pose.shadows()[0];
    assert!(mid.color.a > 0.0 && mid.color.a < 0.5, "added shadow fades in: {mid:?}");
    assert!(mid.color.r > mid.color.g && mid.color.g > mid.color.b, "keeps its own hue: {mid:?}");
    assert_eq!((mid.x, mid.y, mid.blur, mid.spread, mid.inset), (3.0, 4.0, 10.0, 0.0, false));

    let insts_f2 = shadow_instances(&rt, KIND_SHADOW);
    assert_eq!(insts_f2.len(), 1);
    let alpha_f2 = insts_f2[0].fill[3];
    assert!(alpha_f2 > 0.0 && alpha_f2 < 0.5, "emitted shadow alpha fades: {alpha_f2}");
    assert!((insts_f2[0].params[2] - 5.0).abs() < 1e-4, "blur stays at target (half-blur = 5.0)");

    // Paint keep must not serve a stale cached shadow instance on subsequent fade frames.
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    let alpha_f4 = shadow_instances(&rt, KIND_SHADOW)[0].fill[3];
    assert!(alpha_f4 > alpha_f2, "emitted alpha advances across frames: {alpha_f2} -> {alpha_f4}");

    let frames = settle_shadow_rt(&mut rt);
    assert!(frames < 360, "fade-in must settle");
    assert!(!rt.animating);
    assert!(!rt.frame(1.0 / 120.0), "settled shadow produces zero idle wakes");
    let end = rt.presented_pose("card").unwrap().shadows()[0];
    assert!((end.color.a - 0.5).abs() < 1e-3, "rests at target alpha: {end:?}");
}

#[test]
fn initial_mount_instant_tx_and_reduced_motion_land_shadow_add_and_remove_at_once() {
    let sh = crate::Shadow {
        x: 3.0,
        y: 4.0,
        blur: 10.0,
        spread: 0.0,
        color: Color::BLACK.alpha(0.5),
        inset: false,
    };

    // 1. Initial mount: lands immediately with zero motion tracks.
    let mut mounted = Runtime::new(
        ShadowFadeState { shadows: vec![sh], reduced_motion: false, card_x: 20.0 },
        shadow_fade_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    mounted.frame(0.0);
    assert_eq!(mounted.scene.store().track_len(), 0);
    assert!((mounted.presented_pose("card").unwrap().shadows()[0].color.a - 0.5).abs() < 1e-5);
    assert_eq!(shadow_instances(&mounted, KIND_SHADOW).len(), 1);

    // 2. Instant transaction: both add and remove land on the commit frame with zero tracks.
    let mut rt = Runtime::new(
        ShadowFadeState { shadows: Vec::new(), reduced_motion: false, card_x: 20.0 },
        shadow_fade_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle_shadow_rt(&mut rt);
    rt.update(|s, tx| {
        s.shadows.push(sh);
        tx.instant();
    });
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.scene.store().track_len(), 0);
    assert!((rt.presented_pose("card").unwrap().shadows()[0].color.a - 0.5).abs() < 1e-5);
    rt.update(|s, tx| {
        s.shadows.clear();
        tx.instant();
    });
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.scene.store().track_len(), 0);
    assert!(rt.motion.retreating_shadows.is_empty());
    assert!(rt.presented_pose("card").unwrap().shadows().is_empty());
    assert!(shadow_instances(&rt, KIND_SHADOW).is_empty());

    // 3. Reduced motion: both add and remove land immediately with zero tracks.
    let mut rm = Runtime::new(
        ShadowFadeState { shadows: Vec::new(), reduced_motion: true, card_x: 20.0 },
        shadow_fade_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rm.frame(0.0);
    settle_shadow_rt(&mut rm);
    rm.update(|s, _| s.shadows.push(sh));
    rm.frame(1.0 / 120.0);
    assert_eq!(rm.scene.store().track_len(), 0);
    assert!((rm.presented_pose("card").unwrap().shadows()[0].color.a - 0.5).abs() < 1e-5);
    rm.update(|s, _| s.shadows.clear());
    rm.frame(1.0 / 120.0);
    assert_eq!(rm.scene.store().track_len(), 0);
    assert!(rm.motion.retreating_shadows.is_empty());
    assert!(shadow_instances(&rm, KIND_SHADOW).is_empty());

    // 4. Color spring disabled (`Spring::NONE`): lands immediately with zero tracks.
    rt.update(|s, tx| {
        s.shadows.push(sh);
        tx.color_motion(Spring::NONE);
    });
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.scene.store().track_len(), 0);
    assert!((rt.presented_pose("card").unwrap().shadows()[0].color.a - 0.5).abs() < 1e-5);
    rt.update(|s, tx| {
        s.shadows.clear();
        tx.color_motion(Spring::NONE);
    });
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.scene.store().track_len(), 0);
    assert!(rt.motion.retreating_shadows.is_empty());
    assert!(shadow_instances(&rt, KIND_SHADOW).is_empty());
}

#[test]
fn removing_a_box_shadow_fades_out_emits_instances_and_prunes_cleanly() {
    let sh = crate::Shadow {
        x: 3.0,
        y: 4.0,
        blur: 10.0,
        spread: 0.0,
        color: Color { r: 0.2, g: 0.4, b: 0.9, a: 0.5 },
        inset: false,
    };
    let mut rt = Runtime::new(
        ShadowFadeState { shadows: vec![sh], reduced_motion: false, card_x: 20.0 },
        shadow_fade_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle_shadow_rt(&mut rt);

    rt.update(|s, _| s.shadows.clear());
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.animating, "removing a shadow animates fade-out");

    let pose = rt.presented_pose("card").expect("card pose");
    assert_eq!(pose.shadows().len(), 1);
    let mid = pose.shadows()[0];
    assert!(mid.color.a > 0.0 && mid.color.a < 0.5, "removed shadow fades out: {mid:?}");
    assert_eq!((mid.x, mid.y, mid.blur, mid.spread, mid.inset), (3.0, 4.0, 10.0, 0.0, false));

    let insts_f2 = shadow_instances(&rt, KIND_SHADOW);
    assert_eq!(insts_f2.len(), 1, "retreating shadow still emits its GPU instance");
    let alpha_f2 = insts_f2[0].fill[3];
    assert!(alpha_f2 > 0.0 && alpha_f2 < 0.5);

    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    let alpha_f4 = shadow_instances(&rt, KIND_SHADOW)[0].fill[3];
    assert!(alpha_f4 < alpha_f2, "retreating shadow alpha decreases across frames: {alpha_f2} -> {alpha_f4}");

    let frames = settle_shadow_rt(&mut rt);
    assert!(frames < 360, "fade-out must settle");
    assert!(!rt.animating);
    assert!(!rt.frame(1.0 / 120.0), "settled fade-out produces zero idle wakes");
    assert_eq!(rt.scene.store().active_len(), 0);
    assert_eq!(rt.scene.store().track_len(), 0, "removed shadow tracks prune completely");
    assert!(rt.motion.retreating_shadows.is_empty(), "retreating shadow table prunes completely");
    assert!(rt.presented_pose("card").unwrap().shadows().is_empty());
    assert!(shadow_instances(&rt, KIND_SHADOW).is_empty(), "settled removal emits zero shadow instances");
}

#[test]
fn mid_fade_shadow_reversal_continues_without_stepping() {
    let sh = crate::Shadow {
        x: 3.0,
        y: 4.0,
        blur: 10.0,
        spread: 0.0,
        color: Color { r: 0.9, g: 0.1, b: 0.2, a: 0.5 },
        inset: false,
    };
    let mut rt = Runtime::new(
        ShadowFadeState { shadows: Vec::new(), reduced_motion: false, card_x: 20.0 },
        shadow_fade_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle_shadow_rt(&mut rt);

    // Add -> advance mid-fade-in -> remove.
    rt.update(|s, _| s.shadows.push(sh));
    for _ in 0..6 {
        rt.frame(1.0 / 120.0);
    }
    let alpha_before_remove = rt.presented_pose("card").unwrap().shadows()[0].color.a;
    assert!(alpha_before_remove > 0.02 && alpha_before_remove < 0.48, "mid fade-in: {alpha_before_remove}");

    rt.update(|s, _| s.shadows.clear());
    rt.frame(1.0 / 120.0);
    let alpha_after_remove = rt.presented_pose("card").unwrap().shadows()[0].color.a;
    assert!(
        alpha_after_remove > 0.0 && (alpha_after_remove - alpha_before_remove).abs() < 0.12,
        "remove mid-fade-in continues without stepping: {alpha_before_remove} -> {alpha_after_remove}",
    );

    // Advance mid-fade-out -> re-add.
    for _ in 0..10 {
        rt.frame(1.0 / 120.0);
    }
    let alpha_before_readd = rt.presented_pose("card").unwrap().shadows()[0].color.a;
    assert!(alpha_before_readd > 0.0 && alpha_before_readd < 0.48, "mid fade-out: {alpha_before_readd}");

    rt.update(|s, _| s.shadows.push(sh));
    rt.frame(1.0 / 120.0);
    assert!(rt.motion.retreating_shadows.is_empty(), "re-added slot leaves retreating table");
    let alpha_after_readd = rt.presented_pose("card").unwrap().shadows()[0].color.a;
    assert!(
        (alpha_after_readd - alpha_before_readd).abs() < 0.12,
        "re-add mid-fade-out continues without blinking to 0: {alpha_before_readd} -> {alpha_after_readd}",
    );

    settle_shadow_rt(&mut rt);
    assert!((rt.presented_pose("card").unwrap().shadows()[0].color.a - 0.5).abs() < 1e-3);
}

#[test]
fn inset_shadow_fade_swap_and_retreating_cull_bounds() {
    let inset_sh = crate::Shadow {
        x: 0.0,
        y: 2.0,
        blur: 8.0,
        spread: 0.0,
        color: Color::BLACK.alpha(0.5),
        inset: true,
    };
    let outer_sh = crate::Shadow {
        x: 0.0,
        y: 0.0,
        blur: 20.0,
        spread: 10.0,
        color: Color::BLACK.alpha(0.5),
        inset: false,
    };

    // Inset shadow fades in, fades out, and prunes cleanly; outer <-> inset swap lands at once.
    let mut rt = Runtime::new(
        ShadowFadeState { shadows: Vec::new(), reduced_motion: false, card_x: 20.0 },
        shadow_fade_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle_shadow_rt(&mut rt);

    rt.update(|s, _| s.shadows.push(inset_sh));
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    let inset_f2 = shadow_instances(&rt, KIND_INSET);
    assert_eq!(inset_f2.len(), 1);
    assert!(inset_f2[0].fill[3] > 0.0 && inset_f2[0].fill[3] < 0.5);
    settle_shadow_rt(&mut rt);

    rt.update(|s, _| s.shadows.clear());
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    let inset_out = shadow_instances(&rt, KIND_INSET);
    assert_eq!(inset_out.len(), 1, "retreating inset shadow keeps painting");
    assert!(inset_out[0].fill[3] > 0.0 && inset_out[0].fill[3] < 0.5);
    settle_shadow_rt(&mut rt);
    assert!(shadow_instances(&rt, KIND_INSET).is_empty());
    assert!(rt.motion.retreating_shadows.is_empty());
    assert_eq!(rt.scene.store().track_len(), 0);

    // Swapping outer -> inset lands at full alpha immediately.
    rt.update(|s, tx| {
        s.shadows = vec![outer_sh];
        tx.instant();
    });
    rt.frame(1.0 / 120.0);
    rt.update(|s, _| s.shadows = vec![inset_sh]);
    rt.frame(1.0 / 120.0);
    let swapped = rt.presented_pose("card").unwrap().shadows()[0];
    assert!(swapped.inset && (swapped.color.a - 0.5).abs() < 1e-4, "outer->inset swap lands: {swapped:?}");

    // Off-screen box whose retreating outer shadow reaches into the viewport must NOT cull.
    let mut cull_rt = Runtime::new(
        ShadowFadeState { shadows: vec![outer_sh], reduced_motion: false, card_x: -90.0 },
        shadow_fade_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    cull_rt.frame(0.0);
    settle_shadow_rt(&mut cull_rt);
    assert_eq!(shadow_instances(&cull_rt, KIND_SHADOW).len(), 1, "authored outer shadow bleeds into viewport");
    cull_rt.update(|s, _| s.shadows.clear());
    cull_rt.frame(1.0 / 120.0);
    cull_rt.frame(1.0 / 120.0);
    assert_eq!(
        shadow_instances(&cull_rt, KIND_SHADOW).len(),
        1,
        "retreating outer shadow must keep cull margin so it paints until settled",
    );
    settle_shadow_rt(&mut cull_rt);
    assert!(shadow_instances(&cull_rt, KIND_SHADOW).is_empty());
    assert!(cull_rt.motion.retreating_shadows.is_empty());
}

#[test]
fn text_color_motion_uses_full_curve_duration_reverses_and_respects_reduced_motion() {
    struct TcState {
        lit: bool,
        duration: f32,
        reduced_motion: bool,
    }
    fn tc_view(s: &TcState, cx: &mut Cx<TcState>) -> El {
        cx.reduced_motion(s.reduced_motion);
        let fg = if s.lit { Color::WHITE } else { Color::BLACK };
        col().w_full().h_full().child(
            text("label")
                .key("lbl")
                .color(fg)
                .text_color_motion(rune_motion::Curve::tween(
                    s.duration,
                    rune_motion::Easing::LINEAR,
                )),
        )
    }
    let read_color = |rt: &Runtime<TcState>| {
        let n = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("lbl")).unwrap();
        rt.color(n.id, P_TEXT, n.text().unwrap().color)
    };

    let mut rt = Runtime::new(
        TcState { lit: false, duration: 0.4, reduced_motion: false },
        tc_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, _| s.lit = true);
    // 30 frames at 120 Hz = 0.25 s: past the 0.20 s halved duration, still short of 0.40 s.
    for _ in 0..30 {
        rt.frame(1.0 / 120.0);
    }
    let mid = read_color(&rt);
    assert!(mid.r > 0.0 && mid.r < 1.0, "expected full-duration tween still in flight at 0.25 s: {mid:?}");

    // Reverse mid-flight and confirm smooth retreat back to black.
    rt.update(|s, _| s.lit = false);
    for _ in 0..24 {
        rt.frame(1.0 / 120.0);
    }
    let rev = read_color(&rt);
    assert!(rev.r < mid.r && rev.r > 0.0, "expected mid-flight reversal from {mid:?}, got {rev:?}");
    let mut k = 0;
    while k < 240 && rt.frame(1.0 / 120.0) {
        k += 1;
    }
    assert_eq!(read_color(&rt), Color::BLACK);

    // Under Reduce Motion, a 1.0 s colour tween is capped to the reduced fade duration (0.18 s).
    let mut rm = Runtime::new(
        TcState { lit: false, duration: 1.0, reduced_motion: true },
        tc_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rm.frame(0.0);
    rm.update(|s, _| s.lit = true);
    for _ in 0..36 {
        rm.frame(1.0 / 120.0);
    }
    assert_eq!(read_color(&rm), Color::WHITE);
}
