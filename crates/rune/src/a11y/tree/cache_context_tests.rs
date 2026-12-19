//! Accessibility walk-cache parity for relations, inherited flags, modal live mute, scroll bounds,
//! help-cut targets, live offsets, copied subtrees, and scoped `focus_only` commits.

use super::*;

#[test]
fn relations_inherited_flags_set_size_and_exiting_tail_parity() {
    struct S {
        ext_title: &'static str,
        show_panel: bool,
        active_opt: &'static str,
        disabled: bool,
        aria_disabled: bool,
        inert: bool,
        read_only: bool,
        sec_press: bool,
        in_group: bool,
        delegated: bool,
        hidden: bool,
        opacity: f32,
        secure: bool,
        show_exiting: bool,
        item_b_size: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().key("root").size(400.0, 900.0);
        for i in 0..6 {
            root = root.child(memo(format!("stay-{i}"), 1u64, move || make_card(i, "stay")));
        }
        root = root.child(text(s.ext_title).key("ext-title").size(120.0, 16.0));
        if s.show_panel {
            root = root.child(col().key("ext-panel").role("tabpanel").label("Panel").size(100.0, 20.0));
        }
        // Memoized subtree holding ARIA relations referencing nodes outside the memo.
        root = root.child(memo("rel-memo", s.active_opt, || {
            let active = s.active_opt;
            col()
                .key("rel-box")
                .role("listbox")
                .focusable(true)
                .active_descendant(active)
                .size(160.0, 50.0)
                .child(
                    row()
                        .key("rel-btn")
                        .role("button")
                        .focusable(true)
                        .labelled_by("ext-title")
                        .described_by("ext-title")
                        .controls("ext-panel")
                        .owns("ext-panel")
                        .size(100.0, 20.0),
                )
                .child(row().key("opt-1").role("option").label("One").size(60.0, 16.0))
                .child(row().key("opt-2").role("option").label("Two").size(60.0, 16.0))
        }));

        // Inherited ancestor state wrapping a permanently memoized subtree (version stays 1).
        let mut host = col().key("inh-host").size(200.0, 80.0).opacity(s.opacity);
        if s.disabled { host = host.disabled(true); }
        if s.aria_disabled { host = host.aria_disabled(true); }
        if s.inert { host = host.inert(); }
        if s.read_only { host = host.read_only(true); }
        if s.sec_press { host = host.on_secondary_press(|_: &mut S, _, _| {}); }
        if s.in_group { host = host.focus_group(); }
        if s.delegated { host = host.on_a11y_action(|_: &mut S, _, _, _| true); }
        if s.hidden { host = host.a11y_hidden(); }
        if s.secure { host = host.secure(); }
        host = host.child(memo("inh-child", 1u64, || {
            col()
                .key("inh-inner")
                .size(180.0, 60.0)
                .child(row().key("inh-opt").role("option").label("Opt").focusable(true).size(100.0, 20.0))
                .child(text("visit link").key("inh-link").link(Link::new(6..10, "go")).size(120.0, 18.0))
        }));
        root = root.child(host);

        // `position_in_set` / `set_size` with mixed levels through non-emitted wrapper memos.
        root = root.child(
            col()
                .key("tree-list")
                .role("tree")
                .size(200.0, 80.0)
                .child(memo("wrap-a", 1u64, || {
                    col().role("none").child(row().key("t-1").role("treeitem").label("T1").level(1).position_in_set(1, 4).size(80.0, 16.0))
                        .child(row().key("t-2").role("treeitem").label("T2").level(2).position_in_set(1, 9).size(80.0, 16.0))
                }))
                .child(memo("wrap-b", s.item_b_size, || {
                    let sz = s.item_b_size;
                    col().role("none").child(row().key("t-3").role("treeitem").label("T3").level(1).position_in_set(2, sz).size(80.0, 16.0))
                })),
        );

        // Exiting child appended to non-contiguous tail of `tree.nodes`.
        let mut exit_host = col().key("exit-host").role("region").label("Exits").size(160.0, 40.0);
        if s.show_exiting {
            exit_host = exit_host.child(text("leaving soon").key("exit-txt").transition(Transition::opacity()).size(120.0, 16.0));
        }
        root.child(exit_host)
            .child(text("after-exit").key("after-exit").size(80.0, 16.0))
    }

    let mut rt = Runtime::new(
        S {
            ext_title: "Title A",
            show_panel: true,
            active_opt: "opt-1",
            disabled: false,
            aria_disabled: false,
            inert: false,
            read_only: false,
            sec_press: false,
            in_group: false,
            delegated: false,
            hidden: false,
            opacity: 1.0,
            secure: false,
            show_exiting: true,
            item_b_size: 4,
        },
        view,
        (400.0, 900.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    let steps: Vec<(&str, Box<dyn FnOnce(&mut S)>)> = vec![
        ("labelled_by target text", Box::new(|s| s.ext_title = "Title B")),
        ("controls target unmount", Box::new(|s| s.show_panel = false)),
        ("controls target remount", Box::new(|s| s.show_panel = true)),
        ("active_descendant move", Box::new(|s| s.active_opt = "opt-2")),
        ("ancestor disabled", Box::new(|s| s.disabled = true)),
        ("ancestor aria_disabled", Box::new(|s| { s.disabled = false; s.aria_disabled = true; })),
        ("ancestor inert", Box::new(|s| { s.aria_disabled = false; s.inert = true; })),
        ("ancestor read_only", Box::new(|s| { s.inert = false; s.read_only = true; })),
        ("ancestor secondary_press", Box::new(|s| s.sec_press = true)),
        ("ancestor focus_group", Box::new(|s| s.in_group = true)),
        ("ancestor delegated a11y", Box::new(|s| s.delegated = true)),
        ("ancestor a11y_hidden", Box::new(|s| s.hidden = true)),
        ("ancestor unhide + low opacity", Box::new(|s| { s.hidden = false; s.opacity = 0.0; })),
        ("ancestor restore opacity + secure", Box::new(|s| { s.opacity = 1.0; s.secure = true; })),
        ("ancestor unsecure", Box::new(|s| s.secure = false)),
        ("set_size update via level<= tie", Box::new(|s| s.item_b_size = 7)),
        ("start exiting tail", Box::new(|s| s.show_exiting = false)),
    ];

    for (name, mutate) in steps {
        rt.update(|s, _| mutate(s));
        step_and_assert(&mut rt, &mut link, &mut mirror, name);
        let st = rt.core().a11y_last_walk_stats();
        assert!(st.subtrees_skipped >= 6, "{name}: steady sibling cards must stay skipped: {st:?}");
    }
    assert_eq!(mirror.by_key("tree-list").unwrap().1.size_of_set(), Some(7));

    // Advance time until exiting child prunes completely and verify post-prune parity.
    for _ in 0..40 {
        rt.frame(0.1);
        if let Some(u) = link.service(&mut rt, "Window") {
            mirror.apply(u);
            mirror.assert_matches_full(&rt, "exit prune frame");
        }
    }
    rt.update(|s, _| s.ext_title = "Title C");
    step_and_assert(&mut rt, &mut link, &mut mirror, "post-exit commit");
}

#[test]
fn modal_live_mute_scroll_bounds_and_announce_queue_preserved() {
    struct S {
        modal_open: bool,
        modal_count: usize,
        live_msg: &'static str,
        rows: usize,
        clip_h: f32,
        other: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut scroller = col()
            .key("scroller")
            .scroll(ScrollSpec::default())
            .size(200.0, 100.0)
            .child(row().key("hdr").role("heading").label("Sticky").sticky_top(0.0).size(180.0, 20.0));
        for i in 0..s.rows {
            scroller = scroller.child(memo(format!("sr-{i}"), 1u64, move || {
                text(format!("Row {i}")).key(format!("sr-txt-{i}")).size(180.0, 25.0)
            }));
        }
        let mut root = col()
            .key("root")
            .size(400.0, 400.0)
            .child(memo("bg-memo", 1u64, || make_card(0, "modal-bg")))
            .child(
                col()
                    .key("bg-live")
                    .live_region(LiveRegion::Polite)
                    .size(200.0, 20.0)
                    .child(text(s.live_msg).key("bg-live-txt").size(180.0, 16.0)),
            )
            .child(scroller)
            .child(
                col()
                    .key("clip-vp")
                    .a11y_clip()
                    .size(160.0, s.clip_h)
                    .child(memo("clipped-memo", 1u64, || {
                        row().key("clipped-btn").role("button").label("Clipped").size(120.0, 60.0)
                    })),
            )
            .child(text(format!("other={}", s.other)).key("other").size(100.0, 16.0));
        if s.modal_open {
            root = root.child(
                col()
                    .key("dlg")
                    .role("dialog")
                    .label("Modal")
                    .modal_trap()
                    .size(200.0, 120.0)
                    .child(text(format!("modal={}", s.modal_count)).key("dlg-txt").size(160.0, 18.0)),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        S { modal_open: false, modal_count: 0, live_msg: "saved", rows: 12, clip_h: 80.0, other: 0 },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // 1. Open modal -> edit inside modal (background memo + hidden live skipped!) -> close modal ->
    //    verify unchanged live region returns muted -> unrelated commit keeps it muted -> changing
    //    live text unmutes it.
    rt.update(|s, _| s.modal_open = true);
    step_and_assert(&mut rt, &mut link, &mut mirror, "open modal");
    assert!(mirror.by_key("bg-live").is_none());

    rt.update(|s, _| s.modal_count = 1);
    step_and_assert(&mut rt, &mut link, &mut mirror, "edit inside modal");
    assert!(rt.core().a11y_last_walk_stats().subtrees_skipped >= 1);

    rt.update(|s, _| s.modal_open = false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "close modal");
    assert_eq!(mirror.by_key("bg-live").unwrap().1.live(), Some(Live::Off));

    rt.update(|s, _| s.other = 1);
    step_and_assert(&mut rt, &mut link, &mut mirror, "unrelated commit keeps live muted");
    assert_eq!(mirror.by_key("bg-live").unwrap().1.live(), Some(Live::Off));

    rt.update(|s, _| s.live_msg = "synced");
    step_and_assert(&mut rt, &mut link, &mut mirror, "live text change unmutes");
    assert_eq!(mirror.by_key("bg-live").unwrap().1.live(), Some(Live::Polite));

    // 2. Scroll without commit (`scrolled_only`), scroll back to 0, then run a non-scroll commit,
    //    plus grow scroll content (`max` changes) and shrink `a11y_clip` viewport.
    rt.update_if(|_, tx| { tx.scroll_to_instant("scroller", 0.0, 80.0); false });
    step_and_assert(&mut rt, &mut link, &mut mirror, "scroll down");
    rt.update_if(|_, tx| { tx.scroll_to_instant("scroller", 0.0, 0.0); false });
    step_and_assert(&mut rt, &mut link, &mut mirror, "scroll back to zero");
    rt.update(|s, _| s.other = 2);
    step_and_assert(&mut rt, &mut link, &mut mirror, "commit after scroll round-trip");
    rt.update(|s, _| s.rows = 18);
    step_and_assert(&mut rt, &mut link, &mut mirror, "grow scroll content max");
    rt.update(|s, _| s.clip_h = 20.0);
    step_and_assert(&mut rt, &mut link, &mut mirror, "shrink a11y_clip viewport");

    // 3. #4430: Same-frame Assertive + Polite `Tx::announce` queue delivers Assertive first, then
    //    Polite on the next turn, while skipping unchanged element subtrees.
    rt.update_if(|_, tx| {
        tx.announce("polite note", LiveRegion::Polite);
        tx.announce("urgent alert", LiveRegion::Assertive);
        false
    });
    step_and_assert(&mut rt, &mut link, &mut mirror, "announce assertive first");
    let ann1 = mirror.nodes.get(&ANNOUNCER).expect("announcer node");
    assert_eq!(ann1.label(), Some("urgent alert"));
    assert_eq!(ann1.live(), Some(Live::Assertive));
    assert_eq!(rt.core().a11y_last_walk_stats().content_hashed, 0);

    step_and_assert(&mut rt, &mut link, &mut mirror, "announce queued polite second");
    let ann2 = mirror.nodes.get(&ANNOUNCER).expect("announcer node");
    assert_eq!(ann2.label().map(|s| s.trim_end_matches('\u{200B}')), Some("polite note"));
    assert_eq!(ann2.live(), Some(Live::Polite));
    assert_eq!(rt.core().a11y_last_walk_stats().content_hashed, 0);
}
#[test]
fn help_cut_target_and_live_offset_bypass_focus_only() {
    struct HelpState;
    fn view_help(_: &HelpState, _: &mut Cx<HelpState>) -> El {
        let mut root = col().key("root").size(320.0, 400.0);
        for i in 0..6 {
            root = root.child(memo(format!("hc-bg-{i}"), 1u64, move || make_card(i, "steady")));
        }
        root.child(
            row()
                .key("tab-card")
                .role("tab")
                .label("Tab")
                .focusable(true)
                .hover_group_pointer()
                .size(120.0, 44.0)
                .help_when_descendant_truncated("title", "Full tab tooltip", None)
                .child(
                    col()
                        .key("title")
                        .size(40.0, 40.0)
                        .child(
                            text("Ok")
                                .key("rest-lbl")
                                .truncate()
                                .size(40.0, 18.0)
                                .group_opacity(1.0, 0.0)
                                .group_focus_within("tab-card"),
                        )
                        .child(
                            text("A very long truncated title string that overflows 40pt")
                                .key("foc-lbl")
                                .truncate()
                                .size(40.0, 18.0)
                                .group_opacity(0.0, 1.0)
                                .group_focus_within("tab-card"),
                        ),
                ),
        )
    }
    let mut rt = Runtime::new(HelpState, view_help, (320.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);
    assert_eq!(mirror.by_key("tab-card").unwrap().1.description(), None);

    let commits = rt.stats.commits;
    focus_no_commit(&mut rt, "tab-card", true);
    step_and_assert(&mut rt, &mut link, &mut mirror, "focus flips help_cut_target opacity");
    assert_eq!(rt.stats.commits, commits);
    assert!(!rt.animating, "pointer hover group must not animate on keyboard focus");
    let st = rt.core().a11y_last_walk_stats();
    assert!(!st.focus_only, "help_cut_target must bypass focus_only: {st:?}");
    assert!(st.subtrees_skipped >= 6, "sibling cards still skipped: {st:?}");
    assert_eq!(mirror.by_key("tab-card").unwrap().1.description(), Some("Full tab tooltip"));

    // Unsmoothed live_offset + focus move must update AccessKit bounds (not take focus_only).
    struct LiveState {
        offset: LiveValue<[f32; 2]>,
    }
    fn view_live(s: &LiveState, _: &mut Cx<LiveState>) -> El {
        let mut root = col().key("root").size(320.0, 400.0);
        for i in 0..6 {
            root = root.child(memo(format!("lo-bg-{i}"), 1u64, move || make_card(i, "steady")));
        }
        root.child(row().key("btn-a").role("button").label("A").focusable(true).size(60.0, 20.0))
            .child(row().key("btn-b").role("button").label("B").focusable(true).size(60.0, 20.0))
            .child(row().key("mover").role("button").label("Mover").size(80.0, 20.0).live_offset(&s.offset))
    }
    let offset = LiveValue::new([0.0_f32, 0.0]);
    let mut rt_lo = Runtime::new(LiveState { offset: offset.clone() }, view_live, (320.0, 400.0), Env::new(true, 1.0));
    rt_lo.frame(0.0);
    let (mut link_lo, mut mirror_lo) = activate_mirror(&mut rt_lo);
    let before_bounds = mirror_lo.by_key("mover").unwrap().1.bounds().expect("initial bounds");

    let lo_commits = rt_lo.stats.commits;
    offset.set([50.0, 12.0]);
    focus_no_commit(&mut rt_lo, "btn-b", false);
    step_and_assert(&mut rt_lo, &mut link_lo, &mut mirror_lo, "live_offset + focus move");
    assert_eq!(rt_lo.stats.commits, lo_commits);
    let lo_st = rt_lo.core().a11y_last_walk_stats();
    assert!(!lo_st.focus_only, "live geometry binding must bypass focus_only: {lo_st:?}");
    assert!(lo_st.subtrees_skipped >= 6, "unmoved sibling cards still skipped: {lo_st:?}");
    let after_bounds = mirror_lo.by_key("mover").unwrap().1.bounds().expect("moved bounds");
    assert!((after_bounds.x0 - (before_bounds.x0 + 50.0)).abs() < 1e-6);
    assert!((after_bounds.y0 - (before_bounds.y0 + 12.0)).abs() < 1e-6);
}

#[test]
fn copied_subtree_rebases_root_up_so_parent_reuses_on_next_commit() {
    struct S {
        extra_child: bool,
        outside: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut head = col().key("fixed-head").size(260.0, 40.0);
        if s.extra_child {
            head = head.child(el().key("extra").size(10.0, 10.0));
        }
        col()
            .key("root")
            .size(320.0, 240.0)
            .child(
                col()
                    .key("wrapper")
                    .role("region")
                    .label("Wrapper")
                    .size(280.0, 120.0)
                    .child(head)
                    .child(memo("stable-card", 1u64, || make_card(0, "fixed"))),
            )
            .child(text(format!("outside={}", s.outside)).key("outside").size(100.0, 16.0))
    }
    let mut rt = Runtime::new(S { extra_child: false, outside: 0 }, view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // Commit 1: `fixed-head` grows in node count (same 40pt height), shifting `stable-card`'s
    // `i - wrapper` offset while `stable-card` itself stays clean and is reused via `copy_subtree`.
    rt.update(|s, _| s.extra_child = true);
    step_and_assert(&mut rt, &mut link, &mut mirror, "shift clean child offset under wrapper");
    let st1 = rt.core().a11y_last_walk_stats();
    assert!(st1.nodes_skipped >= 9, "stable-card must be copied on shift: {st1:?}");

    // Commit 2: mutate only an unrelated sibling outside `wrapper`. With `stable-card.up` rebased,
    // `wrapper` (12 nodes total) must now skip as a single clean subtree.
    rt.update(|s, _| s.outside = 1);
    step_and_assert(&mut rt, &mut link, &mut mirror, "parent wrapper skips after child up rebase");
    let st2 = rt.core().a11y_last_walk_stats();
    assert_eq!(st2.subtrees_skipped, 1, "entire wrapper subtree must skip as one: {st2:?}");
    assert_eq!(st2.nodes_skipped, 12, "all 12 wrapper nodes must be skipped: {st2:?}");
    assert_eq!(st2.nodes_visited, 2, "only root and outside should be visited: {st2:?}");
}

#[test]
fn scoped_focus_only_with_unrelated_input_help_cut_and_live_geometry() {
    struct S {
        ro: TextEdit,
        search: TextEdit,
        offset: LiveValue<[f32; 2]>,
        zoom: LiveValue<f32>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().key("root").size(360.0, 560.0);
        for i in 0..6 {
            root = root.child(memo(format!("sc-bg-{i}"), 1u64, move || make_card(i, "steady")));
        }
        root.child(row().key("btn-a").role("button").label("A").focusable(true).size(60.0, 20.0))
            .child(row().key("btn-b").role("button").label("B").focusable(true).size(60.0, 20.0))
            .child(row().key("btn-c").role("button").label("C").focusable(true).size(60.0, 20.0))
            .child(
                text_input(&s.ro, tok::type_::BODY)
                    .key("ro-field")
                    .label("Read only")
                    .select_all_on_focus(true)
                    .size(200.0, 24.0),
            )
            .child(
                text_input(&s.search, tok::type_::BODY)
                    .key("search")
                    .label("Search")
                    .on_edit(|s: &mut S| &mut s.search)
                    .size(200.0, 24.0),
            )
            .child(
                row()
                    .key("tab-card")
                    .role("tab")
                    .label("Tab")
                    .focusable(true)
                    .hover_group_pointer()
                    .size(120.0, 44.0)
                    .help_when_descendant_truncated("title", "Full tab tooltip", None)
                    .child(
                        col()
                            .key("title")
                            .size(40.0, 40.0)
                            .child(
                                text("Ok")
                                    .key("rest-lbl")
                                    .truncate()
                                    .size(40.0, 18.0)
                                    .group_opacity(1.0, 0.0)
                                    .group_focus_within("tab-card"),
                            )
                            .child(
                                text("A very long truncated title string that overflows 40pt")
                                    .key("foc-lbl")
                                    .truncate()
                                    .size(40.0, 18.0)
                                    .group_opacity(0.0, 1.0)
                                    .group_focus_within("tab-card"),
                            ),
                    ),
            )
            .child(
                row()
                    .key("mover")
                    .role("button")
                    .label("Mover")
                    .size(80.0, 20.0)
                    .live_offset(&s.offset),
            )
            .child(
                el().key("zoomer")
                    .size(120.0, 40.0)
                    .origin(0.0, 0.0)
                    .live_scale(&s.zoom)
                    .child(row().key("zoom-btn").role("button").label("Zoomed").size(60.0, 20.0)),
            )
    }

    let offset = LiveValue::new([0.0_f32, 0.0]);
    let zoom = LiveValue::new(1.0_f32);
    let mut rt = Runtime::new(
        S {
            ro: TextEdit::new("hello"),
            search: TextEdit::new(""),
            offset: offset.clone(),
            zoom: zoom.clone(),
        },
        view,
        (360.0, 560.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);
    let commits = rt.stats.commits;

    // 1. Focus moves between ordinary buttons take O(1) focus_only even with unrelated inputs,
    //    help_when_descendant_truncated, live_offset, and live_scale present in the window.
    for (key, ctx) in [("btn-a", "focus btn-a"), ("btn-b", "focus btn-b"), ("btn-c", "focus btn-c")] {
        focus_no_commit(&mut rt, key, false);
        let upd = step_and_assert(&mut rt, &mut link, &mut mirror, ctx);
        assert_eq!(rt.stats.commits, commits);
        let st = rt.core().a11y_last_walk_stats();
        assert!(st.focus_only, "{ctx}: expected focus_only fast path: {st:?}");
        assert_eq!(st.nodes_visited, 0);
        assert_eq!(st.content_hashed, 0);
        assert!(upd.nodes.is_empty());
        assert_eq!(upd.focus, mirror.by_key(key).unwrap().0);
    }

    // 2. Entering and leaving a read-only input bypasses focus_only so input focus state updates.
    focus_no_commit(&mut rt, "ro-field", false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "enter read-only input");
    assert_eq!(rt.stats.commits, commits);
    let st_in = rt.core().a11y_last_walk_stats();
    assert!(!st_in.focus_only, "entering input must bypass focus_only: {st_in:?}");
    assert!(st_in.subtrees_skipped >= 6);

    focus_no_commit(&mut rt, "btn-a", false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "leave read-only input");
    assert_eq!(rt.stats.commits, commits);
    let st_out = rt.core().a11y_last_walk_stats();
    assert!(!st_out.focus_only, "leaving input must bypass focus_only: {st_out:?}");
    assert!(st_out.subtrees_skipped >= 6);

    // 3. Ordinary button moves resume focus_only immediately after blurring the input.
    focus_no_commit(&mut rt, "btn-b", false);
    let upd_b = step_and_assert(&mut rt, &mut link, &mut mirror, "resume focus_only after input blur");
    assert!(rt.core().a11y_last_walk_stats().focus_only);
    assert!(upd_b.nodes.is_empty());

    // 4. Focusing and blurring the help_cut_target tab flips its tooltip and bypasses focus_only.
    focus_no_commit(&mut rt, "tab-card", true);
    step_and_assert(&mut rt, &mut link, &mut mirror, "focus help_cut_target tab");
    assert!(!rt.core().a11y_last_walk_stats().focus_only);
    assert_eq!(mirror.by_key("tab-card").unwrap().1.description(), Some("Full tab tooltip"));

    focus_no_commit(&mut rt, "btn-a", false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "blur help_cut_target tab");
    assert!(!rt.core().a11y_last_walk_stats().focus_only);
    assert_eq!(mirror.by_key("tab-card").unwrap().1.description(), None);

    // 5. Mutating live_offset or live_scale alongside a focus move bypasses focus_only and updates
    //    bounds; once steady again, subsequent button focus moves resume focus_only.
    let before_mover = mirror.by_key("mover").unwrap().1.bounds().expect("mover bounds");
    offset.set([24.0, 8.0]);
    focus_no_commit(&mut rt, "btn-b", false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "live_offset change + focus move");
    assert!(!rt.core().a11y_last_walk_stats().focus_only);
    let after_mover = mirror.by_key("mover").unwrap().1.bounds().expect("moved mover bounds");
    assert!((after_mover.x0 - (before_mover.x0 + 24.0)).abs() < 1e-6);
    assert!((after_mover.y0 - (before_mover.y0 + 8.0)).abs() < 1e-6);

    focus_no_commit(&mut rt, "btn-c", false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "steady live_offset resumes focus_only");
    assert!(rt.core().a11y_last_walk_stats().focus_only);

    let before_zoom = mirror.by_key("zoom-btn").unwrap().1.bounds().expect("zoom-btn bounds");
    zoom.set(1.5);
    focus_no_commit(&mut rt, "btn-a", false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "live_scale change + focus move");
    assert!(!rt.core().a11y_last_walk_stats().focus_only);
    let after_zoom = mirror.by_key("zoom-btn").unwrap().1.bounds().expect("zoomed zoom-btn bounds");
    assert!(((after_zoom.x1 - after_zoom.x0) - (before_zoom.x1 - before_zoom.x0) * 1.5).abs() < 1e-3);

    focus_no_commit(&mut rt, "btn-b", false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "steady live_scale resumes focus_only");
    assert!(rt.core().a11y_last_walk_stats().focus_only);

    // 6. Multi-hop focus through a select_all_on_focus read-only input between updates still
    //    bypasses focus_only via the input digest so AccessKit selection stays in parity.
    focus_no_commit(&mut rt, "ro-field", true);
    focus_no_commit(&mut rt, "btn-c", false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "multi-hop through read-only input");
    assert!(!rt.core().a11y_last_walk_stats().focus_only);
    assert_eq!(rt.stats.commits, commits);
}

#[test]
fn rigid_container_translation_reuses_walk_cache_emits_affine_translate_and_keeps_world_bounds_identical() {
    use rune_a11y::{Affine, Point, Rect};

    fn world_transforms(mirror: &TreeMirror) -> FxHashMap<NodeId, Affine> {
        let mut out = FxHashMap::default();
        let Some(root) = mirror.root else { return out };
        let mut stack = vec![(root, Affine::IDENTITY)];
        while let Some((id, parent_tf)) = stack.pop() {
            let Some(node) = mirror.nodes.get(&id) else { continue };
            let tf = match node.transform() {
                Some(&local) => parent_tf * local,
                None => parent_tf,
            };
            out.insert(id, tf);
            for &child in node.children() {
                stack.push((child, tf));
            }
        }
        out
    }

    // Mirrors `rune_a11y::NodeRef::node_at_point` with `common_filter`: root inverse transform,
    // last-to-first child descent with `child.direct_transform().inverse() * pt`, and deepest
    // `raw_bounds().contains(pt)` match (excluding `GenericContainer` and `TextRun` wrappers).
    fn node_at_point(mirror: &TreeMirror, screen_pt: Point) -> Option<NodeId> {
        let root_id = mirror.root?;
        let root = mirror.nodes.get(&root_id)?;
        let root_tf = root.transform().copied().unwrap_or(Affine::IDENTITY);
        enum Frame {
            Visit(NodeId, Point),
            Test(NodeId, Point),
        }
        let mut stack = vec![Frame::Visit(root_id, root_tf.inverse() * screen_pt)];
        while let Some(frame) = stack.pop() {
            match frame {
                Frame::Test(id, pt) => {
                    if let Some(n) = mirror.nodes.get(&id)
                        && !matches!(n.role(), Role::GenericContainer | Role::TextRun)
                        && n.bounds().is_some_and(|r| r.contains(pt))
                    {
                        return Some(id);
                    }
                }
                Frame::Visit(id, pt) => {
                    let Some(n) = mirror.nodes.get(&id) else { continue };
                    stack.push(Frame::Test(id, pt));
                    for &cid in n.children() {
                        if let Some(child) = mirror.nodes.get(&cid) {
                            let ctf = child.transform().copied().unwrap_or(Affine::IDENTITY);
                            stack.push(Frame::Visit(cid, ctf.inverse() * pt));
                        }
                    }
                }
            }
        }
        None
    }

    // Mirrors `accesskit_consumer::TextRange::bounding_boxes` for a single LTR character index.
    fn char_world_box(mirror: &TreeMirror, tfs: &FxHashMap<NodeId, Affine>, run_id: NodeId, char_idx: usize) -> Rect {
        let n = &mirror.nodes[&run_id];
        let mut r = n.bounds().expect("TextRun bounds");
        let pos = f64::from(n.character_positions().expect("positions")[char_idx]);
        let wid = f64::from(n.character_widths().expect("widths")[char_idx]);
        let left = r.x0;
        r.x0 = left + pos;
        r.x1 = left + pos + wid;
        tfs[&run_id].transform_rect_bbox(r)
    }

    struct PaneApp {
        sidebar_w: f32,
    }

    fn view(s: &PaneApp, _: &mut Cx<PaneApp>) -> El {
        let feed = memo("feed", 1u64, || {
            let mut list = col().w(360.0);
            for i in 0..20 {
                list = list.child(
                    col()
                        .key(format!("card-{i}"))
                        .w(360.0)
                        .child(
                            text(format!("Row {i:02} body with docs link and selectable runs"))
                                .key(format!("txt-{i}"))
                                .w(340.0)
                                .h(22.0)
                                .selectable(true)
                                .link(Link::new(17..21, format!("link-{i}")))
                                .on_link(|_: &mut PaneApp, _, _| {}),
                        )
                        .child(
                            el().key(format!("act-{i}"))
                                .role("button")
                                .label(format!("Open {i}"))
                                .size(100.0, 20.0)
                                .focusable(true)
                                .on_press(|_: &mut PaneApp| {}),
                        ),
                );
            }
            list
        });
        row()
            .key("shell")
            .size(800.0, 600.0)
            .child(
                col()
                    .key("sidebar")
                    .role("navigation")
                    .label("Sidebar")
                    .size(s.sidebar_w, 600.0)
                    .child(
                        el().key("nav-item")
                            .role("button")
                            .label("Home")
                            .size(80.0, 24.0)
                            .focusable(true)
                            .on_press(|_: &mut PaneApp| {}),
                    ),
            )
            .child(
                col()
                    .key("main-content")
                    .role("main")
                    .label("Main")
                    .size(400.0, 600.0)
                    .child(
                        col()
                            .key("scroller")
                            .size(380.0, 560.0)
                            .scroll(ScrollSpec { stick_bottom: false })
                            .child(feed),
                    ),
            )
    }

    let mut rt = Runtime::new(
        PaneApp { sidebar_w: 0.0 },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    let before_tfs = world_transforms(&mirror);
    let before_world: FxHashMap<NodeId, Rect> = mirror
        .nodes
        .iter()
        .filter_map(|(&id, n)| n.bounds().map(|r| (id, before_tfs[&id].transform_rect_bbox(r))))
        .collect();
    let run_ids: Vec<NodeId> = mirror
        .nodes
        .iter()
        .filter(|(_, n)| n.role() == Role::TextRun)
        .map(|(&id, _)| id)
        .collect();
    assert!(run_ids.len() >= 20, "expected >= 20 Role::TextRun leaves, got {}", run_ids.len());
    let link0_id = mirror.by_key("link-0").expect("link-0").0;
    let act0_id = mirror.by_key("act-0").expect("act-0").0;
    let main_id = mirror.by_key("main-content").expect("main-content").0;
    let txt0_id = mirror.by_key("txt-0").expect("txt-0").0;
    let run0_id = mirror.nodes[&txt0_id]
        .children()
        .iter()
        .copied()
        .find(|cid| mirror.nodes.get(cid).is_some_and(|n| n.role() == Role::TextRun))
        .expect("txt-0 TextRun");
    let before_char0 = char_world_box(&mirror, &before_tfs, run0_id, 0);
    let before_char4 = char_world_box(&mirror, &before_tfs, run0_id, 4);

    // Slide `main-content` rigidly right by +240 px (exact integer) and +123.375 px (1/64-pt
    // grid-exact fractional mid-spring offset) without changing `main-content`'s own width or layout.
    for dx in [240.0_f32, 123.375_f32] {
        rt.update(|s, tx| {
            s.sidebar_w = dx;
            tx.instant();
        });
        let delta = step_and_assert(&mut rt, &mut link, &mut mirror, "rigid pane translation");

        // `main-content` carries `Affine::translate((dx, 0))` and local origin bounds `(0, 0)`.
        let (_, main_node) = mirror.by_key("main-content").expect("main-content");
        let coeffs = main_node
            .transform()
            .expect("translated container must carry Affine::translate")
            .as_coeffs();
        assert!(
            (coeffs[4] - f64::from(dx)).abs() < 1e-6 && coeffs[5].abs() < 1e-6,
            "expected Affine::translate(({dx}, 0)), got {coeffs:?}",
        );
        let main_raw = main_node.bounds().expect("main-content bounds");
        assert_eq!((main_raw.x0, main_raw.y0), (0.0, 0.0));

        // WalkCache skipped all clean descendants inside `main-content`, and the incremental
        // TreeUpdate emitted ZERO descendant leaves, links, or `Role::TextRun` nodes.
        let stats = rt.core().a11y_last_walk_stats();
        assert!(
            stats.subtrees_skipped >= 1 && stats.nodes_skipped >= 40,
            "expected WalkCache to skip translated container subtree at dx={dx}: {stats:?}",
        );
        assert!(delta.nodes.iter().any(|(id, _)| *id == main_id));
        assert!(delta.nodes.iter().all(|(_, n)| n.role() != Role::TextRun));
        assert!(delta.nodes.iter().all(|(id, _)| *id != act0_id && *id != link0_id));

        // Exact (< 1e-6) consumer world-space bounding_box(), hit-testing node_at_point(), and
        // per-character Role::TextRun bounding boxes shift by exact (+dx, 0).
        let after_tfs = world_transforms(&mirror);
        for &id in [main_id, act0_id, link0_id].iter().chain(run_ids.iter()) {
            let b0 = before_world[&id];
            let b1 = after_tfs[&id].transform_rect_bbox(mirror.nodes[&id].bounds().expect("bounds"));
            assert!(
                (b1.x0 - (b0.x0 + f64::from(dx))).abs() < 1e-6
                    && (b1.x1 - (b0.x1 + f64::from(dx))).abs() < 1e-6
                    && (b1.y0 - b0.y0).abs() < 1e-6
                    && (b1.y1 - b0.y1).abs() < 1e-6,
                "world bounds mismatch for {id:?} at dx={dx}: before={b0:?}, after={b1:?}",
            );
        }
        for (c_idx, c0) in [(0usize, before_char0), (4usize, before_char4)] {
            let c1 = char_world_box(&mirror, &after_tfs, run0_id, c_idx);
            assert!(
                (c1.x0 - (c0.x0 + f64::from(dx))).abs() < 1e-6
                    && (c1.x1 - (c0.x1 + f64::from(dx))).abs() < 1e-6
                    && (c1.y0 - c0.y0).abs() < 1e-6
                    && (c1.y1 - c0.y1).abs() < 1e-6,
                "TextRun char {c_idx} box mismatch at dx={dx}: before={c0:?}, after={c1:?}",
            );
        }
        let act0_box = after_tfs[&act0_id].transform_rect_bbox(mirror.nodes[&act0_id].bounds().unwrap());
        let link0_box = after_tfs[&link0_id].transform_rect_bbox(mirror.nodes[&link0_id].bounds().unwrap());
        assert_eq!(
            node_at_point(&mirror, Point::new((act0_box.x0 + act0_box.x1) * 0.5, (act0_box.y0 + act0_box.y1) * 0.5)),
            Some(act0_id),
            "hit-test must resolve translated button at dx={dx}",
        );
        assert_eq!(
            node_at_point(&mirror, Point::new((link0_box.x0 + link0_box.x1) * 0.5, (link0_box.y0 + link0_box.y1) * 0.5)),
            Some(link0_id),
            "hit-test must resolve translated inline link at dx={dx}",
        );
    }
}

#[test]
fn transform_container_clip_scroll_invalidation_and_sticky_scroller_no_double_translate() {
    use rune_a11y::Affine;

    struct ClipSticky {
        tick: u32,
        spacer_w: f32,
    }
    fn view_clip_and_sticky(s: &ClipSticky, _: &mut Cx<ClipSticky>) -> El {
        let mut inner_rows = col().key("inner-rows").w(180.0);
        for i in 0..8 {
            inner_rows = inner_rows.child(
                el().key(format!("srow-{i}"))
                    .role("button")
                    .label(format!("Inner {i}"))
                    .size(160.0, 30.0)
                    .focusable(true)
                    .on_press(|_: &mut ClipSticky| {}),
            );
        }
        let mut clip_rows = col().key("clip-rows").w(160.0);
        for i in 0..6 {
            clip_rows = clip_rows.child(
                el().key(format!("crow-{i}"))
                    .role("button")
                    .label(format!("Clip {i}"))
                    .size(140.0, 28.0)
                    .focusable(true)
                    .on_press(|_: &mut ClipSticky| {}),
            );
        }
        row()
            .key("shell")
            .size(560.0, 300.0)
            .child(el().key("spacer").size(s.spacer_w, 300.0))
            .child(
                col()
                    .key("pane")
                    .role("main")
                    .label("Pane")
                    .size(400.0, 300.0)
                    .child(text(format!("tick {}", s.tick)).key("tick").h(20.0))
                    // Descendant a11y_clip viewport wrapping a scroller inside a transform container.
                    .child(
                        col()
                            .key("clip-vp")
                            .size(180.0, 60.0)
                            .a11y_clip()
                            .child(
                                col()
                                    .key("clip-sc")
                                    .size(180.0, 60.0)
                                    .scroll(ScrollSpec { stick_bottom: false })
                                    .child(clip_rows),
                            ),
                    )
                    // Outer scroller containing a sticky nested scroller.
                    .child(
                        col()
                            .key("outer-sc")
                            .size(200.0, 140.0)
                            .scroll(ScrollSpec { stick_bottom: false })
                            .child(
                                col()
                                    .key("sticky-sc")
                                    .size(190.0, 80.0)
                                    .sticky_top(0.0)
                                    .scroll(ScrollSpec { stick_bottom: false })
                                    .child(inner_rows),
                            )
                            .child(el().w(190.0).h(400.0)),
                    ),
            )
    }

    let mut rt = Runtime::new(
        ClipSticky { tick: 0, spacer_w: 40.0 },
        view_clip_and_sticky,
        (560.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // 1. Scroll inside the descendant `a11y_clip` viewport + commit: `WalkCache` must invalidate
    //    clipped bounds (via container-local `hash_clip`) and match `accessibility_tree()` exactly.
    rt.update(|s, tx| {
        s.tick += 1;
        tx.scroll_to_instant("clip-sc", 0.0, 45.0);
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "scroll inside a11y_clip under transform");
    assert!(
        mirror.by_key("crow-0").unwrap().1.bounds().is_none(),
        "scrolled-out item above a11y_clip must omit bounds",
    );
    assert!(
        mirror.by_key("crow-2").unwrap().1.bounds().is_some(),
        "scrolled-in item inside a11y_clip must keep clipped bounds",
    );

    // 2. Scroll the outer scroller and sticky nested scroller without a commit (`scrolled_only`):
    //    `sticky-sc` must not double-translate its descendants and must match full walk bit-for-bit.
    let commits_before = rt.core().commit.commits;
    let _ = rt.update_if(|_, tx| {
        tx.scroll_to_instant("outer-sc", 0.0, 60.0);
        tx.scroll_to_instant("sticky-sc", 0.0, 35.0);
        false
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "sticky nested scroller scrolled_only");
    assert_eq!(rt.core().commit.commits, commits_before, "scrolled_only must not commit");
    let (_, sticky_sc) = mirror.by_key("sticky-sc").unwrap();
    let tf = sticky_sc.transform().copied().unwrap_or(Affine::IDENTITY).as_coeffs();
    assert!(
        tf[4].abs() < 1e-6 && (tf[5] - (-35.0)).abs() < 1e-6,
        "sticky scroller transform must be pure scroll offset (-35), never double-translated: {tf:?}",
    );

    // 3. Slide `pane` rigidly right by +60 px so `copy_subtree` reuses the clean `clip-vp`
    //    subtree with non-zero `shift_delta = [-60.0, 0.0]`, rebasing `walk.clip` on both
    //    cached slots and `clip-sc` scroller entries; then scroll `clip-sc` without a commit
    //    and verify bit-exact parity with a fresh full walk.
    rt.update(|s, tx| {
        s.spacer_w = 100.0;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "rigid pane shift reuses clip-vp");
    let stats = rt.core().a11y_last_walk_stats();
    assert!(
        stats.subtrees_skipped >= 1,
        "rigidly shifted pane must reuse clean clip-vp subtree via WalkCache::copy_subtree: {stats:?}",
    );
    let (_, pane_node) = mirror.by_key("pane").unwrap();
    let pane_tf = pane_node.transform().expect("pane transform").as_coeffs();
    assert_eq!(pane_tf, [1.0, 0.0, 0.0, 1.0, 100.0, 0.0]);
    let _ = rt.update_if(|_, tx| {
        tx.scroll_to_instant("clip-sc", 0.0, 20.0);
        false
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "post-shift clip-sc scroll parity");
}
