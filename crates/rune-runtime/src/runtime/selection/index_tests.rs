//! Unit tests for indexed selection range lookups, host virtual-row matching, and `link_elements`.

#![forbid(unsafe_code)]

use super::{SortedSelectionRanges, range_in, range_in_sorted};
use crate::color::Color;
use crate::runtime::commit::compact::CompactMode;
use crate::runtime::selection::links::{ElementPathIndex, PathMatch, fold_link_boxes_into};
use crate::runtime::{ElementInfo, SelectionCopyBudget, SelectionCopyStep};
use crate::text::TextHighlight;
use crate::{
    Cx, El, Env, GrowthSpec, Link, Runtime, ScrollSpec, TextStyle, VirtualFill,
    VirtualSelectionEndpoint, col, text,
};

const ROW_H: f32 = 24.0;
const LIST_PATH: &str = "root/scroll/transcript";

fn virtual_list_runtime(rows: Vec<String>) -> Runtime<Vec<String>> {
    fn view(rows: &Vec<String>, _: &mut Cx<Vec<String>>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().key("root").size(320.0, 400.0).child(
            col()
                .key("scroll")
                .size(320.0, 400.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("transcript")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .selection_group(true)
                        .virtual_fill(VirtualFill::Eager)
                        .virtual_rows(
                            rows.len(),
                            ROW_H,
                            |_: &Vec<String>, i| format!("msg-{i:03}").into(),
                            move |s, i| {
                                text(s[i].clone())
                                    .font(style)
                                    .w_full()
                                    .h(ROW_H)
                                    .selectable(true)
                            },
                        ),
                ),
        )
    }
    let mut rt = Runtime::new(rows, view, (320.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn slot_by_key(rt: &Runtime<Vec<String>>, key: &str) -> usize {
    rt.core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .expect("row node slot")
}

#[test]
fn range_in_sorted_handles_empty_single_duplicates_and_bounds() {
    assert_eq!(range_in_sorted(&[], 0), None);
    assert_eq!(range_in(&[], 0), None);

    let single = [(4, 1, 3)];
    assert_eq!(range_in_sorted(&single, 3), None);
    assert_eq!(range_in_sorted(&single, 4), Some((1, 3)));
    assert_eq!(range_in_sorted(&single, 5), None);

    let mut dup = vec![(5, 1, 4), (2, 0, 5), (5, 2, 9), (10, 3, 7), (5, 0, 1)];
    if !dup.is_sorted_by_key(|r| r.0) {
        dup.sort_by_key(|r| r.0);
    }
    for (q, want) in [
        (0, None),
        (2, Some((0, 5))),
        (3, None),
        (5, Some((1, 4))),
        (7, None),
        (10, Some((3, 7))),
        (11, None),
    ] {
        assert_eq!(range_in_sorted(&dup, q), want);
        assert_eq!(range_in(&dup, q), want);
    }

    // `pub fn range_in` remains linear so external callers passing unsorted slices stay safe.
    assert_eq!(range_in(&[(2, 0, 1), (1, 0, 1)], 2), Some((0, 1)));
    assert_eq!(range_in(&[(2, 0, 1), (1, 0, 1)], 1), Some((0, 1)));
    assert_eq!(range_in(&[(5, 2, 9), (1, 0, 1), (5, 1, 4)], 5), Some((2, 9)));
    assert_eq!(range_in(&[(2, 0, 1), (1, 0, 1)], 3), None);
}

#[test]
fn host_ranges_preserve_reading_order_while_painted_and_elements_sort_by_node() {
    let rows: Vec<String> = (0..8).map(|i| format!("Row {i:03}")).collect();
    let mut rt = virtual_list_runtime(rows);
    let slots: Vec<usize> = (0..8).map(|i| slot_by_key(&rt, &format!("msg-{i:03}"))).collect();

    // In-order mounted rows: reading order and node order match.
    let s1 = VirtualSelectionEndpoint::new(LIST_PATH, "msg-001", "", 4);
    let e3 = VirtualSelectionEndpoint::new(LIST_PATH, "msg-003", "", 5);
    let in_order = rt.core().host_mounted_ranges_between(&s1, &e3, None);
    assert_eq!(in_order, vec![(slots[1], 4, 7), (slots[2], 0, 7), (slots[3], 0, 5)]);
    assert_eq!(
        rt.core().join_mounted_ranges(&in_order, usize::MAX, |_, _, _| {}).0,
        "001\nRow 002\nRow 0"
    );

    // Reverse `v.keys` while keeping `tree.nodes` slots in ascending order so `selection_ranges`
    // emits descending slot indices (row order) and `8 > 4` exercises `MountedRowIndex`'s map path.
    let rev_keys: Vec<String> = (0..8).rev().map(|i| format!("msg-{i:03}")).collect();
    {
        let v = rt.core_mut().commit.virtuals.get_mut(LIST_PATH).expect("virtual list");
        v.set_keys(rev_keys, 2, None);
        v.range = 0..8;
    }
    let start = VirtualSelectionEndpoint::new(LIST_PATH, "msg-007", "", 4);
    let end = VirtualSelectionEndpoint::new(LIST_PATH, "msg-000", "", 5);
    assert!(rt.set_virtual_selection(start, end));

    let raw = rt.core().selection_ranges();
    assert_eq!(raw.len(), 8);
    assert_eq!(raw[0], (slots[7], 4, 7));
    assert_eq!(raw[7], (slots[0], 0, 5));
    assert!(raw.windows(2).all(|w| w[0].0 > w[1].0), "selection_ranges must preserve row order");

    let mut painted = Vec::with_capacity(16);
    let ptr = painted.as_ptr();
    rt.core().painted_selection_ranges_into(&mut painted);
    assert_eq!(painted.as_ptr(), ptr, "painted_selection_ranges_into must keep capacity");
    assert!(painted.is_sorted_by_key(|r| r.0), "painted_selection_ranges_into must be sorted");
    assert_eq!(painted[0], (slots[0], 0, 5));
    assert_eq!(painted[7], (slots[7], 4, 7));
    for &(slot, a, b) in &painted {
        assert_eq!(range_in_sorted(&painted, slot), Some((a, b)));
        assert_eq!(range_in(&painted, slot), Some((a, b)));
    }

    assert_eq!(
        rt.selected_text().as_deref(),
        Some("007\nRow 006\nRow 005\nRow 004\nRow 003\nRow 002\nRow 001\nRow 0")
    );

    let elems = rt.elements();
    let sel_of = |key: &str| {
        elems
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.selected.as_deref())
    };
    assert_eq!(sel_of("msg-007"), Some("007"));
    assert_eq!(sel_of("msg-003"), Some("Row 003"));
    assert_eq!(sel_of("msg-000"), Some("Row 0"));
}

#[test]
fn host_ranges_skip_exiting_and_match_first_live_duplicate_child() {
    let rows: Vec<String> = (0..8).map(|i| format!("Row {i:03}")).collect();
    let mut rt = virtual_list_runtime(rows);
    let slots: Vec<usize> = (0..8).map(|i| slot_by_key(&rt, &format!("msg-{i:03}"))).collect();

    // Give slot 4 the same path as slot 3 (both live, 8 > 4 mounted rows exercises map indexing).
    {
        let core = rt.core_mut();
        let dup_path = core.tree.node(slots[3]).path.clone();
        core.tree.node_mut(slots[4]).path = dup_path;
    }
    let start = VirtualSelectionEndpoint::new(LIST_PATH, "msg-000", "", 0);
    let end = VirtualSelectionEndpoint::new(LIST_PATH, "msg-007", "", 7);
    let before: Vec<usize> = rt
        .core()
        .host_mounted_ranges_between(&start, &end, None)
        .into_iter()
        .map(|r| r.0)
        .collect();
    assert_eq!(before, vec![slots[0], slots[1], slots[2], slots[3], slots[5], slots[6], slots[7]]);

    // Mark slot 3 exiting; `"msg-003"` must skip it and pick the next live duplicate (slot 4).
    let id3 = rt.core().tree.node(slots[3]).id;
    {
        let core = rt.core_mut();
        core.scene_remove_at(slots[3], id3);
        core.tree.exit_mask.forget();
    }
    let after: Vec<usize> = rt
        .core()
        .host_mounted_ranges_between(&start, &end, None)
        .into_iter()
        .map(|r| r.0)
        .collect();
    assert_eq!(after, vec![slots[0], slots[1], slots[2], slots[4], slots[5], slots[6], slots[7]]);

    // Duplicate key in `v.keys` emits the matched slot twice; `painted_selection_ranges_into` keeps
    // sorted order and `range_in` still resolves it.
    {
        let v = rt.core_mut().commit.virtuals.get_mut(LIST_PATH).expect("virtual list");
        v.keys[2] = v.keys[1].clone();
    }
    assert!(rt.set_virtual_selection(start, end));
    let mut painted = Vec::new();
    rt.core().painted_selection_ranges_into(&mut painted);
    assert!(painted.is_sorted_by_key(|r| r.0));
    assert_eq!(painted.iter().filter(|r| r.0 == slots[1]).count(), 2);
    assert_eq!(range_in(&painted, slots[1]), Some((0, 7)));
}

#[test]
fn fold_link_boxes_and_element_path_index_preserve_first_match() {
    let mut out = vec![Some([99.0; 4]); 5];
    fold_link_boxes_into(0, &[], &mut out);
    assert!(out.is_empty());

    fold_link_boxes_into(
        3,
        &[
            (0, [10.0, 2.0, 30.0, 12.0]),
            (99, [0.0, 0.0, 1.0, 1.0]),
            (2, [5.0, 5.0, 15.0, 15.0]),
            (0, [0.0, 4.0, 25.0, 20.0]),
        ],
        &mut out,
    );
    assert_eq!(out, vec![Some([0.0, 2.0, 30.0, 20.0]), None, Some([5.0, 5.0, 15.0, 15.0])]);

    // Small slice stays linear and also resolves appended paths (with `base` taking precedence).
    let small: Vec<ElementInfo> = (0..4).map(|i| ElementInfo::stub(format!("p{i}"))).collect();
    let small_app = vec![ElementInfo::stub("p1"), ElementInfo::stub("p0#link-0")];
    let mut s_idx = ElementPathIndex::new(&small);
    assert!(matches!(s_idx.find_mut(&small_app, "p1"), Some(PathMatch::Base(1, _))));
    assert_eq!(s_idx.find_mut(&small_app, "p0#link-0"), Some(PathMatch::Appended(1)));
    assert!(!s_idx.is_indexed() && !s_idx.is_appended_indexed());

    // Larger slice defers map build until second probe (even when first probe misses) and preserves
    // first-match index + accumulated flag clears on duplicate paths.
    let mut big: Vec<ElementInfo> = (0..20).map(|i| ElementInfo::stub(format!("p{i:02}"))).collect();
    big[15].path = "p02".to_owned();
    let mut b_idx = ElementPathIndex::new(&big);
    assert!(b_idx.find_mut(&[], "missing-1").is_none());
    assert!(!b_idx.is_indexed());
    let Some(PathMatch::Base(at1, f1)) = b_idx.find_mut(&[], "p02") else { panic!("first p02") };
    assert_eq!(at1, 2);
    *f1 |= 1;
    assert!(b_idx.is_indexed());
    let Some(PathMatch::Base(at2, f2)) = b_idx.find_mut(&[], "p02") else { panic!("dup p02") };
    assert_eq!(at2, 2);
    assert_eq!(*f2, 1);
    *f2 |= 2;
    assert!(b_idx.find_mut(&[], "missing-2").is_none());
    assert!(!b_idx.is_appended_indexed());

    // Appended lookup escalates lazily past 16 appended entries on the second `base` miss, keeps
    // first-match on duplicate appended paths, and indexes newly appended entries incrementally.
    let mut big_app: Vec<ElementInfo> =
        (0..18).map(|i| ElementInfo::stub(format!("p{i:02}#link-0"))).collect();
    big_app[12].path = "p00#link-0".to_owned();
    assert_eq!(b_idx.find_mut(&big_app, "p00#link-0"), Some(PathMatch::Appended(0)));
    assert!(!b_idx.is_appended_indexed());
    assert_eq!(b_idx.find_mut(&big_app, "p05#link-0"), Some(PathMatch::Appended(5)));
    assert!(b_idx.is_appended_indexed());
    assert_eq!(b_idx.find_mut(&big_app, "p00#link-0"), Some(PathMatch::Appended(0)));
    big_app.push(ElementInfo::stub("late#link-0"));
    assert_eq!(b_idx.find_mut(&big_app, "late#link-0"), Some(PathMatch::Appended(18)));
    assert!(b_idx.find_mut(&big_app, "absent#link-0").is_none());

    let clears: Vec<(usize, u8)> = b_idx.into_clears().into_iter().collect();
    assert_eq!(clears, vec![(2, 3)]);
}

#[test]
fn link_elements_matches_colliding_appended_link_path_on_partial_input() {
    fn view(extra: &usize, _: &mut Cx<usize>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let mut root = col()
            .key("root")
            .size(320.0, 800.0)
            .child(text("alpha").key("t00").font(style).size(120.0, 20.0).link(Link::new(0..5, "l0")));
        for i in 0..*extra {
            root = root.child(
                text("pad")
                    .key(format!("p{i:02}"))
                    .font(style)
                    .size(120.0, 20.0)
                    .link(Link::new(0..3, format!("lp{i:02}"))),
            );
        }
        root.child(text("miss").key("miss0").font(style).size(120.0, 20.0).link(Link::new(0..4, "lm")))
            .child(text("beta").key("t00#link-0").font(style).size(120.0, 20.0).link(Link::new(0..4, "l1")))
    }
    // Exercise both linear (`extra = 0`) and indexed (`extra = 18`, > 16 appended links + prior miss).
    for extra in [0usize, 18] {
        let mut rt = Runtime::new(extra, view, (320.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let mut partial: Vec<ElementInfo> = rt
            .elements()
            .into_iter()
            .filter(|e| e.key.as_deref().is_some_and(|k| k == "t00" || k.starts_with('p')))
            .collect();
        for e in &mut partial {
            e.focusable = true;
            e.focused = false;
            e.focus_visible = false;
        }
        let base_len = partial.len();
        let t00_idx = partial.iter().position(|e| e.path == "root/t00").expect("t00");
        rt.core().link_elements(&mut partial);

        let first_idx = partial.iter().position(|e| e.path == "root/t00#link-0").expect("emitted t00#link-0");
        assert!(first_idx >= base_len);
        let first = &partial[first_idx];
        assert_eq!(first.parent, Some(t00_idx), "base-matched link parent must index base slice (extra={extra})");
        assert!(!first.focusable, "colliding node must clear focusable on appended #link-0 (extra={extra})");
        let nested = partial
            .iter()
            .find(|e| e.path == "root/t00#link-0#link-0")
            .expect("colliding node must emit nested link from appended #link-0");
        assert_eq!(nested.key.as_deref(), Some("l1"));
        assert!(nested.focusable, "nested link inherits focusable from appended #link-0 (extra={extra})");
        assert_eq!(
            nested.parent,
            Some(first_idx),
            "appended-matched link parent must index base_len + appended offset (extra={extra})",
        );
    }
}

#[test]
fn link_elements_matches_in_order_reversed_duplicates_wrapped_and_empty() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let mut root = col().key("root").size(320.0, 800.0);
        for i in 0..20 {
            root = root.child(
                text("alpha beta")
                    .key(format!("t{i:02}"))
                    .font(style)
                    .size(200.0, 20.0)
                    .link(Link::new(0..5, format!("l{i:02}_a")))
                    .link(Link::new(6..10, format!("l{i:02}_b")))
                    .link(Link::new(0..0, format!("l{i:02}_empty"))),
            );
        }
        root.child(
            text("one two three four five six")
                .key("wrapped")
                .font(style)
                .wrap()
                .w(50.0)
                .link(Link::new(0..27, "wrap_link")),
        )
    }
    let mut rt = Runtime::new((), view, (320.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let mut base: Vec<ElementInfo> =
        rt.elements().into_iter().filter(|e| !e.path.contains("#link-")).collect();
    assert!(base.len() > 16);
    for e in &mut base {
        e.focusable = true;
        e.focused = false;
        e.focus_visible = false;
    }
    let base_len = base.len();

    let mut in_order = base.clone();
    rt.core().link_elements(&mut in_order);

    let mut reversed = base.clone();
    reversed.reverse();
    rt.core().link_elements(&mut reversed);

    let summary = |slice: &[ElementInfo]| -> Vec<_> {
        slice
            .iter()
            .map(|e| (e.path.clone(), e.key.clone(), e.rect, e.target, e.visible, e.text.clone(), e.focusable))
            .collect()
    };
    let in_links = &in_order[base_len..];
    let rev_links = &reversed[base_len..];
    assert_eq!(summary(in_links), summary(rev_links));
    for (label, slice) in [("in_order", &in_order), ("reversed", &reversed)] {
        for link in &slice[base_len..] {
            let want = link.path.split("#link-").next().expect("link host path");
            let p = link.parent.expect("link parent index");
            assert_eq!(slice[p].path, want, "{label}: {} parent mismatch", link.path);
        }
    }
    assert_eq!(in_links.len(), 20 * 2 + 1, "zero-length links must be skipped");
    assert!(in_links.iter().all(|e| !e.key.as_deref().is_some_and(|k| k.ends_with("_empty"))));

    let wrapped_link = in_links.iter().find(|e| e.key.as_deref() == Some("wrap_link")).expect("wrapped link");
    assert!(wrapped_link.rect[3] > 20.0, "wrapped multi-box link must fold across lines");

    // Duplicate path: only the first matching element has `focusable`/`focused` cleared.
    let t0_pos = base.iter().position(|e| e.key.as_deref() == Some("t00")).expect("t00");
    let mut dup = base;
    dup.swap(0, t0_pos);
    dup[0].focused = true;
    dup[0].focus_visible = true;
    let tail_copy = dup[0].clone();
    let tail_idx = dup.len();
    dup.push(tail_copy);
    rt.core().link_elements(&mut dup);
    assert!(!dup[0].focusable && !dup[0].focused && !dup[0].focus_visible);
    assert!(dup[tail_idx].focusable && dup[tail_idx].focused && dup[tail_idx].focus_visible);
    let dup_link = dup.iter().find(|e| e.path == "root/t00#link-0").expect("dup t00 link");
    assert_eq!(dup_link.parent, Some(0), "duplicate-path link parent must reference first match");
}

#[test]
fn elements_link_and_highlight_parents_track_output_index_across_slot_drift() {
    struct State {
        pads: usize,
        banner: bool,
        show_group: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let mut root = col().key("root").size(320.0, 800.0);
        for i in 0..s.pads {
            root = root.child(text("p").key(format!("pad-{i:02}")).font(style).size(40.0, 8.0));
        }
        if s.banner {
            root = root.child(text("New banner").key("banner").font(style).size(200.0, 20.0));
        }
        if s.show_group {
            root = root.child(
                col()
                    .key("wrap")
                    .size(280.0, 80.0)
                    .child(
                        text("Read the docs")
                            .key("body")
                            .font(style)
                            .size(200.0, 20.0)
                            .link(Link::new(9..13, "docs")),
                    )
                    .child(
                        text("find me")
                            .key("hit")
                            .font(style)
                            .size(200.0, 20.0)
                            .text_highlight(TextHighlight::new(0..4, Color::WHITE).key("mk")),
                    ),
            );
        }
        root
    }
    let assert_parents = |rt: &Runtime<State>, stage: &str| {
        let els = rt.elements();
        for (child, want_parent) in [
            ("root/wrap", "root"),
            ("root/wrap/body", "root/wrap"),
            ("root/wrap/hit", "root/wrap"),
            ("root/wrap/body#link-0", "root/wrap/body"),
            ("root/wrap/hit#mark-0", "root/wrap/hit"),
        ] {
            let el = els.iter().find(|e| e.path == child).unwrap_or_else(|| panic!("{stage}: missing {child}"));
            let p = el.parent.unwrap_or_else(|| panic!("{stage}: {child} missing parent"));
            assert!(p < els.len(), "{stage}: {child} parent index {p} out of bounds (len={})", els.len());
            assert_eq!(els[p].path, want_parent, "{stage}: {child} parent mismatch");
        }
    };
    let slot_of = |rt: &Runtime<State>, key: &str| {
        rt.core().tree.find_slot(|n| n.key.as_deref() == Some(key)).expect("slot")
    };
    let mut rt = Runtime::new(State { pads: 0, banner: false, show_group: true }, view, (320.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_parents(&rt, "initial");

    // Inserting a sibling above shifts output indices away from stable tree slots.
    rt.update(|s, _| s.banner = true);
    rt.frame(0.1);
    let els = rt.elements();
    let body_out = els.iter().position(|e| e.path == "root/wrap/body").expect("body out");
    let hit_out = els.iter().position(|e| e.path == "root/wrap/hit").expect("hit out");
    assert_ne!(slot_of(&rt, "body"), body_out, "body slot must differ from output index");
    assert_ne!(slot_of(&rt, "hit"), hit_out, "hit slot must differ from output index");
    assert_parents(&rt, "after-banner-insert");

    // Recycle freed slots (staying below compaction threshold) so parent `wrap` gets a strictly
    // higher slot than both `body` and `hit`.
    rt.update(|s, _| {
        s.pads = 32;
        s.banner = false;
        s.show_group = false;
    });
    rt.frame(0.2);
    let mut inverted = false;
    for seed in 1u64..=32 {
        rt.update(|s, _| {
            s.pads = 0;
            s.show_group = false;
        });
        rt.frame(0.2 + seed as f64 * 0.01);
        rt.core_mut().commit.layout.shuffle_free_slots_for_test(seed);
        rt.update(|s, _| s.show_group = true);
        rt.frame(0.205 + seed as f64 * 0.01);
        if slot_of(&rt, "wrap") > slot_of(&rt, "body") && slot_of(&rt, "wrap") > slot_of(&rt, "hit") {
            inverted = true;
            break;
        }
        rt.update(|s, _| s.pads = 32);
        rt.frame(0.208 + seed as f64 * 0.01);
    }
    assert!(inverted, "expected shuffled slot reuse to place wrap above body and hit slots");
    assert_parents(&rt, "inverted-parent-slot-before-compact");

    // Grow and drop a large sibling run to trigger compaction (which may move `wrap` to a lower slot).
    rt.update(|s, _| s.pads = 128);
    rt.frame(0.9);
    let cap_before = rt.core().tree.slot_cap();
    assert_parents(&rt, "many-leading-pads-before-compact");
    rt.update(|s, _| s.pads = 0);
    rt.frame(0.95);
    rt.core_mut().compact_layout_and_tree(CompactMode::TrimAtRest);
    assert!(rt.core().tree.slot_cap() < cap_before, "expected compaction to shrink sparse slots");
    assert_parents(&rt, "after-compact");

    rt.update(|s, _| s.banner = true);
    rt.frame(1.0);
    let post_els = rt.elements();
    let post_body_out = post_els.iter().position(|e| e.path == "root/wrap/body").expect("post body out");
    let post_hit_out = post_els.iter().position(|e| e.path == "root/wrap/hit").expect("post hit out");
    assert_ne!(slot_of(&rt, "body"), post_body_out, "post-compact body slot must differ from output index");
    assert_ne!(slot_of(&rt, "hit"), post_hit_out, "post-compact hit slot must differ from output index");
    assert_parents(&rt, "post-compact-banner-insert");

    // Direct `highlight_elements` on a reversed partial slice where raw slot exceeds output index.
    let mut partial: Vec<ElementInfo> = rt
        .elements()
        .into_iter()
        .filter(|e| matches!(e.path.as_str(), "root/wrap/body" | "root/wrap/hit"))
        .collect();
    partial.reverse();
    rt.core().highlight_elements(&mut partial);
    let mark = partial.iter().find(|e| e.path == "root/wrap/hit#mark-0").expect("partial mark");
    assert_eq!(mark.parent, Some(0), "highlight_elements parent must index reversed partial slice");
}

#[test]
fn highlight_parent_prefers_real_text_over_colliding_synthetic_link() {
    fn view(banner: &bool, _: &mut Cx<bool>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let mut root = col().key("root").size(320.0, 200.0);
        if *banner {
            root = root.child(text("New banner").key("banner").font(style).size(200.0, 20.0));
        }
        root.child(text("alpha").key("t00").font(style).size(120.0, 20.0).link(Link::new(0..5, "l0")))
            .child(
                text("beta")
                    .key("t00#link-0")
                    .font(style)
                    .size(120.0, 20.0)
                    .text_highlight(TextHighlight::new(0..4, Color::WHITE).key("mk")),
            )
    }
    let check = |rt: &Runtime<bool>, stage: &str| {
        let els = rt.elements();
        let t00_idx = els.iter().position(|e| e.path == "root/t00").expect("t00");
        let real_idx = els
            .iter()
            .position(|e| e.path == "root/t00#link-0" && e.key.as_deref() == Some("t00#link-0"))
            .expect("real colliding text");
        let link_idx = els
            .iter()
            .position(|e| e.path == "root/t00#link-0" && e.key.as_deref() == Some("l0"))
            .expect("synthetic link");
        assert!(link_idx > real_idx, "{stage}: synthetic link must follow real text");
        assert_eq!(els[real_idx].role, "text", "{stage}: real entry must be text");
        assert_eq!(els[link_idx].parent, Some(t00_idx), "{stage}: synthetic link parent must be t00");
        let mark = els.iter().find(|e| e.path == "root/t00#link-0#mark-0").expect("highlight mark");
        assert_ne!(mark.parent, Some(link_idx), "{stage}: highlight must not parent to synthetic link");
        assert_eq!(mark.parent, Some(real_idx), "{stage}: highlight parent must be real text index");
        real_idx
    };
    let mut rt = Runtime::new(false, view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    check(&rt, "initial");

    rt.update(|banner, _| *banner = true);
    rt.frame(0.1);
    let real_idx = check(&rt, "after-banner-insert");
    let real_slot = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("t00#link-0")).expect("real slot");
    assert_ne!(real_slot, real_idx, "colliding text slot must differ from output index");
}

#[test]
fn copy_content_and_immediate_copy_use_sorted_ranges_with_provider() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .key("root")
            .size(320.0, 120.0)
            .selection_group(true)
            .selection_copy(|sel| Some(sel.texts().iter().map(|t| t.text()).collect::<Vec<_>>().join("|")))
            .child(text("first").key("a").font(style).selectable(true))
            .child(text("second").key("b").font(style).selectable(true))
            .child(text("third").key("c").font(style).selectable(true))
    }
    crate::runtime::hooks::register_selection();
    let mut rt = Runtime::new((), view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let a = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("a")).expect("a");
    let c = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("c")).expect("c");
    rt.core_mut().select_span(a, c);
    assert_eq!(rt.copy_content().map(|(t, _)| t).as_deref(), Some("first|second|third"));

    let mut job = rt.begin_selection_copy().expect("copy job");
    let SelectionCopyStep::Complete(res) = rt.step_selection_copy(&mut job, SelectionCopyBudget::default()) else {
        panic!("expected immediate completion");
    };
    assert_eq!(res.text(), "first|second|third");
}

#[test]
fn sorted_selection_ranges_rejects_unsorted_and_matches_painted_into() {
    let empty = SortedSelectionRanges::EMPTY;
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    assert!(empty.as_slice().is_empty());
    assert_eq!(empty.range_in(0), None);
    assert_eq!(SortedSelectionRanges::default(), empty);
    assert_eq!(SortedSelectionRanges::from_slice(&[]), Some(empty));

    let unsorted = [(2, 0, 1), (1, 0, 1)];
    assert_eq!(SortedSelectionRanges::from_slice(&unsorted), None);
    assert_eq!(SortedSelectionRanges::from_slice(&[(1, 0, 1), (3, 0, 1), (2, 0, 1)]), None);
    assert_eq!(range_in(&unsorted, 2), Some((0, 1)));
    assert_eq!(range_in(&unsorted, 1), Some((0, 1)));

    let dup = [(2, 0, 5), (5, 1, 4), (5, 2, 9), (5, 0, 1), (10, 3, 7)];
    let sorted = SortedSelectionRanges::from_slice(&dup).expect("sorted duplicate slice");
    assert!(!sorted.is_empty());
    assert_eq!(sorted.len(), dup.len());
    assert_eq!(sorted.as_slice(), dup.as_slice());
    assert_eq!(sorted.range_in(5), Some((1, 4)));
    for q in 0..=11 {
        assert_eq!(sorted.range_in(q), range_in(&dup, q));
    }

    let rows: Vec<String> = (0..8).map(|i| format!("Row {i:03}")).collect();
    let mut rt = virtual_list_runtime(rows);
    let slots: Vec<usize> = (0..8).map(|i| slot_by_key(&rt, &format!("msg-{i:03}"))).collect();

    let mut buf = Vec::with_capacity(16);
    let ptr = buf.as_ptr();
    let initial = rt.core().painted_selection_ranges_sorted_into(&mut buf);
    assert!(initial.is_empty());
    assert_eq!(initial.len(), 0);
    assert!(initial.as_slice().is_empty());
    assert_eq!(buf.as_ptr(), ptr);

    let rev_keys: Vec<String> = (0..8).rev().map(|i| format!("msg-{i:03}")).collect();
    {
        let v = rt.core_mut().commit.virtuals.get_mut(LIST_PATH).expect("virtual list");
        v.set_keys(rev_keys, 2, None);
        v.range = 0..8;
    }
    let start = VirtualSelectionEndpoint::new(LIST_PATH, "msg-007", "", 4);
    let end = VirtualSelectionEndpoint::new(LIST_PATH, "msg-000", "", 5);
    assert!(rt.set_virtual_selection(start, end));

    let painted = rt.core().painted_selection_ranges_sorted_into(&mut buf);
    assert!(!painted.is_empty());
    assert_eq!(painted.len(), 8);
    assert!(painted.as_slice().is_sorted_by_key(|r| r.0));
    assert_eq!(painted.as_slice()[0], (slots[0], 0, 5));
    assert_eq!(painted.as_slice()[7], (slots[7], 4, 7));
    for &(slot, a, b) in painted.as_slice() {
        assert_eq!(painted.range_in(slot), Some((a, b)));
    }
    assert_eq!(painted.range_in(usize::MAX), None);
    assert_eq!(buf.as_ptr(), ptr);

    {
        let v = rt.core_mut().commit.virtuals.get_mut(LIST_PATH).expect("virtual list");
        v.keys[2] = v.keys[1].clone();
    }
    let dup_start = VirtualSelectionEndpoint::new(LIST_PATH, "msg-007", "", 4);
    let dup_end = VirtualSelectionEndpoint::new(LIST_PATH, "msg-000", "", 5);
    assert!(rt.set_virtual_selection(dup_start, dup_end));
    let dup_painted = rt.core().painted_selection_ranges_sorted_into(&mut buf);
    assert!(dup_painted.as_slice().is_sorted_by_key(|r| r.0));
    assert_eq!(dup_painted.as_slice().iter().filter(|r| r.0 == slots[6]).count(), 2);
    assert_eq!(dup_painted.range_in(slots[6]), Some((0, 7)));
    assert_eq!(dup_painted.range_in(slots[6]), range_in(dup_painted.as_slice(), slots[6]));
}

#[test]
fn paint_selectable_text_sorted_hook_matches_paired_raw_and_falls_back() {
    use crate::runtime::RuntimeCore;
    use crate::runtime::hooks::selection::{
        RawSelectablePaintFn, SortedSelectablePaintFn, resolve_sorted_selectable_paint,
    };
    use crate::runtime::paint::inh::ScaleMotion;
    use crate::runtime::paint::state::TextLeaf;

    fn raw_a(_: &mut RuntimeCore, leaf: &mut TextLeaf, _: &[(usize, usize, usize)], _: &[(usize, usize, usize)]) {
        leaf.text_start = 1;
    }
    fn raw_b(_: &mut RuntimeCore, leaf: &mut TextLeaf, _: &[(usize, usize, usize)], _: &[(usize, usize, usize)]) {
        leaf.text_start = 2;
    }
    fn sorted_a(_: &mut RuntimeCore, leaf: &mut TextLeaf, _: SortedSelectionRanges<'_>, _: &[(usize, usize, usize)]) {
        leaf.text_start = 3;
    }

    assert!(resolve_sorted_selectable_paint(raw_a as RawSelectablePaintFn, None).is_none());
    assert!(
        resolve_sorted_selectable_paint(
            raw_b as RawSelectablePaintFn,
            Some((raw_a as RawSelectablePaintFn, sorted_a as SortedSelectablePaintFn)),
        )
        .is_none()
    );
    let matched = resolve_sorted_selectable_paint(
        raw_a as RawSelectablePaintFn,
        Some((raw_a as RawSelectablePaintFn, sorted_a as SortedSelectablePaintFn)),
    )
    .expect("matching raw hook must resolve its paired sorted hook");
    assert!(std::ptr::fn_addr_eq(matched, sorted_a as SortedSelectablePaintFn));

    crate::runtime::hooks::register_selection();
    let mut rt = virtual_list_runtime(vec!["Row 000".to_owned()]);
    let mut leaf = TextLeaf {
        i: 0, text_start: 0, s: 1.0, srgb: false, now: 0.0, r: [0.0; 4], o: 1.0,
        color: crate::color::Color::TRANSPARENT, tk: 1.0, raster: 1.0,
        scale_motion: ScaleMotion::Still, gliding: false, resting_image: false,
        place_masks: false, direct: false, ins: [0.0; 4], x0: 0.0, x1: 0.0, y0: 0.0, y1: 0.0,
        origin: [0.0; 2], rest_origin: [0.0; 2], still_origin: None, glide: [0.0; 2],
        off: [0.0; 2], clip: [0.0; 4], fade: [0.0; 4], shown: [0.0; 2], shown_x: [0.0; 2],
        text_fades: false, loop_vis: false, input_caret: None, caret: None, selected_ink: None,
        rows: 0.0..0.0, inline_image_wake: None, ca_caret_eligible: false, caret_mark: 0,
    };
    let ranges = [(0, 0, 1)];
    let sorted = SortedSelectionRanges::from_slice(&ranges).expect("sorted single range");
    rt.core_mut().paint_selectable_text_sorted(&mut leaf, sorted, &[]);
    assert_eq!(leaf.text_start, 0);
}
