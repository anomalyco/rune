//! Parity tests verifying that `SlotId` allocation order has zero effect on layout geometry,
//! paint instances, hit-testing, Tab focus order, accessibility output, or tree/layout invariants.

use crate::runtime::RuntimeCore;
#[cfg(feature = "virtual-list")]
use crate::GrowthSpec;
use crate::{
    Color, Cx, El, Env, Key, KeyEvent, Mods, OverlayTarget, RetainedRegion, Runtime, ScrollSpec,
    Transition, Tx, col, el, row,
};

use super::compact::CompactMode;
use super::eager_scroll_cull_tests::assert_instances_bit_identical;

const DT: f64 = 1.0 / 60.0;
const LAYER: OverlayTarget = OverlayTarget::new("slot-shuffle-portal");
const SEEDS: [u64; 2] = [0x1234_5678, 0xdead_beef_cafe_babe];
const PROBE_POINTS: [(f32, f32); 10] = [
    (20.0, 10.0), (20.0, 32.0), (20.0, 70.0), (20.0, 120.0), (80.0, 170.0),
    (200.0, 20.0), (200.0, 100.0), (200.0, 160.0), (240.0, 200.0), (310.0, 230.0),
];

struct State {
    items: Vec<u32>,
    show_portal: bool,
    show_exit: bool,
    region_count: usize,
    region: RetainedRegion,
    #[cfg(feature = "virtual-list")]
    vcount: usize,
}

impl State {
    fn initial() -> Self {
        Self {
            items: (0..12).collect(),
            show_portal: false,
            show_exit: true,
            region_count: 1,
            region: RetainedRegion::new(),
            #[cfg(feature = "virtual-list")]
            vcount: 40,
        }
    }
}

fn color_for(id: u32) -> Color {
    Color {
        r: ((id.wrapping_mul(37) & 0xff) as f32) / 255.0,
        g: ((id.wrapping_mul(73) & 0xff) as f32) / 255.0,
        b: ((id.wrapping_mul(151) & 0xff) as f32) / 255.0,
        a: 1.0,
    }
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let first_btn = el()
        .key("first-btn")
        .size(60.0, 20.0)
        .fill(Color::WHITE)
        .role("button")
        .label("first-btn")
        .focusable(true)
        .on_press(|_: &mut State| {});

    let mut owner = el().key("owner").size(40.0, 20.0).fill(Color::BLACK);
    if s.show_portal {
        owner = owner.portal(
            LAYER,
            el().key("pop")
                .size(60.0, 24.0)
                .fill(color_for(901))
                .role("button")
                .label("pop")
                .focusable(true)
                .on_press(|_: &mut State| {}),
        );
    }

    let mut scroller = col()
        .key("scroller")
        .size(160.0, 120.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(el().key("sticky-hdr").w_full().h(20.0).sticky_top(0.0).fill(Color::WHITE));
    for &id in &s.items {
        let k = format!("item-{id}");
        scroller = scroller.child(
            el().key(k.as_str())
                .w_full()
                .h(22.0)
                .fill(color_for(id))
                .role("button")
                .label(k.as_str())
                .focusable(true)
                .on_press(|_: &mut State| {}),
        );
    }

    let panel = s
        .region
        .view("panel", |s: &State, _| {
            row()
                .key("panel-body")
                .w_full()
                .h_full()
                .gap(2.0)
                .children((0..s.region_count).map(|i| {
                    el().key(format!("rc-{i}"))
                        .size(12.0, 12.0)
                        .fill(color_for(500 + i as u32))
                }))
        })
        .size(140.0, 24.0);

    let mut header = row().key("hdr").size(160.0, 20.0).child(first_btn).child(owner);
    if s.show_exit {
        header = header.child(
            el().key("exiting")
                .size(48.0, 20.0)
                .fill(color_for(777))
                .transition(Transition::opacity()),
        );
    }

    let mut root = col()
        .key("root")
        .size(320.0, 240.0)
        .child(header)
        .child(scroller)
        .child(panel);

    #[cfg(feature = "virtual-list")]
    {
        let vscroll = col()
            .key("vscroll")
            .size(140.0, 60.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("vrows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        s.vcount,
                        20.0,
                        |_: &State, i| format!("vr-{i}").into(),
                        |_: &State, i| el().w_full().h(20.0).fill(color_for(1000 + i as u32)),
                    )
                    .virtual_overscan(0.0, 0.0),
            );
        root = root.child(vscroll);
    }

    root.child(
        el().key("portal-host")
            .absolute(180.0, 10.0)
            .size(120.0, 60.0)
            .overlay_target(LAYER),
    )
}

fn make_rt() -> Runtime<State> {
    let mut rt = Runtime::new(State::initial(), view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn shuffle_next(shuf: &mut Runtime<State>, seed: &mut u64) {
    *seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    shuf.core_mut().commit.layout.shuffle_free_slots_for_test(*seed);
}

fn step_both(
    base: &mut Runtime<State>,
    shuf: &mut Runtime<State>,
    seed: &mut u64,
    mutate: impl Fn(&mut State, &mut Tx),
) {
    base.update(|s, tx| mutate(s, tx));
    shuf.update(|s, tx| mutate(s, tx));
    shuffle_next(shuf, seed);
    base.frame(DT);
    shuf.frame(DT);
}

fn step_retained(
    base: &mut Runtime<State>,
    shuf: &mut Runtime<State>,
    seed: &mut u64,
    mutate: impl Fn(&mut State),
    label: &str,
) {
    let _ = base.update_retained(|s, tx| {
        mutate(s);
        tx.instant();
        s.region.invalidate();
    });
    let _ = shuf.update_retained(|s, tx| {
        mutate(s);
        tx.instant();
        s.region.invalidate();
    });
    shuffle_next(shuf, seed);
    base.frame(DT);
    shuf.frame(DT);
    assert_eq!(base.core().stats.layout_commit_kind, Some("retained"), "{label}: base retained");
    assert_eq!(shuf.core().stats.layout_commit_kind, Some("retained"), "{label}: shuf retained");
}

fn present_rects(core: &RuntimeCore) -> Vec<(String, u64, [u32; 4], [u32; 4])> {
    let mut out: Vec<_> = core
        .tree
        .iter_present_slot_nodes()
        .map(|(slot, n)| {
            let target = core.node_target(slot).map(f32::to_bits);
            let local = core.node_local(slot);
            let local_bits = [local.x, local.y, local.w, local.h].map(f32::to_bits);
            (n.path.as_str().to_owned(), n.id.0, target, local_bits)
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    out
}

fn assert_tree_invariants(core: &RuntimeCore, who: &str, label: &str) {
    assert_eq!(
        core.tree.slot_cap(),
        core.commit.layout.slot_len(),
        "{label}: {who} slot_cap != layout.slot_len",
    );
    assert!(core.tree.topo_is_synced(), "{label}: {who} topo not synced");
}

fn assert_parity(base: &Runtime<State>, shuf: &Runtime<State>, label: &str) {
    let (bc, sc) = (base.core(), shuf.core());
    assert_tree_invariants(bc, "base", label);
    assert_tree_invariants(sc, "shuffled", label);
    assert_eq!(bc.tree.live_len(), sc.tree.live_len(), "{label}: live_len");
    assert_eq!(bc.tree.present_count(), sc.tree.present_count(), "{label}: present_count");
    assert_eq!(bc.tree.exiting_count(), sc.tree.exiting_count(), "{label}: exiting_count");
    assert_eq!(present_rects(bc), present_rects(sc), "{label}: present rects");
    assert_instances_bit_identical(sc.instances(), bc.instances(), label);
    let hit_path = |core: &RuntimeCore, slot: Option<usize>| {
        slot.map(|s| core.tree.node(s).path.as_str().to_owned())
    };
    for (x, y) in PROBE_POINTS {
        assert_eq!(
            hit_path(bc, bc.top_hit(x, y)),
            hit_path(sc, sc.top_hit(x, y)),
            "{label}: top_hit({x}, {y})",
        );
        assert_eq!(
            hit_path(bc, bc.primary_target(x, y)),
            hit_path(sc, sc.primary_target(x, y)),
            "{label}: primary_target({x}, {y})",
        );
    }
    assert_eq!(bc.kbd.focus.path(), sc.kbd.focus.path(), "{label}: focused path");
    #[cfg(feature = "a11y-tree")]
    assert_eq!(base.accessibility_tree(), shuf.accessibility_tree(), "{label}: accessibility_tree");
}

fn assert_focus_order(
    base: &mut Runtime<State>,
    shuf: &mut Runtime<State>,
    seed: &mut u64,
    steps: usize,
    label: &str,
) {
    let mut base_order = Vec::with_capacity(steps + 1);
    let mut shuf_order = Vec::with_capacity(steps + 1);
    base.set_focus(Some("root/hdr/first-btn".to_owned()), true);
    shuf.set_focus(Some("root/hdr/first-btn".to_owned()), true);
    base_order.push(base.core().kbd.focus.path().map(str::to_owned));
    shuf_order.push(shuf.core().kbd.focus.path().map(str::to_owned));
    for _ in 0..steps {
        base.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        shuf.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        shuffle_next(shuf, seed);
        base.frame(DT);
        shuf.frame(DT);
        base_order.push(base.core().kbd.focus.path().map(str::to_owned));
        shuf_order.push(shuf.core().kbd.focus.path().map(str::to_owned));
    }
    assert_eq!(base_order, shuf_order, "{label}: Tab focus order diverged");
    assert!(base_order.iter().any(Option::is_some), "{label}: Tab sweep focused nothing");
    base.set_focus(None, false);
    shuf.set_focus(None, false);
    shuffle_next(shuf, seed);
    base.frame(DT);
    shuf.frame(DT);
}

fn run_seed(initial_seed: u64) {
    let tag = format!("seed={initial_seed:#x}");
    let mut seed = initial_seed;
    let (mut base, mut shuf) = (make_rt(), make_rt());
    assert_parity(&base, &shuf, &format!("{tag}/mount"));
    assert_focus_order(&mut base, &mut shuf, &mut seed, 8, &format!("{tag}/mount"));

    // 1. Delete and insert to populate and reuse shuffled free slots.
    step_both(&mut base, &mut shuf, &mut seed, |s, tx| {
        s.items.retain(|id| ![1, 2, 4, 5, 7, 8, 10].contains(id));
        tx.instant();
    });
    assert_parity(&base, &shuf, &format!("{tag}/delete"));
    step_both(&mut base, &mut shuf, &mut seed, |s, tx| {
        s.items.extend([12, 13, 14, 15, 16, 17, 18]);
        tx.instant();
    });
    assert_parity(&base, &shuf, &format!("{tag}/insert"));
    assert_focus_order(&mut base, &mut shuf, &mut seed, 8, &format!("{tag}/insert"));

    // 2. Sibling reorder (reverse and rotate).
    step_both(&mut base, &mut shuf, &mut seed, |s, tx| { s.items.reverse(); tx.instant(); });
    assert_parity(&base, &shuf, &format!("{tag}/reverse"));
    assert_focus_order(&mut base, &mut shuf, &mut seed, 8, &format!("{tag}/reverse"));
    step_both(&mut base, &mut shuf, &mut seed, |s, tx| { s.items.rotate_left(3); tx.instant(); });
    assert_parity(&base, &shuf, &format!("{tag}/rotate"));

    // 3. Portal and sticky header inside scroll container.
    step_both(&mut base, &mut shuf, &mut seed, |s, tx| {
        s.show_portal = true;
        tx.scroll_to_instant("scroller", 0.0, 44.0);
        tx.instant();
    });
    assert_parity(&base, &shuf, &format!("{tag}/portal-scroll-44"));
    assert_focus_order(&mut base, &mut shuf, &mut seed, 8, &format!("{tag}/portal-open"));
    step_both(&mut base, &mut shuf, &mut seed, |s, tx| {
        s.show_portal = false;
        tx.scroll_to_instant("scroller", 0.0, 0.0);
        tx.instant();
    });
    assert_parity(&base, &shuf, &format!("{tag}/portal-closed"));

    // 4. Virtual list scroll.
    #[cfg(feature = "virtual-list")]
    {
        step_both(&mut base, &mut shuf, &mut seed, |_, tx| {
            tx.scroll_to_instant("vscroll", 0.0, 120.0);
            tx.instant();
        });
        assert_parity(&base, &shuf, &format!("{tag}/vscroll-120"));
        step_both(&mut base, &mut shuf, &mut seed, |_, tx| {
            tx.scroll_to_instant("vscroll", 0.0, 0.0);
            tx.instant();
        });
        assert_parity(&base, &shuf, &format!("{tag}/vscroll-0"));
    }

    // 5. Exit animation: unmount, step mid-exit, finish & prune, remount.
    step_both(&mut base, &mut shuf, &mut seed, |s, _| s.show_exit = false);
    assert_eq!(base.core().tree.exiting_count(), 1, "{tag}: exit started");
    assert_parity(&base, &shuf, &format!("{tag}/exit-mid-1"));
    for _ in 0..2 {
        shuffle_next(&mut shuf, &mut seed);
        base.frame(DT);
        shuf.frame(DT);
    }
    assert_parity(&base, &shuf, &format!("{tag}/exit-mid-3"));
    for _ in 0..360 {
        if base.core().tree.exiting_count() == 0 {
            break;
        }
        shuffle_next(&mut shuf, &mut seed);
        base.frame(DT);
        shuf.frame(DT);
    }
    assert_eq!(base.core().tree.exiting_count(), 0, "{tag}: exit finished");
    assert_parity(&base, &shuf, &format!("{tag}/exit-pruned"));
    step_both(&mut base, &mut shuf, &mut seed, |s, tx| {
        s.show_exit = true;
        tx.instant();
    });
    assert_parity(&base, &shuf, &format!("{tag}/exit-remount"));

    // 6. Variable-size RetainedRegion splice (grow and shrink).
    step_retained(&mut base, &mut shuf, &mut seed, |s| s.region_count = 5, &format!("{tag}/grow"));
    assert_parity(&base, &shuf, &format!("{tag}/retained-grow"));
    step_retained(&mut base, &mut shuf, &mut seed, |s| s.region_count = 2, &format!("{tag}/shrink"));
    assert_parity(&base, &shuf, &format!("{tag}/retained-shrink"));

    // 7. measure_retry + discard_measured, followed by committing the pending mutation.
    let mut tx = Tx::default();
    tx.instant();
    for rt in [&mut base, &mut shuf] {
        rt.update(|s, t| { s.items.extend([200, 201]); t.instant(); });
    }
    shuffle_next(&mut shuf, &mut seed);
    for rt in [&mut base, &mut shuf] {
        let (core, app) = rt.split_mut();
        let measured = core.measure_retry(&app, &tx);
        core.discard_measured(measured);
    }
    assert_parity(&base, &shuf, &format!("{tag}/after-retry-discard"));
    shuffle_next(&mut shuf, &mut seed);
    base.frame(DT);
    shuf.frame(DT);
    assert_parity(&base, &shuf, &format!("{tag}/after-retry-commit"));

    // 8. Idle compaction (TrimAtRest) after creating substantial dead capacity, plus follow-up edit.
    step_both(&mut base, &mut shuf, &mut seed, |s, t| { s.items.extend(20..140); t.instant(); });
    step_both(&mut base, &mut shuf, &mut seed, |s, t| { s.items = vec![0, 14, 18, 200]; t.instant(); });
    base.core_mut().compact_layout_and_tree(CompactMode::TrimAtRest);
    shuf.core_mut().compact_layout_and_tree(CompactMode::TrimAtRest);
    assert_tree_invariants(base.core(), "base", &format!("{tag}/compact-raw"));
    assert_tree_invariants(shuf.core(), "shuffled", &format!("{tag}/compact-raw"));
    assert_eq!(present_rects(base.core()), present_rects(shuf.core()), "{tag}/compact-raw rects");
    shuffle_next(&mut shuf, &mut seed);
    base.frame(DT);
    shuf.frame(DT);
    assert_parity(&base, &shuf, &format!("{tag}/after-compact"));
    assert_focus_order(&mut base, &mut shuf, &mut seed, 8, &format!("{tag}/after-compact"));
    step_both(&mut base, &mut shuf, &mut seed, |s, t| {
        s.items.retain(|&id| id != 14);
        s.items.extend([300, 301, 302, 303]);
        t.instant();
    });
    assert_parity(&base, &shuf, &format!("{tag}/post-compact-mutate"));
}

#[test]
fn slot_shuffle_matches_unshuffled_across_commits() {
    for seed in SEEDS {
        run_seed(seed);
    }
}
