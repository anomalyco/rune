use super::*;

fn list_with(scroll_path: &str, keys: &[&str]) -> VirtualList {
    let mut v = VirtualList::default();
    v.scroll_path = scroll_path.to_owned();
    v.set_keys(keys.iter().map(|s| (*s).to_owned()).collect(), 1, None);
    v
}

#[test]
fn resolve_virtual_row_table() {
    let list_a = list_with(
        "#0/pane-a/scroll-a",
        &["r0", "r50", "list-b", "dir", "dir/file", "#0", "#!tag"],
    );
    let list_b = list_with(
        "#0/pane-b/scroll-b",
        &["r0", "r50", "only-b", "dir/file", "#0", "#!tag"],
    );
    // A list whose own key contains a slash, encoded with `#!` and `%2F` per path encoding.
    let list_slash = list_with(
        "#0/pane-c/scroll-c",
        &["r0", "r50", "src/main.rs"],
    );
    // Two distinct lists sharing the same leaf key `rows` under different panes.
    let shared_left = list_with("#0/workspace/left/scroll-l", &["shared", "only-left"]);
    let shared_right = list_with("#0/workspace/right/scroll-r", &["shared", "only-right"]);

    let slash_path = element_path::node_path("#0/pane-c/scroll-c", Some("sec/b"), 0);
    assert_eq!(slash_path, "#0/pane-c/scroll-c/#!sec%2Fb");

    let lists: [(&str, &VirtualList); 5] = [
        ("#0/pane-a/scroll-a/#0/list-a", &list_a),
        ("#0/pane-b/scroll-b/#0/list-b", &list_b),
        (slash_path.as_str(), &list_slash),
        ("#0/workspace/left/scroll-l/rows", &shared_left),
        ("#0/workspace/right/scroll-r/rows", &shared_right),
    ];

    #[allow(clippy::type_complexity)]
    let cases: &[(&str, Option<&str>, &str, Option<(usize, usize)>)] = &[
        // Plain keys: first matching list in tree order.
        ("plain key in multiple lists", None, "r50", Some((0, 1))),
        ("plain key unique to second list", None, "only-b", Some((1, 2))),
        ("plain key containing slash", None, "src/main.rs", Some((2, 2))),
        ("plain key matching #0", None, "#0", Some((0, 5))),
        ("plain key starting with #!", None, "#!tag", Some((0, 6))),

        // scope/row: leaf scope, multi-segment scope across unkeyed #0, full path.
        ("scope/row targets second list", None, "list-b/r50", Some((1, 1))),
        ("multi-segment scope/row skips #0", None, "pane-b/scroll-b/list-b/r50", Some((1, 1))),
        ("full path targets second list", None, "#0/pane-b/scroll-b/#0/list-b/r50", Some((1, 1))),
        // Direct scope/row in list-b beats earlier list-a that has a row literally keyed "list-b",
        // while a non-row suffix still falls back to row/mark on list-a's row "list-b".
        ("scope/row beats earlier row named after scope", None, "list-b/r0", Some((1, 0))),
        ("row/mark fallback when scope-named row has descendant mark", None, "list-b/mark", Some((0, 2))),

        // row/mark: unscoped descendant path (including multi-segment descendant).
        ("row/mark in first list", None, "r50/mark", Some((0, 1))),
        ("row/body/mark in first list", None, "r50/body/mark", Some((0, 1))),
        ("row/mark unique to second list", None, "only-b/mark", Some((1, 2))),
        ("row/mark prefers longer slash row key over prefix row", None, "dir/file/mark", Some((0, 4))),
        ("row/mark still finds prefix row when longer key absent", None, "dir/other/mark", Some((0, 3))),
        ("escaped row segment in row/mark", None, "#!dir%2Ffile/mark", Some((0, 4))),

        // scope/row/mark: scoped descendant path (single and multi-segment).
        ("scope/row/mark targets second list", None, "list-b/r50/mark", Some((1, 1))),
        ("multi-segment scope/row/body/mark", None, "pane-b/scroll-b/list-b/r50/body/mark", Some((1, 1))),
        ("full path scope/row/mark", None, "#0/pane-b/scroll-b/#0/list-b/r50/#0/mark", Some((1, 1))),

        // Escaped slash keys in row key, scope key, or both (path encoding from #1531).
        ("scope/row with slash in row key", None, "list-b/dir/file", Some((1, 3))),
        ("scope/row/mark with slash in row key", None, "list-b/dir/file/mark", Some((1, 3))),
        ("full encoded path with escaped slash row key", None, "#0/pane-b/scroll-b/#0/list-b/#!dir%2Ffile", Some((1, 3))),
        ("encoded path suffix with escaped slash row key", None, "list-b/#!dir%2Ffile", Some((1, 3))),
        ("full encoded path to mark inside escaped slash row", None, "#0/pane-b/scroll-b/#0/list-b/#!dir%2Ffile/#0/mark", Some((1, 3))),
        ("scope key containing slash + plain row", None, "sec/b/r50", Some((2, 1))),
        ("scope key containing slash + row containing slash", None, "sec/b/src/main.rs", Some((2, 2))),
        ("scope key containing slash + row containing slash + mark", None, "sec/b/src/main.rs/mark", Some((2, 2))),
        ("encoded scope + encoded row suffix", None, "#!sec%2Fb/#!src%2Fmain.rs", Some((2, 2))),
        ("scoped escaped #0 row key", None, "list-b/#!#0", Some((1, 4))),
        ("scoped escaped #! row key", None, "list-b/#!#!tag", Some((1, 5))),

        // A scope that matches two lists (both keyed "rows", or both under ancestor "workspace").
        ("shared scope picks first list when both have row", None, "rows/shared", Some((3, 0))),
        ("shared scope falls through to second list when first lacks row", None, "rows/only-right", Some((4, 1))),
        ("shared scope with mark falls through to second list", None, "rows/only-right/mark", Some((4, 1))),
        ("wider scope disambiguates second shared-key list", None, "right/scroll-r/rows/shared", Some((4, 0))),
        ("explicit ancestor scope matches first of two lists inside it", Some("workspace"), "shared", Some((3, 0))),
        ("explicit ancestor scope finds row in second list inside it", Some("workspace"), "only-right", Some((4, 1))),
        ("explicit ancestor scope + key path disambiguates second list", Some("workspace"), "right/scroll-r/rows/shared", Some((4, 0))),
        ("explicit ancestor scope excludes lists outside it", Some("workspace"), "only-b", None),

        // Keys that match nothing stay quiet no-ops.
        ("empty key", None, "", None),
        ("bare slash", None, "/", None),
        ("unknown plain key", None, "missing", None),
        ("unknown row under known scope", None, "list-a/missing", None),
        ("unknown row under escaped-slash scope", None, "sec/b/missing", None),
        ("unknown scope with known row", None, "missing/r50", None),
        ("unknown row/mark under known scope", None, "list-a/missing/mark", None),
        ("partial segment name must not alias scope", None, "st-b/r50", None),
        ("non-contiguous ancestor/row must not skip keyed list", None, "pane-b/r50", None),
        ("unknown explicit scope", Some("nope"), "r50", None),
    ];

    for &(name, scope, key, expected) in cases {
        assert_eq!(
            resolve_virtual_row_in(&lists, scope, key),
            expected,
            "case {name:?}: scope={scope:?} key={key:?}"
        );
    }
}

mod stick_bottom_and_highlight {
    use std::borrow::Cow;
    use std::cell::Cell;

    use crate::el::{col, el, text};
    use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, TextHighlight};

    const DT: f64 = 1.0 / 60.0;

    fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
        let i = rt.tree.find_slot(|n| n.named(key)).unwrap_or_else(|| panic!("missing {key}"));
        let id = rt.tree.node(i).id;
        rt.scroll.scrolls[&id].offset
    }

    fn scroll_max<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
        let i = rt.tree.find_slot(|n| n.named(key)).unwrap_or_else(|| panic!("missing {key}"));
        let id = rt.tree.node(i).id;
        rt.scroll.scrolls[&id].max
    }

    fn mark_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<[f32; 4]> {
        rt.elements()
            .into_iter()
            .find(|e| e.role == "mark" && e.key.as_deref() == Some(key))
            .map(|e| e.rect)
    }

    struct ChatState {
        rows: usize,
        stick_bottom: bool,
        active_row: Option<usize>,
        tall_row: Option<usize>,
        slash_keys: bool,
        margin: f32,
        views: Cell<u32>,
    }

    impl Default for ChatState {
        fn default() -> Self {
            Self {
                rows: 40,
                stick_bottom: true,
                active_row: None,
                tall_row: None,
                slash_keys: false,
                margin: 0.0,
                views: Cell::new(0),
            }
        }
    }

    fn row_key_for(slash: bool, i: usize) -> String {
        if slash { format!("dir/msg-{i}") } else { format!("row-{i}") }
    }

    fn chat_view(s: &ChatState, _: &mut Cx<ChatState>) -> El {
        s.views.set(s.views.get() + 1);
        let slash = s.slash_keys;
        let list = col().key("rows").w_full().growth(GrowthSpec::default()).virtual_rows(
            s.rows,
            40.0,
            move |_: &ChatState, i| Cow::Owned(row_key_for(slash, i)),
            |st: &ChatState, i| {
                let is_active = st.active_row == Some(i);
                let is_tall = st.tall_row == Some(i);
                if is_tall {
                    let mut body = text("Alpha line with target match inside a tall row").key("body");
                    if is_active {
                        body = body.text_highlight(TextHighlight::new(16..28, Color::WHITE).key("active"));
                    }
                    // Keyed intermediate wrappers around the text node, taller than the 200pt viewport.
                    col().w_full().child(
                        col().key("bubble").w_full().children([
                            el().w_full().h(520.0),
                            col().key("content").w_full().h(30.0).child(body),
                            el().w_full().h(250.0),
                        ]),
                    )
                } else {
                    let mut label = text("Hello find match here").key("body");
                    if is_active {
                        label = label.text_highlight(TextHighlight::new(6..16, Color::WHITE).key("active"));
                    }
                    col().w_full().h(40.0).child(
                        col().key("bubble").w_full().h(40.0).pt(8.0).child(label),
                    )
                }
            },
        );
        let mut vp = col()
            .key("chat")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: s.stick_bottom })
            .child(list);
        if s.margin > 0.0 {
            vp = vp.scroll_margin(s.margin);
        }
        col().size(300.0, 200.0).child(vp)
    }

    #[test]
    fn release_stick_bottom_detaches_at_bottom_without_scrolling_and_rearms_on_wheel() {
        let mut rt = Runtime::new(ChatState::default(), chat_view, (300.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let initial_max = scroll_max(&rt, "chat");
        assert_eq!(scroll_offset(&rt, "chat"), initial_max);
        assert_eq!(rt.scroll_pinned("chat"), Some(true));
        assert_eq!(rt.scroll_at_bottom("chat"), Some(true));

        // Release sticky follow without running view: offset stays exact, frame stays idle.
        let commits_before = rt.commit.commits;
        let views_before = rt.state.views.get();
        assert!(rt.update_if(|_, tx| { tx.release_stick_bottom("chat"); false }));
        assert!(!rt.frame(DT), "releasing stick_bottom must not spin animations");
        assert_eq!(rt.commit.commits, commits_before, "no commit required");
        assert_eq!(rt.state.views.get(), views_before, "view not rebuilt");
        assert_eq!(scroll_offset(&rt, "chat"), initial_max, "offset unchanged");
        assert_eq!(rt.scroll_pinned("chat"), Some(false), "detached from bottom follow");
        assert_eq!(rt.scroll_at_bottom("chat"), Some(true), "still positioned at bottom");

        // Another idle frame must NOT re-pin while standing at max.
        assert!(!rt.frame(DT));
        assert_eq!(rt.scroll_pinned("chat"), Some(false));

        // Incoming stream rows leave the viewport at initial_max.
        rt.update(|s, tx| { s.rows = 46; tx.instant(); });
        rt.frame(DT);
        let grown_max = scroll_max(&rt, "chat");
        assert!(grown_max > initial_max + 100.0);
        assert_eq!(scroll_offset(&rt, "chat"), initial_max, "stream growth must not yank detached reader");
        assert_eq!(rt.scroll_pinned("chat"), Some(false));

        // Wheeling all the way back to the bottom re-arms stick_bottom follow.
        rt.wheel(150.0, 100.0, -(grown_max as f32 + 100.0));
        rt.frame(DT);
        assert_eq!(scroll_offset(&rt, "chat"), grown_max);
        assert_eq!(rt.scroll_pinned("chat"), Some(true), "wheel to bottom re-arms follow");

        // Subsequent stream rows follow bottom again.
        rt.update(|s, tx| { s.rows = 50; tx.instant(); });
        rt.frame(DT);
        assert_eq!(scroll_offset(&rt, "chat"), scroll_max(&rt, "chat"));
        assert_eq!(rt.scroll_pinned("chat"), Some(true));
    }

    #[test]
    fn release_stick_bottom_rearms_on_downward_wheel_at_bottom_without_breaking_chaining() {
        // Standalone viewport: wheeling down while detached at max (before growth) re-arms follow.
        let mut rt = Runtime::new(ChatState::default(), chat_view, (300.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update_if(|_, tx| { tx.release_stick_bottom("chat"); false });
        rt.frame(DT);
        assert_eq!(rt.scroll_pinned("chat"), Some(false));

        rt.wheel(150.0, 100.0, -40.0);
        rt.frame(DT);
        assert_eq!(rt.scroll_pinned("chat"), Some(true), "downward wheel at bottom re-arms follow");

        // Nested viewport: outer scroller with room below still receives chained wheel-down.
        let nested_view = |_: &(), _: &mut Cx<()>| {
            col().key("outer").size(300.0, 200.0).scroll(ScrollSpec::default()).children([
                col().key("inner").size(300.0, 150.0).scroll(ScrollSpec::stick_bottom()).child(
                    col().w_full().children((0..10).map(|_| el().w_full().h(40.0))),
                ),
                el().w_full().h(300.0),
            ])
        };
        let mut nested = Runtime::new((), nested_view, (300.0, 200.0), Env::new(true, 1.0));
        nested.frame(0.0);
        nested.update_if(|_, tx| { tx.release_stick_bottom("inner"); false });
        nested.frame(DT);
        assert_eq!(nested.scroll_pinned("inner"), Some(false));

        nested.wheel(150.0, 50.0, -60.0);
        nested.frame(DT);
        assert!(scroll_offset(&nested, "outer") > 0.0, "outer scroller still receives chained wheel");
        assert_eq!(nested.scroll_pinned("inner"), Some(false), "inner stays detached while outer chained");
    }

    #[test]
    fn release_stick_bottom_before_overflow_and_same_tx_growth_and_bottom_glide() {
        // 1. Short chat (max == 0): releasing before overflow prevents following once content overflows.
        let mut rt = Runtime::new(ChatState { rows: 2, ..Default::default() }, chat_view, (300.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(scroll_max(&rt, "chat"), 0.0);
        assert_eq!(rt.scroll_pinned("chat"), Some(true));

        rt.update_if(|_, tx| { tx.release_stick_bottom("chat"); false });
        rt.frame(DT);
        assert_eq!(rt.scroll_pinned("chat"), Some(false));

        rt.update(|s, tx| { s.rows = 20; tx.instant(); });
        rt.frame(DT);
        assert_eq!(scroll_offset(&rt, "chat"), 0.0, "stays at top after releasing before overflow");
        assert_eq!(rt.scroll_pinned("chat"), Some(false));

        // 2. scroll_to_bottom re-arms follow, and same-tx release + append keeps old offset.
        rt.update(|_, tx| tx.scroll_to_bottom_instant("chat"));
        rt.frame(DT);
        let at = scroll_offset(&rt, "chat");
        assert_eq!(at, scroll_max(&rt, "chat"));
        assert_eq!(rt.scroll_pinned("chat"), Some(true));

        rt.update(|s, tx| {
            s.rows = 28;
            tx.instant();
            tx.release_stick_bottom("chat");
        });
        rt.frame(DT);
        assert_eq!(scroll_offset(&rt, "chat"), at, "same-tx release prevents jumping to newly appended rows");
        assert_eq!(rt.scroll_pinned("chat"), Some(false));

        // 3. In-flight scroll_to_bottom glide halts on release_stick_bottom.
        rt.update(|_, tx| tx.scroll_to_y("chat", 0.0));
        rt.frame(DT);
        rt.update(|_, tx| tx.scroll_to_bottom("chat"));
        for _ in 0..3 { assert!(rt.frame(DT)); }
        let mid = scroll_offset(&rt, "chat");
        assert!(mid > 10.0 && mid < scroll_max(&rt, "chat") - 10.0);

        rt.update_if(|_, tx| { tx.release_stick_bottom("chat"); false });
        assert!(!rt.frame(DT), "bottom glide halted idle");
        assert_eq!(scroll_offset(&rt, "chat"), mid);
        assert_eq!(rt.scroll_pinned("chat"), Some(false));
    }

    #[test]
    fn release_stick_bottom_noop_on_missing_or_plain_and_spec_toggle_unpins() {
        let mut rt = Runtime::new(ChatState::default(), chat_view, (300.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(rt.scroll_pinned("chat"), Some(true));
        assert_eq!(rt.scroll_pinned("missing"), None);

        // Missing key is a quiet no-op; stop_scroll still keeps pinned viewports pinned.
        rt.update_if(|_, tx| {
            tx.release_stick_bottom("missing");
            tx.stop_scroll("chat");
            false
        });
        rt.frame(DT);
        assert_eq!(rt.scroll_pinned("chat"), Some(true));

        // Flipping ScrollSpec { stick_bottom: false } clears ScrollMode::Pinned.
        rt.update(|s, tx| { s.stick_bottom = false; tx.instant(); });
        rt.frame(DT);
        assert_eq!(rt.scroll_pinned("chat"), Some(false));

        // Releasing a non-stick_bottom viewport does not disrupt a running glide.
        rt.update(|_, tx| tx.scroll_to("chat", 0.0, 0.0));
        assert!(rt.frame(DT));
        let before = scroll_offset(&rt, "chat");
        rt.update_if(|_, tx| { tx.release_stick_bottom("chat"); false });
        assert!(rt.frame(DT), "non-stick_bottom glide continues");
        assert!(scroll_offset(&rt, "chat") < before);
    }

    #[test]
    fn center_highlight_unless_visible_skips_scroll_when_already_visible_and_releases_pin() {
        let mut rt = Runtime::new(
            ChatState { rows: 40, active_row: Some(38), ..Default::default() },
            chat_view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let at_bottom = scroll_offset(&rt, "chat");
        assert_eq!(rt.scroll_pinned("chat"), Some(true));
        let mark_before = mark_rect(&rt, "active").expect("row-38 highlight mounted and visible");
        assert!(mark_before[1] >= 0.0 && mark_before[1] + mark_before[3] <= 200.0);

        let commits_before = rt.commit.commits;
        let views_before = rt.state.views.get();
        rt.update_if(|_, tx| {
            tx.release_stick_bottom("chat");
            tx.scroll_center_highlight_unless_visible_in_instant("chat", "row-38", "active");
            false
        });
        assert!(!rt.frame(DT));
        assert_eq!(rt.commit.commits, commits_before, "no remount when already visible");
        assert_eq!(rt.state.views.get(), views_before, "view not rebuilt");
        assert_eq!(scroll_offset(&rt, "chat"), at_bottom, "zero scroll for visible match");
        assert_eq!(rt.scroll_pinned("chat"), Some(false), "stick_bottom released");

        // Streaming growth does not pull the reader off the match.
        rt.update(|s, tx| { s.rows = 48; tx.instant(); });
        rt.frame(DT);
        assert_eq!(scroll_offset(&rt, "chat"), at_bottom);
        assert_eq!(rt.scroll_pinned("chat"), Some(false));
    }

    #[test]
    fn center_highlight_atomically_mounts_tall_unmounted_virtual_row_across_keyed_wrappers() {
        let mut rt = Runtime::new(
            ChatState { rows: 80, active_row: Some(12), tall_row: Some(12), ..Default::default() },
            chat_view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert_eq!(rt.scroll_pinned("chat"), Some(true));
        assert!(mark_rect(&rt, "active").is_none(), "row-12 starts unmounted");

        let views_before = rt.state.views.get();
        rt.update_if(|_, tx| {
            tx.release_stick_bottom("chat");
            tx.scroll_center_highlight_unless_visible_in_instant("chat", "row-12", "active");
            false
        });
        assert!(!rt.frame(DT), "instant highlight center settles in one frame");
        assert_eq!(rt.state.views.get(), views_before, "virtual remount skips view");
        assert_eq!(rt.scroll_pinned("chat"), Some(false));

        let rect = mark_rect(&rt, "active").expect("row-12 highlight mounted on first frame");
        let mid = rect[1] + rect[3] * 0.5;
        assert!(
            (mid - 100.0).abs() < 1.5,
            "highlight midpoint must be centred in 200pt viewport (not whole 800pt row): rect={rect:?}"
        );
        // Row-12 is 800pt tall with highlight at +520pt inside it; offset must be past row top.
        assert!(scroll_offset(&rt, "chat") > 12.0 * 40.0 + 350.0);

        // Incoming stream rows keep the centred highlight put.
        let centred_offset = scroll_offset(&rt, "chat");
        rt.update(|s, tx| { s.rows = 90; tx.instant(); });
        rt.frame(DT);
        assert_eq!(scroll_offset(&rt, "chat"), centred_offset);
    }

    #[test]
    fn center_highlight_slash_row_key_and_clamped_bottom_stay_detached_instant_and_animated() {
        // Instant jump clamping to max on a slash-containing row key.
        let mut rt = Runtime::new(
            ChatState { rows: 40, active_row: Some(39), slash_keys: true, ..Default::default() },
            chat_view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_y("chat", 0.0));
        rt.frame(DT);
        assert_eq!(scroll_offset(&rt, "chat"), 0.0);

        rt.update_if(|_, tx| {
            tx.release_stick_bottom("chat");
            tx.scroll_center_highlight_in_instant("chat", "dir/msg-39", "active");
            false
        });
        rt.frame(DT);
        let max_before = scroll_max(&rt, "chat");
        assert_eq!(scroll_offset(&rt, "chat"), max_before, "clamped to bottom");
        assert_eq!(rt.scroll_pinned("chat"), Some(false), "stays detached even when clamped to max");

        rt.update(|s, tx| { s.rows = 45; tx.instant(); });
        rt.frame(DT);
        assert_eq!(scroll_offset(&rt, "chat"), max_before, "new rows do not re-pin after clamped instant center");

        // Animated glide clamping to max also stays detached upon landing.
        rt.update(|s, tx| {
            s.active_row = Some(44);
            tx.scroll_to_y("chat", 0.0);
        });
        rt.frame(DT);
        rt.update_if(|_, tx| {
            tx.release_stick_bottom("chat");
            tx.scroll_center_highlight_in("chat", "dir/msg-44", "active");
            false
        });
        for _ in 0..400 {
            if !rt.frame(DT) { break; }
        }
        let max_after = scroll_max(&rt, "chat");
        assert!((scroll_offset(&rt, "chat") - max_after).abs() < 1.0);
        assert_eq!(rt.scroll_pinned("chat"), Some(false), "animated detached glide stays unpinned at max");
    }

    #[test]
    fn center_unless_visible_respects_partial_clip_margin_and_sticky_header() {
        // 1. Margin: highlight inside the bottom scroll_margin triggers centering.
        let mut rt = Runtime::new(
            ChatState { rows: 40, active_row: Some(20), margin: 24.0, ..Default::default() },
            chat_view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        // Place row-20 (y = 800..840) right at the bottom edge of the 200pt viewport (640..840).
        rt.update(|_, tx| tx.scroll_to_y("chat", 640.0));
        rt.frame(DT);
        rt.update_if(|_, tx| {
            tx.scroll_center_unless_visible_in_instant("chat", "row-20/active");
            false
        });
        rt.frame(DT);
        let rect = mark_rect(&rt, "active").expect("row-20 highlight mounted");
        let mid = rect[1] + rect[3] * 0.5;
        assert!((mid - 100.0).abs() < 1.5, "margin-encroached highlight centred: {rect:?}");

        // Calling again now that it is centred skips scrolling completely.
        let settled_off = scroll_offset(&rt, "chat");
        rt.update_if(|_, tx| {
            tx.scroll_center_unless_visible_in_instant("chat", "row-20/active");
            false
        });
        rt.frame(DT);
        assert_eq!(scroll_offset(&rt, "chat"), settled_off);

        // 2. Existing scroll_center_in_instant("chat", "row-12/active") finds highlight across keyed wrappers.
        let mut tall = Runtime::new(
            ChatState { rows: 40, active_row: Some(12), tall_row: Some(12), ..Default::default() },
            chat_view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        tall.frame(0.0);
        tall.update_if(|_, tx| {
            tx.scroll_center_in_instant("chat", "row-12/active");
            false
        });
        tall.frame(DT);
        let rect = mark_rect(&tall, "active").expect("tall row highlight mounted");
        assert!(((rect[1] + rect[3] * 0.5) - 100.0).abs() < 1.5, "row/mark centred across keyed wrappers: {rect:?}");

        // 3. Missing highlight key inside an existing row falls back consistently to centering the row.
        let mut fallback = Runtime::new(
            ChatState { rows: 40, active_row: None, ..Default::default() },
            chat_view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        fallback.frame(0.0);
        fallback.update_if(|_, tx| {
            tx.scroll_center_highlight_in_instant("chat", "row-10", "absent");
            false
        });
        fallback.frame(DT);
        // row-10 sits at 400..440; centred in 200pt viewport -> offset 320.
        assert!((scroll_offset(&fallback, "chat") - 320.0).abs() < 1.0);
    }

    #[test]
    fn center_unless_visible_centers_highlight_occluded_by_sticky_header() {
        let view = |_: &(), _: &mut Cx<()>| {
            let section = col().w_full().children(
                std::iter::once(el().key("hdr").w_full().h(40.0).sticky_top(0.0)).chain(
                    (0..30).map(|i| {
                        let mut t = text("Target match line").key("body");
                        if i == 10 {
                            t = t.text_highlight(TextHighlight::new(7..12, Color::WHITE).key("active"));
                        }
                        col().key(format!("r{i}")).w_full().h(30.0).child(t)
                    }),
                ),
            );
            col().size(300.0, 200.0).child(
                col().key("chat").size(300.0, 200.0).scroll(ScrollSpec::stick_bottom()).child(section),
            )
        };
        let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        // r10 sits at y = 40 + 10 * 30 = 340..370; at offset 335 it is hidden under the 40pt sticky header.
        rt.update(|_, tx| tx.scroll_to_y("chat", 335.0));
        rt.frame(DT);

        rt.update_if(|_, tx| {
            tx.release_stick_bottom("chat");
            tx.scroll_center_highlight_unless_visible_in_instant("chat", "r10", "active");
            false
        });
        rt.frame(DT);
        let rect = mark_rect(&rt, "active").expect("r10 highlight visible");
        // Uncovered viewport is [40, 200], midpoint 120.
        let mid = rect[1] + rect[3] * 0.5;
        assert!((mid - 120.0).abs() < 1.5, "occluded highlight centred in uncovered [40, 200]: {rect:?}");
    }
}

mod visual_viewport_and_keyboard_inset {
    use crate::el::{col, el};
    use crate::{Cx, Env, Key, KeyEvent, Mods, Runtime, ScrollSpec};

    const DT: f64 = 1.0 / 60.0;

    fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
        let i = rt.tree.find_slot(|n| n.named(key)).unwrap_or_else(|| panic!("missing {key}"));
        let id = rt.tree.node(i).id;
        rt.scroll.scrolls[&id].offset
    }

    fn list_rt(top_pad: f32, vp_h: f32, window: (f32, f32)) -> Runtime<(f32, f32)> {
        let mut rt = Runtime::new(
            (top_pad, vp_h),
            |&(top_pad, vp_h): &(f32, f32), _: &mut Cx<(f32, f32)>| {
                let rows = (0..30).map(|i| {
                    el().key(format!("r{i}"))
                        .w_full()
                        .h(40.0)
                        .focusable(true)
                        .role("button")
                        .label(format!("Row {i}"))
                });
                let mut root = col().w_full().h_full();
                if top_pad > 0.0 {
                    root = root.child(el().w_full().h(top_pad));
                }
                root.child(col().key("vp").w_full().h(vp_h).scroll(ScrollSpec::default()).children(rows))
            },
            window,
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    }

    #[test]
    fn keyboard_inset_reveals_occluded_row_across_scroll_focus_a11y_and_glide() {
        let mut rt = list_rt(0.0, 600.0, (300.0, 600.0));
        rt.set_keyboard_inset(300.0);
        rt.frame(DT);

        // 1. Tx::scroll_into_view: r10 sits at 400..440 (inside layout 0..600, behind keyboard 300..600).
        rt.update_if(|_, tx| { tx.scroll_into_view("r10"); false });
        rt.frame(DT);
        assert!((scroll_offset(&rt, "vp") - 140.0).abs() < 0.5, "scroll_into_view places r10 flush above keyboard");

        // 2. scroll_center_unless_visible treats keyboard-occluded r10 as hidden and centres in [0, 300].
        rt.update(|_, tx| tx.scroll_to_y("vp", 0.0));
        rt.frame(DT);
        rt.update_if(|_, tx| { tx.scroll_center_unless_visible_in_instant("vp", "r10"); false });
        rt.frame(DT);
        assert!((scroll_offset(&rt, "vp") - 270.0).abs() < 0.5, "unless_visible centres r10 in [0, 300]");

        // 3. Animated scroll_center glide stays aimed at [0, 300] midpoint (follow_keeps matches reveal_row_once).
        rt.update(|_, tx| tx.scroll_to_y("vp", 0.0));
        rt.frame(DT);
        rt.update_if(|_, tx| { tx.scroll_center_in("vp", "r10"); false });
        for _ in 0..240 {
            if !rt.frame(DT) {
                break;
            }
        }
        assert!((scroll_offset(&rt, "vp") - 270.0).abs() < 1.0, "animated glide settles above keyboard: {}", scroll_offset(&rt, "vp"));

        // 4. focus_and_reveal (Tab from r6 at 240..280 to r7 at 280..320) lifts r7 above y=300.
        rt.update(|_, tx| {
            tx.scroll_to_y("vp", 0.0);
            tx.focus("r6", true);
        });
        rt.frame(DT);
        assert_eq!(scroll_offset(&rt, "vp"), 0.0);
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        rt.frame(DT);
        assert!((scroll_offset(&rt, "vp") - 20.0).abs() < 0.5, "Tab focus_and_reveal scrolls r7 clear of keyboard: {}", scroll_offset(&rt, "vp"));

        // 5. A11y ScrollIntoView on keyboard-occluded r10 scrolls it above y=300.
        rt.update(|_, tx| tx.scroll_to_y("vp", 0.0));
        rt.frame(DT);
        assert!(rt.accessibility_action("r10", rune_a11y::Action::ScrollIntoView, None));
        rt.frame(DT);
        assert!((scroll_offset(&rt, "vp") - 140.0).abs() < 0.5, "A11y ScrollIntoView scrolls r10 above keyboard");

        // 6. Scroll viewport starting below a 100pt header intersects [100, 600] with [0, 350] => height 250.
        let mut offset_rt = list_rt(100.0, 500.0, (300.0, 600.0));
        offset_rt.set_keyboard_inset(250.0);
        offset_rt.frame(DT);
        offset_rt.update_if(|_, tx| { tx.scroll_into_view("r8"); false });
        offset_rt.frame(DT);
        // r8 is 320..360 inside vp; 360 - 250 = 110 puts screen bottom at 100 + 360 - 110 = 350.
        assert!((scroll_offset(&offset_rt, "vp") - 110.0).abs() < 0.5, "offset viewport clipped to [100, 350]");
    }

    #[test]
    fn visual_viewport_y_scrolls_row_down_from_above_and_respects_sticky_cover() {
        let mut rt = list_rt(0.0, 600.0, (300.0, 600.0));
        rt.update(|_, tx| tx.scroll_to_y("vp", 200.0));
        rt.frame(DT);
        rt.core_mut().set_visual_viewport_y(Some((160.0, 460.0)));

        // r6 (240..280) sits at local 40..80 (above visual_viewport_y top 160): scrolls down to offset 80.
        rt.update_if(|_, tx| { tx.scroll_into_view("r6"); false });
        rt.frame(DT);
        assert!((scroll_offset(&rt, "vp") - 80.0).abs() < 0.5, "row above visual_viewport_y scrolls down to 160");

        // r12 (480..520) sits at local 400..440 (inside [160, 460]): stays put.
        rt.update_if(|_, tx| { tx.scroll_into_view("r12"); false });
        rt.frame(DT);
        assert!((scroll_offset(&rt, "vp") - 80.0).abs() < 0.5, "row inside visual_viewport_y stays put");

        // r15 (600..640) sits at local 520..560 (below visual_viewport_y bottom 460): scrolls up to 180.
        rt.update_if(|_, tx| { tx.scroll_into_view("r15"); false });
        rt.frame(DT);
        assert!((scroll_offset(&rt, "vp") - 180.0).abs() < 0.5, "row below visual_viewport_y scrolls up to 460");

        // unless_visible centres r11 (440..480) in [160, 460] (midpoint 310) when shifted above 160.
        rt.update(|_, tx| tx.scroll_to_y("vp", 400.0));
        rt.frame(DT);
        rt.update_if(|_, tx| { tx.scroll_center_unless_visible_in_instant("vp", "r11"); false });
        rt.frame(DT);
        assert!((scroll_offset(&rt, "vp") - 150.0).abs() < 0.5, "unless_visible centres r11 at midpoint 310");

        // Sticky 40pt header must not double-shift when already above visual_viewport_y.0,
        // and still clears when protruding below visual_viewport_y.0.
        let mut sticky_rt = Runtime::new(
            (),
            |_: &(), _: &mut Cx<()>| {
                let section = col().w_full().children(
                    std::iter::once(el().key("hdr").w_full().h(40.0).sticky_top(0.0))
                        .chain((0..30).map(|i| el().key(format!("r{i}")).w_full().h(40.0))),
                );
                col().w_full().h_full().child(col().key("vp").w_full().h(600.0).scroll(ScrollSpec::default()).child(section))
            },
            (300.0, 600.0),
            Env::new(true, 1.0),
        );
        sticky_rt.frame(0.0);
        // r10 is at 40 + 400 = 440..480. At offset 420, hdr sticks at 0..40 and r10 is at 20..60.
        sticky_rt.update(|_, tx| tx.scroll_to_y("vp", 420.0));
        sticky_rt.frame(DT);
        sticky_rt.core_mut().set_visual_viewport_y(Some((100.0, 500.0)));
        sticky_rt.update_if(|_, tx| { tx.scroll_into_view("r10"); false });
        sticky_rt.frame(DT);
        assert!((scroll_offset(&sticky_rt, "vp") - 340.0).abs() < 0.5, "vis_top > sticky cover lands at y=100, not 140");

        sticky_rt.update(|_, tx| tx.scroll_to_y("vp", 420.0));
        sticky_rt.frame(DT);
        sticky_rt.core_mut().set_visual_viewport_y(Some((20.0, 500.0)));
        sticky_rt.update_if(|_, tx| { tx.scroll_into_view("r10"); false });
        sticky_rt.frame(DT);
        assert!((scroll_offset(&sticky_rt, "vp") - 400.0).abs() < 0.5, "vis_top < sticky cover clears 40pt sticky header");
    }

    #[test]
    fn zero_keyboard_inset_and_no_visual_viewport_match_prior_behavior() {
        let mut rt = list_rt(0.0, 600.0, (300.0, 600.0));
        assert_eq!(rt.core().clip_visible_y(123.5, 456.25), (123.5, 456.25));
        assert_eq!(rt.core().visible_viewport_band(0.0, 600.0), (0.0, 600.0));

        rt.update_if(|_, tx| { tx.scroll_into_view("r10"); false });
        rt.frame(DT);
        assert_eq!(scroll_offset(&rt, "vp"), 0.0);

        rt.update_if(|_, tx| { tx.scroll_center_unless_visible_in_instant("vp", "r10"); false });
        rt.frame(DT);
        assert_eq!(scroll_offset(&rt, "vp"), 0.0);

        rt.update_if(|_, tx| { tx.scroll_into_view("r20"); false });
        rt.frame(DT);
        assert_eq!(scroll_offset(&rt, "vp"), 240.0);

        // Raising and clearing keyboard_inset / visual_viewport_y restores identical behavior.
        rt.set_keyboard_inset(300.0);
        rt.core_mut().set_visual_viewport_y(Some((160.0, 460.0)));
        rt.frame(DT);
        rt.set_keyboard_inset(0.0);
        rt.core_mut().set_visual_viewport_y(None);
        rt.update(|_, tx| tx.scroll_to_y("vp", 0.0));
        rt.frame(DT);

        rt.update_if(|_, tx| { tx.scroll_into_view("r10"); false });
        rt.frame(DT);
        assert_eq!(scroll_offset(&rt, "vp"), 0.0);
        rt.update_if(|_, tx| { tx.scroll_into_view("r20"); false });
        rt.frame(DT);
        assert_eq!(scroll_offset(&rt, "vp"), 240.0);
    }

    #[test]
    fn degenerate_keyboard_and_visual_viewport_never_panic_nan_or_oscillate() {
        let mut rt = list_rt(0.0, 600.0, (300.0, 600.0));

        // Keyboard equal to and larger than viewport falls back to unclipped band without oscillation.
        for kb in [600.0, 900.0] {
            rt.set_keyboard_inset(kb);
            rt.update(|_, tx| tx.scroll_to_y("vp", 0.0));
            rt.frame(DT);
            assert_eq!(rt.core().visible_viewport_band(0.0, 600.0), (0.0, 600.0));
            for _ in 0..4 {
                rt.update_if(|_, tx| { tx.scroll_into_view("r10"); false });
                rt.frame(DT);
                let off = scroll_offset(&rt, "vp");
                assert!(off.is_finite() && off == 0.0, "kb={kb}: r10 stays stable at 0.0, got {off}");
            }
            for _ in 0..4 {
                rt.update_if(|_, tx| { tx.scroll_into_view("r20"); false });
                rt.frame(DT);
                let off = scroll_offset(&rt, "vp");
                assert!(off.is_finite() && off == 240.0, "kb={kb}: r20 stays stable at 240.0, got {off}");
            }
        }
        rt.set_keyboard_inset(0.0);

        // Zero-height, inverted, and non-finite visual_viewport_y bands fall back safely.
        for bad in [(200.0, 200.0), (400.0, 200.0), (f32::NAN, 300.0), (0.0, f32::INFINITY)] {
            rt.core_mut().set_visual_viewport_y(Some(bad));
            assert_eq!(rt.core().clip_visible_y(0.0, 600.0), (0.0, 600.0));
            rt.update(|_, tx| tx.scroll_to_y("vp", 0.0));
            rt.frame(DT);
            rt.update_if(|_, tx| { tx.scroll_into_view("r10"); false });
            rt.frame(DT);
            let off = scroll_offset(&rt, "vp");
            assert!(off.is_finite() && off == 0.0, "bad band {bad:?}: got {off}");
        }
        rt.core_mut().set_visual_viewport_y(None);

        // Bottom-docked scroll viewport completely covered by keyboard stays finite and steady.
        let mut bottom_rt = list_rt(400.0, 200.0, (300.0, 600.0));
        bottom_rt.set_keyboard_inset(300.0);
        bottom_rt.frame(DT);
        assert_eq!(bottom_rt.core().clip_visible_y(400.0, 600.0), (400.0, 600.0));
        for _ in 0..4 {
            bottom_rt.update_if(|_, tx| { tx.scroll_into_view("r10"); false });
            bottom_rt.frame(DT);
            let off = scroll_offset(&bottom_rt, "vp");
            assert!(off.is_finite() && (off - 240.0).abs() < 0.5, "bottom viewport stable at 240.0, got {off}");
        }

        // Tiny positive remaining band (12pt < 40pt row height) lands once and does not oscillate.
        rt.set_keyboard_inset(588.0);
        rt.update(|_, tx| tx.scroll_to_y("vp", 0.0));
        rt.frame(DT);
        for _ in 0..4 {
            rt.update_if(|_, tx| { tx.scroll_into_view("r10"); false });
            rt.frame(DT);
            let off = scroll_offset(&rt, "vp");
            assert!(off.is_finite() && (off - 428.0).abs() < 0.5, "tiny band stable at 428.0, got {off}");
        }
    }

    #[test]
    fn keyboard_inset_and_visual_viewport_y_scale_once_by_zoom() {
        let mut rt = Runtime::new(
            (),
            |_: &(), cx: &mut Cx<()>| {
                cx.zoom(2.0);
                let rows = (0..30).map(|i| el().key(format!("r{i}")).w_full().h(40.0));
                col().w_full().h_full().child(col().key("vp").w_full().h_full().scroll(ScrollSpec::default()).children(rows))
            },
            (600.0, 800.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(DT);

        // Window 800pt / zoom 2.0 = 400pt view height; keyboard 300pt / zoom 2.0 = 150pt => visible [0, 250].
        rt.set_keyboard_inset(300.0);
        rt.frame(DT);
        rt.update_if(|_, tx| { tx.scroll_into_view("r7"); false });
        rt.frame(DT);
        assert!((scroll_offset(&rt, "vp") - 70.0).abs() < 0.5, "r7 (280..320) lands flush at view y=250: {}", scroll_offset(&rt, "vp"));

        // visual_viewport_y (120, 500) window pt => (60, 250) view pt.
        rt.set_keyboard_inset(0.0);
        rt.update(|_, tx| tx.scroll_to_y("vp", 200.0));
        rt.frame(DT);
        rt.core_mut().set_visual_viewport_y(Some((120.0, 500.0)));
        rt.update_if(|_, tx| { tx.scroll_into_view("r5"); false });
        rt.frame(DT);
        assert!((scroll_offset(&rt, "vp") - 140.0).abs() < 0.5, "r5 (200..240) lands flush at view y=60: {}", scroll_offset(&rt, "vp"));
    }

    fn scroll_offset_x<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
        let i = rt.tree.find_slot(|n| n.named(key)).unwrap_or_else(|| panic!("missing {key}"));
        let id = rt.tree.node(i).id;
        rt.scroll.scrolls[&id].x.offset
    }

    #[test]
    fn a11y_scroll_into_view_scrolls_all_ancestor_viewports() {
        let mut rt = Runtime::new(
            (),
            |_: &(), _: &mut Cx<()>| {
                let inner = col()
                    .key("inner")
                    .w_full()
                    .h(60.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(200.0))
                    .child(el().key("deep").w_full().h(20.0).role("button").label("Deep").focusable(true));
                col()
                    .key("outer")
                    .w_full()
                    .h(200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(600.0))
                    .child(inner)
            },
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(DT);

        // Tx::scroll_into_view keeps its single-viewport contract.
        rt.update_if(|_, tx| { tx.scroll_into_view("deep"); false });
        rt.frame(DT);
        assert!((scroll_offset(&rt, "inner") - 160.0).abs() < 0.5);
        assert_eq!(scroll_offset(&rt, "outer"), 0.0);

        // Reset and invoke Action::ScrollIntoView: both inner and outer scroll (#11878).
        rt.update(|_, tx| tx.scroll_to_y("inner", 0.0));
        rt.frame(DT);
        assert!(rt.accessibility_action("deep", rune_a11y::Action::ScrollIntoView, None));
        rt.frame(DT);
        assert!((scroll_offset(&rt, "inner") - 160.0).abs() < 0.5, "inner={}", scroll_offset(&rt, "inner"));
        assert!((scroll_offset(&rt, "outer") - 460.0).abs() < 0.5, "outer={}", scroll_offset(&rt, "outer"));

        // Nested horizontal viewports.
        let mut hrt = Runtime::new(
            (),
            |_: &(), _: &mut Cx<()>| {
                let inner = crate::el::row()
                    .key("inner-x")
                    .w(80.0)
                    .h(40.0)
                    .scroll_x()
                    .child(el().w(200.0).h(40.0))
                    .child(el().key("wide").w(20.0).h(40.0).role("button").label("Wide").focusable(true));
                crate::el::row()
                    .key("outer-x")
                    .w(200.0)
                    .h(40.0)
                    .scroll_x()
                    .child(el().w(500.0).h(40.0))
                    .child(inner)
            },
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        hrt.frame(0.0);
        hrt.frame(DT);
        assert!(hrt.accessibility_action("wide", rune_a11y::Action::ScrollIntoView, None));
        hrt.frame(DT);
        assert!((scroll_offset_x(&hrt, "inner-x") - 140.0).abs() < 0.5, "inner-x={}", scroll_offset_x(&hrt, "inner-x"));
        assert!((scroll_offset_x(&hrt, "outer-x") - 380.0).abs() < 0.5, "outer-x={}", scroll_offset_x(&hrt, "outer-x"));
    }
}

