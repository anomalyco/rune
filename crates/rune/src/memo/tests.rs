use std::cell::Cell;

use super::*;
use crate::{Cx, Env, GrowthSpec, Runtime, ScrollSpec, col, el, text};

thread_local! {
    static BUILDS: Cell<usize> = const { Cell::new(0) };
}

fn counted(e: El) -> El {
    BUILDS.set(BUILDS.get() + 1);
    e
}

struct S {
    version: u32,
    ticks: u32,
    presses: u32,
}

fn view(s: &S, _: &mut Cx<S>) -> El {
    col().size(200.0, 200.0).children([
        memo("card", s.version, || {
            counted(col().child(el().key("button").size(40.0, 40.0).fill(crate::Color::WHITE).on_press(|s: &mut S| s.presses += 1)))
        }),
        text(format!("tick {}", s.ticks)).key("tick"),
    ])
}

fn commit<S>(rt: &mut Runtime<S>) {
    rt.invalidate();
    rt.frame(1.0 / 60.0);
}

#[test]
fn an_unchanged_version_reuses_the_subtree_and_a_new_version_or_theme_builds() {
    BUILDS.set(0);
    let mut rt = Runtime::new(S { version: 0, ticks: 0, presses: 0 }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(BUILDS.get(), 1);
    let id = |rt: &Runtime<S>| rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("button")).unwrap().id;
    let first = id(&rt);
    for _ in 0..3 {
        rt.state.ticks += 1;
        commit(&mut rt);
    }
    assert_eq!(BUILDS.get(), 1, "other state changing doesn't build the memo");
    assert_eq!(id(&rt), first, "the reused subtree keeps its node ids");
    let (x, y) = rt.find("button").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.presses, 1, "handlers in a reused subtree run");
    assert_eq!(BUILDS.get(), 1);
    rt.state.version += 1;
    commit(&mut rt);
    assert_eq!(BUILDS.get(), 2, "a new version builds");
    rt.set_system_dark(false);
    rt.frame(1.0 / 60.0);
    assert_eq!(BUILDS.get(), 3, "a theme change builds");
    rt.set_viewport((200.0, 200.0), 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(BUILDS.get(), 4, "a scale change builds");
    rt.commit.clear_memo(&mut rt.tree, &mut rt.scene);
    commit(&mut rt);
    assert_eq!(BUILDS.get(), 5, "a cleared cache (hot patch, tunables) builds");
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("button")), "tools see reused nodes");
}

#[test]
fn increased_contrast_rebuilds_memo_that_reads_nothing() {
    BUILDS.set(0);
    fn empty_memo_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(memo("static", 0u32, || counted(text("hello").key("t"))))
    }
    let mut rt = Runtime::new((), empty_memo_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(BUILDS.get(), 1);

    commit(&mut rt);
    assert_eq!(BUILDS.get(), 1, "unrelated commit reuses memo");

    rt.set_system_increased_contrast(false);
    rt.frame(1.0 / 60.0);
    assert_eq!(BUILDS.get(), 1, "unchanged increased contrast does not rebuild");

    rt.set_system_increased_contrast(true);
    rt.frame(1.0 / 60.0);
    assert_eq!(BUILDS.get(), 2, "turning increased contrast on rebuilds memo");

    commit(&mut rt);
    assert_eq!(BUILDS.get(), 2, "steady increased contrast reuses memo");

    rt.set_system_increased_contrast(true);
    rt.frame(1.0 / 60.0);
    assert_eq!(BUILDS.get(), 2, "redundant true does not rebuild");

    rt.set_system_increased_contrast(false);
    rt.frame(1.0 / 60.0);
    assert_eq!(BUILDS.get(), 3, "turning increased contrast off rebuilds memo");
}

#[test]
fn a_view_panicking_inside_a_memo_leaves_no_scope_for_the_next_build() {
    let panicked = std::panic::catch_unwind(|| {
        let _scope = enter(MemoCache::default(), Env::new(true, 1.0), crate::SystemAccent::DEFAULT, false, false, false, 0, true, [0; 6], (200.0, 200.0), crate::runtime::ViewportMetrics::from_window_size((200.0, 200.0)), false, false, None, LayoutRects::default());
        memo("outer", 0, || memo("inner", 0, || panic!("view panicked")))
    });
    assert!(panicked.is_err());
    assert!(SCOPES.with_borrow(|s| s.is_empty()), "unwinding pops the build's scope");
    BUILDS.set(0);
    let mut rt = Runtime::new(S { version: 0, ticks: 0, presses: 0 }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    commit(&mut rt);
    assert_eq!(BUILDS.get(), 1, "the next window's memos cache as usual");
}

#[test]
fn a_memo_inside_a_reused_memo_survives_to_the_outer_ones_next_build() {
    BUILDS.set(0);
    fn view(s: &(u32, u32), _: &mut Cx<(u32, u32)>) -> El {
        col().child(memo("outer", s.0, || {
            counted(col().children([memo("inner", s.1, || counted(text("inner").key("t"))), text(format!("outer {}", s.0))]))
        }))
    }
    let mut rt = Runtime::new((0, 0), view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    assert_eq!(BUILDS.get(), 2);
    commit(&mut rt);
    commit(&mut rt);
    assert_eq!(BUILDS.get(), 2);
    rt.state.0 += 1;
    commit(&mut rt);
    assert_eq!(BUILDS.get(), 3, "the outer builds and finds the inner unchanged");
    rt.state.1 += 1;
    commit(&mut rt);
    assert_eq!(BUILDS.get(), 3, "the outer's version gates its closure, inner included");
}

#[test]
fn an_id_used_twice_in_one_build_builds_both() {
    BUILDS.set(0);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().children([
            col().key("a").child(memo("same", 0, || counted(text("a").key("t")))),
            col().key("b").child(memo("same", 0, || counted(text("b").key("t")))),
        ])
    }
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    commit(&mut rt);
    let texts: Vec<_> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert_eq!(texts, ["a", "b"]);
    assert_eq!(BUILDS.get(), 3, "the first is reused, the duplicate builds each time");
}

#[test]
fn a_colliding_memo_still_propagates_reads_to_its_enclosing_memo() {
    struct State { width: f32, ticks: u32 }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        col().size(300.0, 300.0).children([
            el().key("probe").w(s.width).h(10.0),
            memo("outer", 0, || {
                col().children([
                    col().key("a").child(memo("dup", 0, || col().child(text("first").key("t1")))),
                    col().key("b").child(memo("dup", 0, || {
                        let w = cx.layout_size("probe").map_or(-1.0, |sz| sz[0]);
                        col().child(text(format!("w {w}")).key("t2"))
                    })),
                ])
            }),
            text(format!("tick {}", s.ticks)).key("tick"),
        ])
    }
    let mut rt = Runtime::new(State { width: 80.0, ticks: 0 }, view, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    let t2 = |rt: &Runtime<State>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("t2")).and_then(|e| e.text);
    assert_eq!(t2(&rt).as_deref(), Some("w 80"));
    rt.state.width = 140.0;
    commit(&mut rt);
    assert_eq!(t2(&rt).as_deref(), Some("w 140"), "reads made inside an uncached colliding memo propagate to the enclosing memo");
}

#[cfg(debug_assertions)]
#[test]
fn as_next_build_reuses_same_memo_id_without_collision_warning() {
    crate::tooling::perf_warn::take_log();
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let first = memo("step-id", 0, || text("a"));
        let second = as_next_build(|| memo("step-id", 0, || text("b")));
        col().children([col().key("a").child(first), col().key("b").child(second)])
    }
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    let log: Vec<_> = crate::tooling::perf_warn::take_log()
        .into_iter()
        .filter(|m| m.contains("step-id"))
        .collect();
    assert!(log.is_empty(), "as_next_build advances pass so reusing the same id does not collide: {log:?}");
}

struct Rows {
    n: usize,
    tick: u64,
    memo: bool,
}

fn row(i: usize) -> El {
    col().w_full().h(72.0).padding(8.0).gap(4.0).children([
        text(format!("Message {i}")).key("title"),
        text(format!("Body of message {i}, a line of text that is long enough to wrap twice")).wrap().w_full().key("body"),
        text(format!("{i} min ago")).key("time"),
    ])
}

fn rows(s: &Rows, _: &mut Cx<Rows>) -> El {
    let stack = col().key("rows").w_full().growth(GrowthSpec::default()).virtualize(72.0).children((0..s.n).map(|i| {
        let key = format!("r{i}");
        if s.memo { memo(key, 0, || counted(row(i))) } else { counted(row(i)).key(key) }
    }));
    col().w_full().h_full().children([
        text(format!("tick {}", s.tick)).key("counter"),
        col().key("scroll").w_full().grow(1.0).scroll(ScrollSpec { stick_bottom: true }).child(stack),
    ])
}

#[test]
fn virtual_rows_scroll_out_and_back_in_without_building() {
    BUILDS.set(0);
    let mut rt = Runtime::new(Rows { n: 500, tick: 0, memo: true }, rows, (400.0, 600.0), Env::default());
    rt.frame(0.0);
    assert_eq!(BUILDS.get(), 500, "a miss builds in the view, mounted or not");
    assert!(rt.tree.live_len() < 200, "offscreen rows' children never reach the element tree: {}", rt.tree.live_len());
    for _ in 0..5 {
        rt.state.tick += 1;
        commit(&mut rt);
    }
    let scroll = |rt: &mut Runtime<Rows>, dy: f32| {
        for _ in 0..40 {
            rt.wheel(200.0, 300.0, dy);
            rt.state.tick += 1;
            commit(rt);
        }
    };
    scroll(&mut rt, 400.0);
    assert!(rt.find("r499/title").is_none(), "scrolled up, the last row unmounts");
    scroll(&mut rt, -400.0);
    assert!(rt.find("r499/title").is_some(), "scrolled back down, it mounts again");
    assert_eq!(BUILDS.get(), 500, "ticks and scrolling build no row");
}

#[test]
fn a_focused_field_in_an_offscreen_memo_row_keeps_focus_and_typing() {
    use crate::{TextEdit, TextStyle, text_input};
    #[allow(clippy::ptr_arg, reason = "the view's state type is the signature's, by reference")]
    fn view(s: &Vec<TextEdit>, _: &mut Cx<Vec<TextEdit>>) -> El {
        col().key("viewport").size(200.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).clip_soft(0.0)
            .child(col().key("rows").w_full().growth(GrowthSpec::default()).virtualize(40.0)
                .children(s.iter().enumerate().map(|(i, edit)| {
                    memo(format!("row-{i}"), edit, || {
                        col().size(200.0, 40.0).child(text_input(edit, TextStyle::new(14.0, 400.0)).key("field")
                            .size(200.0, 40.0).on_edit(move |s: &mut Vec<TextEdit>| &mut s[i]))
                    })
                })))
    }
    let mut state: Vec<_> = (0..100).map(|_| TextEdit::new("")).collect();
    state[0].focused = true;
    let mut rt = Runtime::new(state, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.wheel(100.0, 100.0, -2000.0);
    rt.frame(0.0);
    assert!(rt.find("row-0/field").is_none(), "the focused row scrolled out");
    rt.key(crate::KeyEvent { key: crate::Key::Text("offscreen".into()), mods: Default::default() });
    rt.frame(0.0);
    assert_eq!(rt.state[0].text, "offscreen");
}

#[test]
fn a_memoized_field_redraws_its_caret_and_composition() {
    use crate::{Ime, Key, KeyEvent, TextEdit, TextStyle, text_input};
    fn view(s: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col().size(200.0, 100.0).child(memo("field", s, || {
            text_input(s, TextStyle::new(14.0, 400.0)).size(200.0, 40.0).on_edit(|s: &mut TextEdit| s)
        }))
    }
    let mut edit = TextEdit::new("ab");
    edit.focused = true;
    let mut rt = Runtime::new(edit, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Left, mods: Default::default() });
    rt.frame(1.0 / 60.0);
    rt.ime(Ime::Preedit("X".into(), None, Vec::new()));
    rt.frame(1.0 / 60.0);
    let shown = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("field")).and_then(|e| e.text);
    assert_eq!(shown.as_deref(), Some("aXb"), "the composition draws at the moved caret");
    let mut edit = TextEdit::new("ab");
    let caret = hash_of(&edit);
    edit.anchor = 0;
    assert_ne!(hash_of(&edit), caret, "a selection changes the version");
}

struct Probe {
    width: f32,
    ticks: u32,
}

fn probe(s: &Probe, cx: &mut Cx<Probe>) -> El {
    col().size(300.0, 300.0).children([
        el().key("probe").w(s.width).h(10.0),
        memo("label", 0, || {
            let width = cx.layout("probe").map_or(-1.0, |r| r[2]);
            counted(text(format!("width {width}")).key("label"))
        }),
        text(format!("tick {}", s.ticks)).key("tick"),
    ])
}

fn label<S>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some("label")).and_then(|e| e.text)
}

#[test]
fn a_layout_read_inside_a_memo_rebuilds_it_when_the_rect_changes() {
    BUILDS.set(0);
    let mut rt = Runtime::new(Probe { width: 100.0, ticks: 0 }, probe, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    assert_eq!(label(&rt).as_deref(), Some("width 100"), "the first commit settles the read");
    let builds = BUILDS.get();
    for _ in 0..3 {
        rt.state.ticks += 1;
        commit(&mut rt);
    }
    assert_eq!(BUILDS.get(), builds, "an unmoved read reuses");
    rt.state.width = 150.0;
    commit(&mut rt);
    assert_eq!(label(&rt).as_deref(), Some("width 150"), "a moved read builds, though the version didn't change");
}

struct Moving {
    top: f32,
    width: f32,
    ticks: u32,
}

fn moving(s: &Moving, cx: &mut Cx<Moving>) -> El {
    let shown = |key: &str, v: Option<[f32; 2]>| counted(text(format!("{v:?}")).key(key));
    col().size(300.0, 300.0).children([
        el().key("gap").w(10.0).h(s.top),
        el().key("probe").w(s.width).h(10.0),
        memo("cx", 0, || shown("cx", cx.layout_size("probe"))),
        memo("free", 0, || shown("free", layout_size("probe"))),
        memo("rect", 0, || shown("rect", cx.layout("probe").map(|r| [r[2], r[3]]))),
        text(format!("tick {}", s.ticks)).key("tick"),
    ])
}

#[test]
fn a_size_read_inside_a_memo_rebuilds_it_only_when_the_size_changes() {
    BUILDS.set(0);
    let mut rt = Runtime::new(Moving { top: 0.0, width: 100.0, ticks: 0 }, moving, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    let shown = |rt: &Runtime<Moving>, key| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.text);
    assert_eq!(shown(&rt, "cx").as_deref(), Some("Some([100.0, 10.0])"), "settled on the first commit");
    assert_eq!(shown(&rt, "free"), shown(&rt, "cx"));
    let builds = BUILDS.get();
    rt.state.top = 40.0;
    rt.state.ticks += 1;
    commit(&mut rt);
    assert_eq!(BUILDS.get(), builds + 1, "a move rebuilds only the whole-rect read");
    rt.state.width = 150.0;
    commit(&mut rt);
    assert_eq!(BUILDS.get(), builds + 4, "a resize rebuilds all three");
    assert_eq!(shown(&rt, "cx").as_deref(), Some("Some([150.0, 10.0])"));
    assert_eq!(shown(&rt, "free"), shown(&rt, "cx"));
}

fn scrolled(s: &Probe, cx: &mut Cx<Probe>) -> El {
    let rows = (0..20).fold(col().w_full(), |c, i| c.child(el().key(format!("r{i}")).w_full().h(30.0)));
    col().size(300.0, 300.0).children([
        col().key("scroll").w_full().h(200.0).scroll(ScrollSpec { stick_bottom: false }).child(rows),
        memo("label", 0, || counted(text(format!("{:?}", cx.window_layout("r3"))).key("label"))),
        text(format!("tick {}", s.ticks)).key("tick"),
    ])
}

#[test]
fn a_whole_rect_read_inside_a_memo_holds_through_a_move_below_the_threshold() {
    BUILDS.set(0);
    let mut rt = Runtime::new(Probe { width: 0.0, ticks: 0 }, scrolled, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    let builds = BUILDS.get();
    rt.wheel(100.0, 100.0, -0.3);
    rt.frame(1.0 / 60.0);
    rt.state.ticks += 1;
    commit(&mut rt);
    assert_eq!(BUILDS.get(), builds, "0.3 pt is within the half point a whole-rect read ignores");
    rt.wheel(100.0, 100.0, -0.3);
    rt.frame(1.0 / 60.0);
    rt.state.ticks += 1;
    commit(&mut rt);
    assert_eq!(BUILDS.get(), builds + 1, "0.6 pt from what it read builds");
}

#[test]
fn a_caret_read_inside_a_reused_memo_keeps_following_the_caret() {
    use crate::{Key, KeyEvent, TextEdit, TextStyle, text_input};
    fn view(s: &TextEdit, cx: &mut Cx<TextEdit>) -> El {
        col().size(300.0, 300.0).children([
            text_input(s, TextStyle::new(14.0, 400.0)).key("field").size(300.0, 40.0).on_edit(|s: &mut TextEdit| s),
            memo("label", 0, || {
                let x = cx.caret("field").map_or(-1.0, |r| r[0]);
                text(format!("caret {x}")).key("label")
            }),
        ])
    }
    let mut edit = TextEdit::new("");
    edit.focused = true;
    let mut rt = Runtime::new(edit, view, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let at_start = label(&rt);
    assert_ne!(at_start.as_deref(), Some("caret -1"), "{at_start:?}");
    for _ in 0..3 {
        rt.key(KeyEvent { key: Key::Text("w".into()), mods: Default::default() });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
    }
    assert_ne!(label(&rt), at_start, "typing moved the caret the label shows");
}

#[test]
fn a_memo_names_its_callers_line_for_key_warnings() {
    let line = line!() + 1;
    let built = memo("id", 0, el);
    assert!(built.key_location().starts_with(&format!("{}:{line}:", file!())), "{}", built.key_location());
}

#[test]
fn cached_unkeyed_siblings_keep_index_paths_and_leave_no_key_warnings() {
    fn view(tick: &u32, _: &mut Cx<u32>) -> El {
        let _ = *tick;
        col().w_full().children([
            cached(digest("same"), || counted(text("one"))),
            cached(digest("same"), || counted(text("one"))),
            cached(digest("other"), || counted(text("two"))).key("named"),
        ])
    }
    BUILDS.set(0);
    let mut rt = Runtime::new(0u32, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.commit.enable_key_warnings();
    rt.frame(0.0);
    assert_eq!(BUILDS.get(), 3);
    assert!(rt.commit.key_warnings().unwrap().is_empty(), "{:?}", rt.commit.key_warnings());
    let paths: Vec<_> = rt.elements().into_iter().map(|e| e.path).collect();
    assert_eq!(paths, vec!["#0", "#0/#0", "#0/#1", "#0/named"]);

    rt.update(|t, _| *t += 1);
    rt.frame(1.0 / 120.0);
    assert_eq!(BUILDS.get(), 3, "reused all three cached subtrees");
    assert!(rt.commit.key_warnings().unwrap().is_empty());
}

#[cfg(debug_assertions)]
#[test]
fn region_debug_check_redacts_secure_text() {
    struct State {
        secret: &'static str,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let _ = s.tick;
        let secret = s.secret;
        region("sec-region-redaction-test", move || {
            text(secret).secure()
        })
    }
    let mut rt = Runtime::new(
        State { secret: "alpha-region-secret", tick: 0 },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(crate::memo::MemoVerifyMode::WARN);
    rt.frame(0.0);
    rt.update(|s, _| {
        s.secret = "beta-region-secret";
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);
    let warnings = region_warnings();
    assert!(
        warnings.iter().all(|w| !w.contains("alpha-region-secret") && !w.contains("beta-region-secret")),
        "region debug warnings leaked secure text: {warnings:?}"
    );
}

#[test]
fn dedup_states_preserves_sorted_unique_and_keeps_latest_version_on_duplicates() {
    let mut sorted = vec![(1, 0), (2, 4), (5, 1)];
    dedup_states(&mut sorted);
    assert_eq!(sorted, vec![(1, 0), (2, 4), (5, 1)]);

    let mut dupes = vec![(5, 1), (2, 3), (5, 4), (2, 7), (1, 0), (5, 2)];
    dedup_states(&mut dupes);
    assert_eq!(dupes, vec![(1, 0), (2, 7), (5, 4)]);
}

#[test]
fn digest_hashes_input_in_a_single_pass_with_distinct_lanes() {
    struct Counted<'a> {
        payload: &'a str,
        passes: std::cell::Cell<usize>,
    }
    impl Hash for Counted<'_> {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.passes.set(self.passes.get() + 1);
            self.payload.hash(state);
        }
    }
    let item = Counted { payload: "single-pass-memo-digest", passes: std::cell::Cell::new(0) };
    let (h1, h2) = digest(&item);
    assert_eq!(item.passes.get(), 1, "digest must traverse input exactly once");
    assert_ne!(h1, h2, "two independent SipHash lanes should differ");
    assert_eq!((h1, h2), digest(&"single-pass-memo-digest"));
    assert_ne!((h1, h2), digest(&"other-memo-digest"));
}

#[test]
fn track_generation_invalidates_memo_without_arming_clock_generation_watch() {
    struct App {
        gen_cell: Rc<Cell<u64>>,
        builds: Rc<Cell<usize>>,
        tick: u32,
    }
    fn app_view(s: &App, _: &mut Cx<App>) -> El {
        col().size(200.0, 120.0).children([
            memo("ext", 0u32, || {
                s.builds.set(s.builds.get() + 1);
                track_generation(&s.gen_cell);
                text(format!("gen {}", s.gen_cell.get())).key("ext-text")
            }),
            text(format!("tick {}", s.tick)).key("tick"),
        ])
    }

    let gen_cell = Rc::new(Cell::new(0));
    let builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        App { gen_cell: Rc::clone(&gen_cell), builds: Rc::clone(&builds), tick: 0 },
        app_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(builds.get(), 1);
    assert!(!rt.core().clock_generation_read(), "track_generation must not set clock_generation_read");
    assert!(!rt.core().wants_clock_watch(), "track_generation must not arm OS clock watch");

    // Reusing the memo must replay Read::ExternalGeneration without marking replayed.clock_generation.
    rt.state.tick += 1;
    commit(&mut rt);
    assert_eq!(builds.get(), 1, "unchanged generation cell must reuse memo");
    assert!(!rt.core().clock_generation_read(), "reused memo must not mark replayed.clock_generation");
    assert!(!rt.core().wants_clock_watch(), "reused memo must not arm OS clock watch");

    // Advancing the external generation cell must invalidate the memo cleanly.
    gen_cell.set(1);
    rt.state.tick += 1;
    commit(&mut rt);
    assert_eq!(builds.get(), 2, "advancing generation cell must rebuild memo");
    assert!(!rt.core().clock_generation_read(), "rebuilt memo must not mark clock_generation_read");
    assert!(!rt.core().wants_clock_watch(), "rebuilt memo must not arm OS clock watch");

    // Directly confirm replay_cx leaves replayed.clock_generation == false.
    let mut replayed = Replayed::default();
    let reads = Reads {
        cx: vec![reads::Read::ExternalGeneration(Rc::clone(&gen_cell), 1)],
        ..Reads::default()
    };
    reads.replay_cx(&mut replayed);
    assert!(!replayed.clock_generation, "ExternalGeneration replay must not set replayed.clock_generation");
}

#[test]
fn url_change_rebuilds_only_memos_and_regions_that_read_current_url() {
    #[derive(Default)]
    struct App {
        plain_memo: Cell<usize>,
        plain_region: Cell<usize>,
        url_memo: Cell<usize>,
        retyped_memo: Cell<usize>,
        nested_outer: Cell<usize>,
        nested_inner: Cell<usize>,
        url_region: Cell<usize>,
        tick: u32,
    }

    fn app_view(s: &App, cx: &mut Cx<App>) -> El {
        let sub: Cx<()> = cx.retype();
        col().size(240.0, 200.0).children([
            memo("plain-memo", 0u32, || {
                s.plain_memo.set(s.plain_memo.get() + 1);
                text("plain")
            }),
            region("plain-region", || {
                s.plain_region.set(s.plain_region.get() + 1);
                text("plain-region")
            }),
            memo("url-memo", 0u32, || {
                s.url_memo.set(s.url_memo.get() + 1);
                text(cx.current_url().unwrap_or("none").to_owned())
            }),
            memo("retyped-url-memo", 0u32, || {
                s.retyped_memo.set(s.retyped_memo.get() + 1);
                text(sub.current_url().unwrap_or("none").to_owned())
            }),
            memo("nested-outer", 0u32, || {
                s.nested_outer.set(s.nested_outer.get() + 1);
                col().child(memo("nested-inner", 0u32, || {
                    s.nested_inner.set(s.nested_inner.get() + 1);
                    text(cx.current_url().unwrap_or("none").to_owned())
                }))
            }),
            region("url-region", || {
                s.url_region.set(s.url_region.get() + 1);
                text(cx.current_url().unwrap_or("none").to_owned())
            }),
            text(format!("tick {}", s.tick)).key("tick"),
        ])
    }

    let mut rt = Runtime::new(App::default(), app_view, (240.0, 200.0), Env::new(true, 1.0));
    let initial_languages_gen = rt.core().host.languages_gen;
    rt.set_current_url(Some("https://example.com/a"));
    rt.frame(0.0);

    assert_eq!(rt.state.plain_memo.get(), 1);
    assert_eq!(rt.state.plain_region.get(), 1);
    assert_eq!(rt.state.url_memo.get(), 1);
    assert_eq!(rt.state.retyped_memo.get(), 1);
    assert_eq!(rt.state.nested_outer.get(), 1);
    assert_eq!(rt.state.nested_inner.get(), 1);
    assert_eq!(rt.state.url_region.get(), 1);
    assert_eq!(rt.core().host.languages_gen, initial_languages_gen);

    // Unrelated commit keeps every memo and region cached, including URL readers.
    rt.state.tick += 1;
    commit(&mut rt);
    assert_eq!(rt.state.plain_memo.get(), 1);
    assert_eq!(rt.state.plain_region.get(), 1);
    assert_eq!(rt.state.url_memo.get(), 1);
    assert_eq!(rt.state.retyped_memo.get(), 1);
    assert_eq!(rt.state.nested_outer.get(), 1);
    assert_eq!(rt.state.nested_inner.get(), 1);
    assert_eq!(rt.state.url_region.get(), 1);

    // Runtime::set_current_url rebuilds only URL readers (direct, retyped, nested, region).
    rt.set_current_url(Some("https://example.com/b"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.plain_memo.get(), 1, "memo that never reads current_url must stay cached");
    assert_eq!(rt.state.plain_region.get(), 1, "region that never reads current_url must stay cached");
    assert_eq!(rt.state.url_memo.get(), 2, "memo reading current_url must rebuild");
    assert_eq!(rt.state.retyped_memo.get(), 2, "memo reading retyped Cx::current_url must rebuild");
    assert_eq!(rt.state.nested_outer.get(), 2, "outer memo wrapping a current_url reader must rebuild");
    assert_eq!(rt.state.nested_inner.get(), 2, "nested memo reading current_url must rebuild");
    assert_eq!(rt.state.url_region.get(), 2, "region reading current_url must rebuild");
    assert_eq!(rt.core().host.languages_gen, initial_languages_gen);

    // Tx::push_url and Tx::replace_url keep unrelated memos cached and rebuild URL readers.
    rt.update(|_, tx| {
        tx.push_url("/c").unwrap();
    });
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.current_url(), Some("https://example.com/c"));
    assert_eq!(rt.state.plain_memo.get(), 1);
    assert_eq!(rt.state.plain_region.get(), 1);
    assert_eq!(rt.state.url_memo.get(), 3);
    assert_eq!(rt.state.retyped_memo.get(), 3);
    assert_eq!(rt.state.nested_outer.get(), 3);
    assert_eq!(rt.state.nested_inner.get(), 3);
    assert_eq!(rt.state.url_region.get(), 3);

    rt.update(|_, tx| {
        tx.replace_url("/d").unwrap();
    });
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.current_url(), Some("https://example.com/d"));
    assert_eq!(rt.state.plain_memo.get(), 1);
    assert_eq!(rt.state.plain_region.get(), 1);
    assert_eq!(rt.state.url_memo.get(), 4);
    assert_eq!(rt.state.retyped_memo.get(), 4);
    assert_eq!(rt.state.nested_outer.get(), 4);
    assert_eq!(rt.state.nested_inner.get(), 4);
    assert_eq!(rt.state.url_region.get(), 4);

    // Back/Forward delivery (`notify_url_change`) and `set_current_url_rc` behave identically.
    assert!(rt.notify_url_change("https://example.com/e"));
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.state.plain_memo.get(), 1);
    assert_eq!(rt.state.plain_region.get(), 1);
    assert_eq!(rt.state.url_memo.get(), 5);
    assert_eq!(rt.state.retyped_memo.get(), 5);
    assert_eq!(rt.state.nested_outer.get(), 5);
    assert_eq!(rt.state.nested_inner.get(), 5);
    assert_eq!(rt.state.url_region.get(), 5);

    assert!(rt.core_mut().host.set_current_url_rc(Some(Rc::from("https://example.com/f"))));
    commit(&mut rt);
    assert_eq!(rt.state.plain_memo.get(), 1);
    assert_eq!(rt.state.plain_region.get(), 1);
    assert_eq!(rt.state.url_memo.get(), 6);
    assert_eq!(rt.state.retyped_memo.get(), 6);
    assert_eq!(rt.state.nested_outer.get(), 6);
    assert_eq!(rt.state.nested_inner.get(), 6);
    assert_eq!(rt.state.url_region.get(), 6);

    // Clearing the URL (empty string -> None) rebuilds URL readers without touching plain memos.
    rt.set_current_url(Some(""));
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.current_url(), None);
    assert_eq!(rt.state.plain_memo.get(), 1);
    assert_eq!(rt.state.plain_region.get(), 1);
    assert_eq!(rt.state.url_memo.get(), 7);
    assert_eq!(rt.state.retyped_memo.get(), 7);
    assert_eq!(rt.state.nested_outer.get(), 7);
    assert_eq!(rt.state.nested_inner.get(), 7);
    assert_eq!(rt.state.url_region.get(), 7);
    assert_eq!(rt.core().host.languages_gen, initial_languages_gen);
}

/// `cargo test -p rune --profile perf --lib memo_build_time -- --ignored --nocapture`
#[test]
#[ignore]
fn memo_build_time() {
    for memo in [false, true] {
        for n in [100, 500, 2000] {
            let mut rt = Runtime::new(Rows { n, tick: 0, memo }, rows, (400.0, 600.0), Env::new(true, 2.0));
            rt.frame(0.0);
            for _ in 0..30 {
                rt.state.tick += 1;
                commit(&mut rt);
            }
            let frames = 300;
            let start = crate::time::now();
            for _ in 0..frames {
                rt.state.tick += 1;
                commit(&mut rt);
            }
            let per = start.elapsed().as_secs_f64() * 1e6 / f64::from(frames);
            println!("memo {memo:5} rows {n:5}: {per:8.1} µs per frame");
        }
    }
}
