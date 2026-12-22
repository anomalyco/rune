#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use super::prune::REVEALS_KEPT;
use crate::{Env, GrowthSpec, ScrollSpec, col, el, text};

#[test]
fn static_scales_entry_is_pruned_when_exit_finishes() {
    fn view(present: &bool, _: &mut Cx<bool>) -> El {
        col().key("root").size(200.0, 200.0).children(
            present.then(|| el().key("scaled").size(40.0, 40.0).scale(1.5)),
        )
    }
    let mut rt = Runtime::new(true, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("scaled")).unwrap().id;
    assert!(rt.paint.tracks_static_scale(id), "scaled node is tracked in static_scales");

    rt.update(|on, _| *on = false);
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        if !rt.tree.find_slot(|n| n.id == id).is_some() { break; }
    }
    assert!(!rt.tree.find_slot(|n| n.id == id).is_some(), "scaled node finished exiting");
    assert!(!rt.paint.tracks_static_scale(id), "exited node's static_scales entry must be pruned without waiting for another commit");
}

#[test]
fn launch_for_exited_flight_is_dropped_when_exit_finishes() {
    #[derive(Default)]
    struct S { show_target: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("root").size(300.0, 200.0)
            .child(text("hello").key("src"))
            .children(s.show_target.then(|| {
                el().key("dst").absolute(150.0, 120.0).size(80.0, 24.0).child(text("hello"))
            }))
    }
    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.show_target = true;
        tx.launch("src", "dst");
    });
    rt.frame(1.0 / 60.0);
    let dst_id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("dst")).unwrap().id;
    assert!(rt.motion.flying.iter().any(|f| f.0 == dst_id), "launched node is flying");
    assert!(rt.motion.launches().flying(dst_id), "launch state tracks airborne flight");

    // Remove the flying destination with an animated exit while still airborne.
    rt.update(|s, _| s.show_target = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.tree.find_slot(|n| n.id == dst_id).is_some(), "destination stays mounted while exiting");
    assert!(rt.motion.flying.iter().any(|f| f.0 == dst_id), "exiting flight stays lifted");

    // Let the exit finish with no further commit.
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        if !rt.tree.find_slot(|n| n.id == dst_id).is_some() { break; }
    }
    assert!(!rt.tree.find_slot(|n| n.id == dst_id).is_some(), "destination finished exiting");
    assert!(!rt.motion.flying.iter().any(|f| f.0 == dst_id), "exited flight left flying");
    assert!(!rt.motion.launches().flying(dst_id), "airborne launch entry must be dropped when its exiting flight is pruned");
}

#[test]
fn reveals_stay_bounded_across_instant_unmounts_in_commit_apply() {
    #[derive(Default)]
    struct S { n: usize, present: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("root").w(300.0).children(
            s.present.then(|| col().key(format!("p{}", s.n)).child(text("a b c").key("t").w_full().wrap().reveal(0.2))),
        )
    }
    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mounted = rt.tree.path_ids.len();
    let mut instant_tx = Tx::default();
    instant_tx.instant();
    let count = REVEALS_KEPT * 2;
    for n in 0..count {
        rt.state.n = n;
        rt.state.present = true;
        rt.commit(&Tx::default());
        rt.state.present = false;
        rt.commit(&instant_tx);
    }
    assert_eq!(rt.motion.reveals_map().len(), REVEALS_KEPT, "commit apply must cap orphan reveals even without prune_exited");
    assert!(rt.motion.reveals_kept_len() <= REVEALS_KEPT, "{} orphans tracked", rt.motion.reveals_kept_len());
    // At most the mounted paths, the REVEALS_KEPT orphan reveal paths, and the last unmounted parent still waiting for prune_exited.
    assert!(rt.tree.path_ids.len() <= mounted + REVEALS_KEPT + 1, "{} paths kept", rt.tree.path_ids.len());
}

#[test]
fn resident_caches_and_node_flags_clear_when_exit_finishes() {
    fn view(present: &bool, _: &mut Cx<bool>) -> El {
        col().key("root").size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).children(
            present.then(|| {
                col().key("section").w_full().h(300.0)
                    .child(el().key("hdr").w_full().h(24.0).sticky_top(0.0).cache())
            }),
        )
    }
    let mut rt = Runtime::new(true, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let hdr_id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("hdr")).unwrap().id;
    assert!(rt.tree.has_sticky, "sticky header sets has_sticky");
    assert!(rt.tree.has_cache, "cached header sets has_cache");
    // Simulate a resident GPU cache entry with no CPU-side node_caches entry.
    rt.paint.node_caches.or_insert().clear();
    rt.text.atlas.resident_caches.insert(hdr_id.0, 42);

    rt.update(|on, _| *on = false);
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        if !rt.tree.find_slot(|n| n.id == hdr_id).is_some() { break; }
    }
    assert!(!rt.tree.find_slot(|n| n.id == hdr_id).is_some(), "section finished exiting");
    assert!(!rt.tree.has_sticky, "has_sticky clears when the last sticky node finishes exiting");
    assert!(!rt.tree.has_cache, "has_cache clears when the last cached node finishes exiting");
    assert!(!rt.text.atlas.resident_caches.contains_key(&hdr_id.0), "resident_caches clears even if node_caches was empty");
}

#[test]
fn virtual_list_stays_during_exit_and_prunes_when_exit_finishes() {
    fn view(present: &bool, _: &mut Cx<bool>) -> El {
        col().key("root").size(200.0, 200.0).children(
            present.then(|| {
                col().key("vp").size(200.0, 120.0).scroll(ScrollSpec { stick_bottom: false }).child(
                    col().key("list").w_full().growth(GrowthSpec::default()).virtualize(20.0)
                        .children((0..10).map(|i| el().key(format!("r{i}")).w_full().h(20.0))),
                )
            }),
        )
    }
    let mut rt = Runtime::new(true, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let list_path = "root/vp/list";
    assert!(rt.commit.virtuals.contains_key(list_path), "virtual list registered");

    rt.update(|on, _| *on = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.tree.find_slot(|n| n.path == list_path).is_some(), "list stays in nodes mid-exit");
    assert!(rt.commit.virtuals.contains_key(list_path), "virtual metadata stays while exiting");

    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        if !rt.tree.find_slot(|n| n.path == list_path).is_some() { break; }
    }
    assert!(!rt.tree.find_slot(|n| n.path == list_path).is_some(), "list finished exiting");
    assert!(rt.commit.virtuals.is_empty(), "virtual metadata pruned when exit finishes");
}

#[test]
fn removed_scroll_viewport_forgets_offset_across_exit_and_instant_unmount() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Mode { Fade, PageInstant, RowInstant, TxInstant }

    struct S {
        page: usize,
        mode: Mode,
    }

    fn page(i: usize, s: &S) -> El {
        let rows = (0..30).map(|r| el().key(format!("p{i}-r{r}")).h(30.0).w_full().child(text(format!("row {r}"))));
        let body = col()
            .key(format!("p{i}-scroll"))
            .h(150.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(col().key(format!("p{i}-content")).children(rows));
        let p = col().key(format!("page{i}")).grid_cell(0).child(body);
        if s.mode == Mode::PageInstant { p.instant_changes() } else { p }
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let stack = crate::row().key("stack").equal_columns(1).w(300.0).child(page(s.page, s));
        col().child(if s.mode == Mode::RowInstant { stack.instant_changes() } else { stack })
    }

    for mode in [Mode::Fade, Mode::PageInstant, Mode::RowInstant, Mode::TxInstant] {
        let mut rt = Runtime::new(S { page: 0, mode }, view, (500.0, 400.0), Env::new(false, 1.0));
        rt.frame(0.0);
        for _ in 0..3 { rt.frame(1.0 / 60.0); }

        let scroll_el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("p0-scroll")).unwrap();
        let scroll_id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("p0-scroll")).unwrap().id;
        let scroll_path = rt.tree.iter_nodes().find(|n| n.id == scroll_id).unwrap().path.clone();
        rt.pointer_move(scroll_el.rect[0] + 10.0, scroll_el.rect[1] + 10.0);
        for _ in 0..2 { rt.frame(1.0 / 60.0); }
        rt.wheel(scroll_el.rect[0] + 10.0, scroll_el.rect[1] + 10.0, -200.0);
        for _ in 0..60 { rt.frame(1.0 / 60.0); }

        let before = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("p0-content")).unwrap().scrolled;
        assert!(before[1] > 100.0, "{mode:?}: expected viewport to scroll down, got {before:?}");

        rt.update(|s, tx| {
            s.page = 1;
            if s.mode == Mode::TxInstant { tx.instant(); }
        });
        rt.frame(1.0 / 60.0);

        if matches!(mode, Mode::Fade | Mode::PageInstant) {
            assert!(rt.scroll.scrolls.contains_key(&scroll_id), "{mode:?}: exiting viewport keeps its scroll offset mid-fade");
        } else {
            assert!(!rt.scroll.scrolls.contains_key(&scroll_id), "{mode:?}: instantly unmounted viewport drops its scroll state immediately");
            assert!(!rt.tree.path_ids.contains_key(&scroll_path), "{mode:?}: instantly unmounted viewport drops its path_ids entry");
        }

        for _ in 0..60 { rt.frame(1.0 / 60.0); }
        assert!(!rt.scroll.scrolls.contains_key(&scroll_id), "{mode:?}: removed viewport must not retain scroll state");

        rt.update(|s, tx| {
            s.page = 0;
            if s.mode == Mode::TxInstant { tx.instant(); }
        });
        for _ in 0..40 { rt.frame(1.0 / 60.0); }

        let back = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("p0-content")).unwrap().scrolled;
        assert_eq!(back, [0.0, 0.0], "{mode:?}: remounted viewport must come back at offset 0");
    }
}

#[test]
fn directly_unmounted_scroll_viewport_forgets_offset_before_next_frame() {
    fn view(present: &bool, _: &mut Cx<bool>) -> El {
        col().key("root").size(300.0, 200.0).children(present.then(|| {
            col().key("vp").size(200.0, 100.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("content").children((0..20).map(|r| el().key(format!("r{r}")).h(30.0).w_full())),
            )
        }))
    }

    let mut rt = Runtime::new(true, view, (300.0, 200.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let scroll_id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("vp")).unwrap().id;
    rt.scroll.scrolls.get_mut(&scroll_id).unwrap().offset = 180.0;

    let mut instant_tx = Tx::default();
    instant_tx.instant();
    rt.state = false;
    rt.commit(&instant_tx);
    assert!(!rt.scroll.scrolls.contains_key(&scroll_id), "directly unmounted viewport drops scroll state on commit");

    rt.state = true;
    rt.commit(&Tx::default());
    let new_id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("vp")).unwrap().id;
    assert_eq!(rt.scroll.scrolls[&new_id].offset, 0.0, "remounted viewport starts at offset 0");
}

#[test]
fn virtual_list_path_reused_by_unkeyed_element_prunes_and_places_children() {
    use std::borrow::Cow;

    struct S {
        list: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let body = if s.list {
            col()
                .w_full()
                .min_h(0.0)
                .virtual_rows(40, 30.0, |_: &S, i| Cow::Owned(format!("row-{i}")), |_: &S, _| el().w_full().h(30.0).child(text("row")))
                .growth(GrowthSpec::default())
        } else {
            col().child(text("a")).child(text("b"))
        };
        col()
            .key("pane")
            .size(400.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(col())
            .child(body)
    }

    let mut rt = Runtime::new(S { list: true }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.1);
    assert!(rt.commit.virtuals.contains_key("pane/#1"), "virtual list registered at unkeyed path");
    assert!(rt.commit.virtuals["pane/#1"].before > 0.0, "sticky list culled rows above the viewport");

    rt.update(|s, _| s.list = false);
    rt.frame(0.1);
    assert!(rt.commit.virtuals.is_empty(), "reused non-virtual path drops stale virtual metadata on commit");
    let first_text = rt.elements().into_iter().find(|e| e.text.as_deref() == Some("a")).expect("replacement text mounted");
    assert!(
        (first_text.rect[1] - first_text.target[1]).abs() < 1.0,
        "replacement child must not be shifted by stale virtual before offset: rect={:?} target={:?}",
        first_text.rect,
        first_text.target,
    );

    rt.frame(0.1);
    assert!(rt.commit.virtuals.is_empty(), "stale virtual metadata stays gone on subsequent frames");

    rt.update(|s, _| s.list = true);
    rt.frame(0.1);
    assert!(rt.commit.virtuals.contains_key("pane/#1"), "virtual list re-registers when swapped back");
}

#[test]
fn virtual_list_path_reused_by_wrapper_with_inner_virtual_list_is_not_nested() {
    use std::borrow::Cow;

    struct S {
        wrapped: bool,
    }

    fn make_list() -> El {
        col()
            .w_full()
            .min_h(0.0)
            .virtual_rows(10, 20.0, |_: &S, i| Cow::Owned(format!("row-{i}")), |_: &S, _| el().w_full().h(20.0))
            .growth(GrowthSpec::default())
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let body = if s.wrapped {
            col().w_full().child(make_list().key("inner"))
        } else {
            make_list()
        };
        col()
            .key("pane")
            .size(400.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(col())
            .child(body)
    }

    let mut rt = Runtime::new(S { wrapped: false }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.commit.virtuals.contains_key("pane/#1"));

    rt.update(|s, _| s.wrapped = true);
    rt.frame(0.1);
    assert!(!rt.commit.virtuals.contains_key("pane/#1"), "outer stale path pruned");
    assert!(rt.commit.virtuals.contains_key("pane/#1/inner"), "inner virtual list registered");
    assert!(!rt.commit.virtuals["pane/#1/inner"].nested, "inner list is not nested in a stale non-virtual wrapper");
}

/// Closing a tab that held a growth stack drops the stack and its rows' tracks, and with them
/// the ids of their paths, so tabs opened and closed over a session don't pile up.
#[test]
fn a_closed_tabs_growth_stack_is_pruned_with_its_paths() {
    fn view(tab: &Option<usize>, _: &mut Cx<Option<usize>>) -> El {
        col().key("root").size(200.0, 200.0).children(tab.map(|n| {
            col().key(format!("tab{n}")).w_full().h_full().scroll(ScrollSpec { stick_bottom: true })
                .child(col().key("rows").w_full().growth(GrowthSpec::default())
                    .children((0..3).map(|i| el().key(format!("r{i}")).w_full().h(20.0))))
        }))
    }
    let mut rt = Runtime::new(Some(0), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let stack = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("rows")).unwrap().id;
    let rows: Vec<NodeId> = rt.tree.iter_nodes().filter(|n| n.key.as_deref().is_some_and(|k| k.starts_with('r') && k != "rows" && k != "root")).map(|n| n.id).collect();
    assert_eq!(rows.len(), 3);
    assert!(rt.motion.stacks.contains_key(&stack), "the open tab's stack is tracked");
    rt.update(|tab, tx| { tx.instant(); *tab = None; });
    rt.frame(1.0 / 60.0);
    assert!(!rt.tree.node_index.contains_key(&stack), "the tab closed");
    assert!(!rt.motion.stacks.contains_key(&stack), "its stack is pruned");
    assert!(rows.iter().all(|id| !rt.motion.grows.contains_key(id)), "and its rows' tracks");
    assert!(!rt.tree.path_ids.values().any(|id| *id == stack || rows.contains(id)), "their path ids go with them");
}

#[test]
fn input_scroll_prunes_on_direct_unmount_and_keeps_mounted_sibling() {
    struct S {
        show_gone: bool,
        show_stay: bool,
        badge: bool,
        gone: crate::TextEdit,
        stay: crate::TextEdit,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let style = crate::TextStyle::new(16.0, 400.0);
        col().key("root").size(200.0, 120.0)
            .children(s.show_gone.then(|| {
                crate::text_input(&s.gone, style)
                    .single_line()
                    .label("Gone")
                    .key("gone")
                    .size(100.0, 24.0)
                    .on_edit(|s: &mut S| &mut s.gone)
            }))
            .children(s.show_stay.then(|| {
                crate::text_input(&s.stay, style)
                    .single_line()
                    .label("Stay")
                    .key("stay")
                    .size(100.0, 24.0)
                    .on_edit(|s: &mut S| &mut s.stay)
            }))
            .children(s.badge.then(|| text("ok").key("badge")))
    }

    let long = "a very long search query that keeps going past the edge";
    for (reduced_motion, tx_instant) in [(true, false), (false, true)] {
        let mut gone = crate::TextEdit::new(long);
        gone.focused = true;
        let stay = crate::TextEdit::new(long);

        let mut rt = Runtime::new(
            S { show_gone: true, show_stay: true, badge: false, gone, stay },
            view,
            (200.0, 120.0),
            Env::new(reduced_motion, 2.0),
        );
        rt.frame(0.0);
        let gone_path = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("gone")).unwrap().path.clone();
        let stay_path = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("stay")).unwrap().path.clone();
        assert!(rt.edit.input_scroll[gone_path.as_str()] > 100.0, "gone input scrolled");

        // Directly unmount the scrolled focused input without blurring it first, while focusing its sibling.
        rt.update(|s, tx| {
            s.show_gone = false;
            s.stay.focused = true;
            if tx_instant { tx.instant(); }
        });
        rt.frame(1.0 / 60.0);
        assert!(
            !rt.edit.input_scroll.contains_key(gone_path.as_str()),
            "direct unmount (reduced_motion={reduced_motion}, tx_instant={tx_instant}) must prune input_scroll",
        );
        let stay_scroll = rt.edit.input_scroll.get(stay_path.as_str()).copied().unwrap_or(0.0);
        assert!(stay_scroll > 100.0, "mounted single-line sibling must scroll and stay tracked");

        // An unrelated commit keeps the mounted single-line field's input_scroll intact.
        rt.update(|s, tx| {
            s.badge = true;
            if tx_instant { tx.instant(); }
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.edit.input_scroll.get(stay_path.as_str()).copied(), Some(stay_scroll));

        // Directly unmounting the remaining scrolled focused field leaves input_scroll empty.
        rt.update(|s, tx| {
            s.show_stay = false;
            if tx_instant { tx.instant(); }
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.edit.input_scroll.is_empty(), "all unmounted single-line fields pruned");
    }
}

#[test]
fn input_scroll_prunes_when_unpainted_exit_finishes() {
    struct S {
        present: bool,
        edit: crate::TextEdit,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let style = crate::TextStyle::new(16.0, 400.0);
        col().key("root").size(200.0, 80.0).children(s.present.then(|| {
            crate::text_input(&s.edit, style)
                .single_line()
                .label("Fading")
                .key("fading")
                .size(100.0, 24.0)
                .transition(crate::Transition::opacity())
                .on_edit(|s: &mut S| &mut s.edit)
        }))
    }

    let mut edit = crate::TextEdit::new("a very long search query that keeps going past the edge");
    edit.focused = true;
    let mut rt = Runtime::new(S { present: true, edit }, view, (200.0, 80.0), Env::new(false, 2.0));
    rt.frame(0.0);
    let path = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("fading")).unwrap().path.clone();
    assert!(rt.edit.input_scroll[path.as_str()] > 100.0, "input scrolled before unmount");

    // Start an animated exit without painting it (as when scrolled out of view).
    rt.state.present = false;
    rt.commit(&Tx::default());
    assert!(rt.tree.find_slot(|n| n.path == path).is_some(), "field stays mounted while exiting");
    assert!(rt.edit.input_scroll.contains_key(path.as_str()), "commit keeps input_scroll while exiting node is still in tree");

    // Once the exit finishes and prunes with no further commit, input_scroll is cleaned up too.
    rt.scene.set_time(10.0);
    rt.scene.frame();
    rt.prune_exited();
    assert!(!rt.tree.find_slot(|n| n.path == path).is_some(), "field finished exiting");
    assert!(!rt.edit.input_scroll.contains_key(path.as_str()), "prune_exited must prune finished exiting field's input_scroll");
}

#[test]
fn input_scroll_prunes_on_multiline_replacement_and_stays_bounded_across_unmounts() {
    struct S {
        key_id: Option<usize>,
        single_line: bool,
        edit: crate::TextEdit,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let style = crate::TextStyle::new(16.0, 400.0);
        col().key("root").size(200.0, 80.0).children(s.key_id.map(|k| {
            let input = crate::text_input(&s.edit, style)
                .label("Field")
                .key(format!("field-{k}"))
                .size(100.0, 24.0)
                .on_edit(|s: &mut S| &mut s.edit);
            if s.single_line { input.single_line() } else { input }
        }))
    }

    let mut edit = crate::TextEdit::new("a very long search query that keeps going past the edge");
    edit.focused = true;
    let mut rt = Runtime::new(S { key_id: Some(0), single_line: true, edit }, view, (200.0, 80.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let path0 = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("field-0")).unwrap().path.clone();
    assert!(rt.edit.input_scroll[path0.as_str()] > 100.0);

    // Switching the same path to multi-line prunes its stale single-line scroll entry.
    rt.update(|s, _| s.single_line = false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.edit.input_scroll.contains_key(path0.as_str()), "multi-line replacement must prune stale input_scroll");

    // Repeated direct mounts and unmounts of distinct keyed focused inputs never accumulate entries.
    for k in 1..=40 {
        rt.update(|s, _| {
            s.single_line = true;
            s.key_id = Some(k);
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.edit.input_scroll.len(), 1, "only the currently mounted field is tracked (step {k})");
    }
    rt.update(|s, _| s.key_id = None);
    rt.frame(1.0 / 60.0);
    assert!(rt.edit.input_scroll.is_empty(), "unmounting the last single-line field leaves input_scroll empty");
}

#[test]
fn incremental_path_ids_pruning_matches_full_retain_including_parked_and_reveals() {
    use crate::memo;

    struct S {
        show_tab: bool,
        show_rev: bool,
        dyn_count: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let tab = s.show_tab.then(|| {
            memo("parked-tab", 0u32, || {
                col()
                    .w_full()
                    .children((0..12).map(|i| el().key(format!("p{i}")).h(16.0).child(text(format!("parked {i}")))))
            })
        });
        let rev = s.show_rev.then(|| {
            text("streaming words stay pinned").key("rev").w(200.0).wrap().reveal(0.2)
        });
        col()
            .key("root")
            .size(320.0, 400.0)
            .children((0..120).map(|i| el().key(format!("s{i}")).h(12.0)))
            .children((0..s.dyn_count).map(|i| el().key(format!("d{i}")).h(12.0)))
            .children(tab)
            .children(rev)
    }

    let mut rt = Runtime::new(
        S { show_tab: true, show_rev: true, dyn_count: 6 },
        view,
        (320.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let parked_paths: Vec<(String, NodeId)> = rt
        .tree
        .iter_nodes()
        .filter(|n| n.path.contains("parked-tab"))
        .map(|n| (n.path.to_string(), n.id))
        .collect();
    assert!(parked_paths.len() >= 12);
    let rev_path = rt
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("rev"))
        .unwrap()
        .path
        .to_string();
    let rev_id = rt.tree.path_ids[rev_path.as_str()];

    // Park `parked-tab` and unmount `rev` (keeping `rev` pinned by `motion.has_reveal`).
    rt.update(|s, tx| {
        s.show_tab = false;
        s.show_rev = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.commit.memo_reuse.parked.parked_id_count() >= 12, "parked tab must register parked_ids");
    assert!(rt.motion.has_reveal(rev_id), "unmounted reveal must remain pinned");
    for (p, id) in &parked_paths {
        assert_eq!(rt.tree.path_ids.get(p.as_str()).copied(), Some(*id));
    }
    assert_eq!(rt.tree.path_ids.get(rev_path.as_str()).copied(), Some(rev_id));

    // Unmount 3 dynamic rows out of ~150 paths (`3 * 4 < 150`): must take O(removed) incremental path!
    super::prune::reset_path_prune_stats();
    rt.update(|s, tx| {
        s.dyn_count = 3;
        tx.instant();
    });
    rt.frame(2.0 / 60.0);
    let (inc, full) = super::prune::path_prune_stats();
    assert!(
        inc >= 1 && full == 0,
        "small unmount must use O(removed) incremental path_ids prune (inc={inc}, full={full})"
    );

    // Every unmounted dynamic row is pruned while every live, parked, and reveal-pinned path survives.
    for i in 3..6 {
        assert!(
            !rt.tree.path_ids.contains_key(format!("root/d{i}").as_str()),
            "unmounted root/d{i} must be pruned"
        );
    }
    for i in 0..3 {
        assert!(rt.tree.path_ids.contains_key(format!("root/d{i}").as_str()));
    }
    for (p, id) in &parked_paths {
        assert_eq!(
            rt.tree.path_ids.get(p.as_str()).copied(),
            Some(*id),
            "parked path {p} must survive incremental prune"
        );
    }
    assert_eq!(
        rt.tree.path_ids.get(rev_path.as_str()).copied(),
        Some(rev_id),
        "reveal-pinned path must survive incremental prune"
    );

    // Exact parity check against full `retain` predicate.
    let expected: HashSet<(String, NodeId)> = rt
        .tree
        .path_ids
        .iter()
        .filter(|(_, id)| {
            rt.tree.node_index.contains_key(id)
                || rt.commit.memo_reuse.parked.contains_node_id(**id)
                || rt.scroll.scrolls.contains_key(id)
                || rt.motion.stacks.contains_key(id)
                || rt.motion.grows.contains_key(id)
                || rt.motion.has_reveal(**id)
        })
        .map(|(p, &id)| (p.to_string(), id))
        .collect();
    let actual: HashSet<(String, NodeId)> = rt
        .tree
        .path_ids
        .iter()
        .map(|(p, &id)| (p.to_string(), id))
        .collect();
    assert_eq!(actual, expected, "incremental path_ids prune must match full retain identically");

    // Once the reveal expires, the next incremental prune retires both the newly unmounted row and
    // the unpinned reveal path without falling back to a full sweep.
    rt.motion.clear_reveals_for_test();
    super::prune::reset_path_prune_stats();
    rt.update(|s, tx| {
        s.dyn_count = 2;
        tx.instant();
    });
    rt.frame(3.0 / 60.0);
    let (inc2, full2) = super::prune::path_prune_stats();
    assert!(
        inc2 >= 1 && full2 == 0,
        "expired reveal + 1 unmount must stay on incremental prune (inc={inc2}, full={full2})"
    );
    assert!(!rt.tree.path_ids.contains_key("root/d2"));
    assert!(
        !rt.tree.path_ids.contains_key(rev_path.as_str()),
        "expired reveal path must be pruned once unpinned"
    );

    // Idle `rest()` takes the full-retain teardown path and drops parked paths cleanly.
    rt.rest();
    for (p, _) in &parked_paths {
        assert!(!rt.tree.path_ids.contains_key(p.as_str()), "rest() must drop parked path {p}");
    }
    assert!(rt.tree.pinned_unmounted_paths.is_empty());
}

#[test]
fn detached_picked_path_never_evades_pruning_after_active_trim_with_parked_tab() {
    use crate::memo;

    struct S {
        show_tab: bool,
        show_picked: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let tab = s.show_tab.then(|| {
            memo("trim-park-tab", 0u32, || {
                col()
                    .w_full()
                    .children((0..12).map(|i| el().key(format!("tp{i}")).h(12.0).child(text(format!("tp {i}")))))
            })
        });
        let picked = s.show_picked.then(|| el().key("picked-row").h(16.0));
        col()
            .key("root")
            .size(320.0, 400.0)
            .children((0..80).map(|i| el().key(format!("st{i}")).h(12.0)))
            .children(tab)
            .children(picked)
    }

    let mut rt = Runtime::new(
        S { show_tab: true, show_picked: true },
        view,
        (320.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Park the tab, then run active `trim_unused()` so parked `path_ids` entries are stripped
    // while `parked_id_count()` remains non-zero.
    rt.update(|s, tx| {
        s.show_tab = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.commit.memo_reuse.parked.parked_id_count() >= 12);
    rt.core_mut().trim_unused();
    assert!(!rt.tree.parked_paths_exact, "trim_unused() must mark parked path residency unverified");

    // Hold a live `NodePath` clone (simulating a `Picked` reference keeping `strong_count == 3`)
    // across unmount so `NodePath::drop` does not hit `2 -> 1`, then verify it still prunes!
    let picked_path = rt
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("picked-row"))
        .unwrap()
        .path
        .clone();
    assert_eq!(picked_path.strong_count(), 3);

    rt.update(|s, tx| {
        s.show_picked = false;
        tx.instant();
    });
    rt.frame(2.0 / 60.0);
    assert!(
        !rt.tree.path_ids.contains_key(picked_path.as_str()),
        "detached Picked path must never evade pruning even when parked_id_count > 0 after trim_unused"
    );
    // Zero TLS strong `Rc` retention: dropping `picked_path` leaves no background references.
    assert_eq!(picked_path.strong_count(), 1);
    drop(picked_path);
}

#[test]
fn prune_exited_tail_only_preserves_prefix_and_updates_surviving_exit() {
    fn view(show: &bool, _: &mut Cx<bool>) -> El {
        let mut root = col()
            .key("root")
            .size(200.0, 120.0)
            .child(el().key("keep-a").size(40.0, 20.0).fill(crate::Color::BLACK))
            .child(el().key("keep-b").size(40.0, 20.0).fill(crate::Color::BLACK));
        if *show {
            root = root
                .child(
                    el().key("fast-exit")
                        .size(20.0, 20.0)
                        .fill(crate::Color::BLACK)
                        .transition(crate::Transition::opacity()),
                )
                .child(
                    col()
                        .key("slow-exit")
                        .size(20.0, 20.0)
                        .fill(crate::Color::BLACK)
                        .transition(crate::Transition::opacity())
                        .exit_delay(3.0)
                        .child(el().key("slow-child").size(10.0, 10.0).fill(crate::Color::BLACK)),
                );
        }
        root
    }

    let mut rt = Runtime::new(true, view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let id_of = |rt: &Runtime<bool>, k: &str| {
        rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some(k)).unwrap().id
    };
    let keep_b = id_of(&rt, "keep-b");
    let fast_id = id_of(&rt, "fast-exit");
    let slow_id = id_of(&rt, "slow-exit");
    let slow_child_id = id_of(&rt, "slow-child");

    rt.update(|show, _| *show = false);
    rt.frame(1.0 / 60.0);
    let present = rt.tree.present_count();
    assert_eq!(present, 3);
    assert!(rt.tree.live_len() >= present + 2);
    let ptr_before = rt.tree.storage_ptr();
    let prefix_before: Vec<_> = rt.tree
        .iter_present_nodes()
        .map(|n| (n.id, n.taffy, n.parent()))
        .collect();

    for _ in 0..150 {
        rt.frame(1.0 / 60.0);
        if !rt.tree.node_index.contains_key(&fast_id) {
            break;
        }
    }
    assert!(!rt.tree.node_index.contains_key(&fast_id), "fast exit must prune first");
    assert_eq!(rt.tree.storage_ptr(), ptr_before, "tail-only prune must compact in place");
    assert_eq!(rt.tree.present_count(), present);
    for (i, &(id, taffy, parent)) in prefix_before.iter().enumerate() {
        assert_eq!((rt.tree.node(i).id, rt.tree.node(i).taffy, rt.tree.node(i).parent()), (id, taffy, parent));
        assert_eq!(rt.tree.node_index.get(&id), Some(i));
    }
    let slow_idx = rt.tree.node_index.get(&slow_id).expect("slow exit must still be alive");
    assert!(rt.tree.is_exiting(slow_idx) && rt.tree.node(slow_idx).id == slow_id);
    if let Some(child_idx) = rt.tree.node_index.get(&slow_child_id) {
        assert_eq!(rt.tree.node(child_idx).parent(), Some(slow_idx));
    }
    assert!(rt.tree.node_index.is_synced_len(rt.tree.live_len()));

    for _ in 0..360 {
        rt.frame(1.0 / 60.0);
        if !rt.tree.node_index.contains_key(&slow_id) {
            break;
        }
    }
    assert!(!rt.tree.node_index.contains_key(&slow_id), "slow exit must prune once delay finishes");
    assert_eq!(rt.tree.storage_ptr(), ptr_before, "second consecutive prune must stay tail-only");
    assert_eq!(rt.tree.live_len(), present);
    assert!(rt.tree.node_index.is_synced_len(present));

    // External Scene removal of a present node bumps presence_gen and forces the full rebuild path.
    rt.core_mut().ensure_scene_mounted_id(keep_b);
    rt.scene.unmount(keep_b);
    rt.prune_exited();
    assert!(!rt.tree.node_index.contains_key(&keep_b));
    assert_eq!(rt.tree.present_count(), present - 1);
    assert!(rt.tree.node_index.is_synced_len(rt.tree.live_len()));
}

#[test]
fn retained_commits_preserve_mounted_text_layouts_across_rest() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct S {
        tick: u32,
        region: crate::RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        col()
            .key("root")
            .size(200.0, 120.0)
            .child(text("outer-alpha").key("outer-a").size(160.0, 24.0))
            .child(text("outer-beta").key("outer-b").size(160.0, 24.0))
            .child(
                s.region
                    .view("inner", |s: &S, _| {
                        text(format!("tok-{}", s.tick)).key("inner-tok").size(160.0, 24.0)
                    })
                    .size(160.0, 24.0),
            )
    }

    let views = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        S { tick: 0, region: crate::RetainedRegion::new(), root_views: Arc::clone(&views) },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(views.load(Ordering::Relaxed), 1);

    for tick in 1..=6 {
        rt.update_retained(|s, tx| {
            s.tick = tick;
            tx.instant();
            s.region.invalidate();
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(views.load(Ordering::Relaxed), 1, "expected CommitKind::Retained at tick {tick}");
        assert_eq!(rt.stats.layout_commit_kind, Some("retained"));
    }

    rt.rest();
    assert_eq!(
        rt.core().text.cached_layout_count(),
        3,
        "rest() must keep both untouched outer labels and the latest retained text while evicting stale ticks",
    );
}

#[test]
fn prune_exited_disables_tail_only_when_portal_host_exits() {
    const LAYER: crate::OverlayTarget = crate::OverlayTarget::new("prune-portal-layer");

    fn view(show_host: &bool, _: &mut Cx<bool>) -> El {
        let mut root = col().key("root").size(200.0, 120.0).child(
            el().key("owner")
                .size(40.0, 20.0)
                .fill(crate::Color::BLACK)
                .portal(LAYER, el().key("pop").size(30.0, 20.0).fill(crate::Color::BLACK)),
        );
        if *show_host {
            root = root.child(
                el().key("host")
                    .size(100.0, 60.0)
                    .fill(crate::Color::BLACK)
                    .overlay_target(LAYER)
                    .transition(crate::Transition::opacity()),
            );
        }
        root
    }

    let mut rt = Runtime::new(true, view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let host_id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("host")).unwrap().id;
    let pop_id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("pop")).unwrap().id;
    assert!(rt.tree.has_portal);

    // Unmounting the transitioning overlay_target relocates `pop` into `0..present_len` while
    // `Scene` still parents it under exiting `host`.
    rt.update(|show_host, _| *show_host = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.tree.has_portal);
    assert!(rt.tree.node_index.contains_key(&host_id), "host must remain while exiting");
    let pop_idx = rt.tree.node_index.get(&pop_id).expect("relocated portal must remain mounted");
    assert!(rt.tree.is_present(pop_idx));
    assert_eq!(rt.commit.apply_scratch.prefix_present_scene_gen, None);

    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        if !rt.tree.node_index.contains_key(&host_id) {
            break;
        }
    }
    assert!(!rt.tree.node_index.contains_key(&host_id), "host must prune after exit finishes");
    assert_eq!(rt.commit.apply_scratch.prefix_present_scene_gen, None);
    assert!(rt.tree.node_index.is_synced_len(rt.tree.live_len()));
    assert!(rt.tree.iter_nodes().all(|n| rt.core().scene_contains(n.id)));

    // Direct `prune_exited()` right after an instant commit (matching `last_apply_scene_gen`)
    // must also skip tail-only compaction when `host` immediately cascade-unmounts `pop`.
    rt.update(|show_host, tx| {
        *show_host = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let mut tx = crate::Tx::default();
    tx.instant();
    rt.state = false;
    rt.commit(&tx);
    assert!(rt.tree.has_portal);
    assert_eq!(rt.commit.apply_scratch.last_apply_scene_gen, Some(rt.scene.presence_gen()));
    rt.prune_exited();
    assert!(rt.tree.node_index.is_synced_len(rt.tree.live_len()));
    assert!(rt.tree.iter_nodes().all(|n| rt.core().scene_contains(n.id)));
}

#[test]
fn prune_exited_10k_nodes_is_zero_alloc_and_preserves_slot_ids() {
    const KEEP: usize = 9_998;
    fn view(tail: &usize, _: &mut Cx<usize>) -> El {
        col()
            .key("root")
            .size(200.0, 200.0)
            .children((0..KEEP).map(|i| el().key(format!("n{i}")).size(1.0, 1.0)))
            .children((0..*tail).map(|i| {
                el().key(format!("tail{i}"))
                    .absolute(0.0, 0.0)
                    .size(10.0, 10.0)
                    .fill(crate::Color::WHITE)
                    .transition(crate::Transition::opacity())
                    .transition_motion(rune_motion::Curve::linear(0.05), rune_motion::Curve::linear(0.5))
            }))
    }

    let mut rt = Runtime::new(2usize, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.1);
    assert_eq!(rt.core().tree.live_len(), KEEP + 3);

    // Warm up prune_finished, prune_dead, retired_paths, and layout free-list capacity.
    rt.update(|tail, _| *tail = 1);
    rt.frame(1.0 / 60.0);
    for _ in 0..360 {
        rt.frame(1.0 / 60.0);
        if rt.core().tree.exiting_count() == 0 {
            break;
        }
    }
    assert_eq!(rt.core().tree.exiting_count(), 0, "warmup exit must finish and prune");

    let samples: Vec<(NodeId, usize, rune_layout::SlotId)> = ["root/n0", "root/n4999", "root/n9997"]
        .into_iter()
        .map(|p| {
            let id = rt.core().tree.path_ids[p];
            let slot = rt.core().tree.slot_of_id(id).expect("sample node live");
            (id, slot, rt.core().tree.node(slot).taffy)
        })
        .collect();
    let tail0_id = rt.core().tree.path_ids["root/tail0"];

    rt.update(|tail, _| *tail = 0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().tree.exiting_count(), 1, "tail0 must enter exiting_slots");
    assert!(rt.core().tree.exit_slots.is_empty(), "tail removal keeps exit_slots empty");

    let mut t = rt.core().scene.now();
    for _ in 0..360 {
        t += 1.0 / 60.0;
        rt.core_mut().scene.set_time(t);
        let _ = rt.core_mut().scene.frame();
        if !rt.core().scene.contains(tail0_id) {
            break;
        }
    }
    assert!(!rt.core().scene.contains(tail0_id), "tail0 exit must finish in scene");
    assert_eq!(rt.core().tree.exiting_count(), 1, "tail0 stays exiting until prune_exited");

    {
        let core = rt.core_mut();
        let stamp = (core.tree.nodes_gen(), core.scene.presence_gen());
        core.commit.apply_scratch.prefix_present_scene_gen = Some(stamp);
    }
    let before = crate::tooling::test_alloc::allocs();
    rt.core_mut().prune_exited();
    let used = crate::tooling::test_alloc::allocs() - before;

    let core = rt.core();
    let expected_remaining = KEEP + 1;
    assert_eq!(used, 0, "prune_exited allocated {used} times for 10k-node tree");
    assert_eq!(core.tree.slot_cap(), core.commit.layout.slot_len());
    assert_eq!(core.tree.live_len(), expected_remaining);
    assert_eq!(core.tree.exiting_count(), 0);
    for (id, expected_slot, expected_taffy) in samples {
        assert_eq!(core.tree.slot_of_id(id), Some(expected_slot));
        assert_eq!(core.tree.node(expected_slot).taffy, expected_taffy);
    }
}
